//! The gate every step passes. It gives steps their identity, picks the one that gets the fault, and
//! keeps the record of one delivery.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::identity::{hash, StepId};

/// What goes wrong at a step. In both cases the step takes effect first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FaultKind {
    /// The process gets `SIGKILL` before it can see the reply.
    Kill,
    /// The connection drops without a reply and the process lives on.
    LoseReply,
}

impl FaultKind {
    pub const ALL: [FaultKind; 2] = [FaultKind::Kill, FaultKind::LoseReply];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            FaultKind::Kill => "kill",
            FaultKind::LoseReply => "lose-reply",
        }
    }
}

impl fmt::Display for FaultKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One fault at one step. Written as `kill@5f2c91aa.1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Fault {
    pub kind: FaultKind,
    pub step: StepId,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.kind, self.step)
    }
}

impl FromStr for Fault {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (kind, step) = text
            .split_once('@')
            .ok_or_else(|| format!("'{text}' is not a fault; expected something like kill@5f2c91aa.1"))?;
        let kind = FaultKind::ALL
            .into_iter()
            .find(|k| k.name() == kind)
            .ok_or_else(|| format!("'{kind}' is not a kind of fault; use kill or lose-reply"))?;
        Ok(Fault { kind, step: step.parse().map_err(|e: crate::identity::BadStepId| e.to_string())? })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepKind {
    Sql,
    Http,
}

/// Whether the service heard about the outcome of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reply {
    Delivered,
    /// The fault: the step took effect and the connection was dropped.
    Lost,
    /// The fault: the step took effect and the process was killed.
    Killed,
    /// The delivery ended before the step did.
    Unfinished,
}

/// One request the service sent outside its own process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub id: StepId,
    pub kind: StepKind,
    /// The connection it was sent on, such as `database 1`.
    pub channel: String,
    /// The SQL text, or the method and path.
    pub text: String,
    /// Parameters of a statement, or the body of a request.
    pub values: Vec<Option<String>>,
    /// The idempotency key of a request.
    pub key: Option<String>,
    pub result: Option<String>,
    pub failed: bool,
    pub reply: Reply,
    /// The step was part of a transaction that never committed.
    pub rolled_back: bool,
}

/// A reason why a delivery cannot be judged. It is never counted as a pass.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error("cannot tell two steps apart: '{0}' was sent on two connections at the same time, so which one came first is chance")]
    Ambiguous(String),
    #[error("two different steps have the same id {0}: '{1}' and '{2}'")]
    Collision(StepId, String, String),
    #[error("{0}")]
    Unsupported(String),
}

/// What the caller knows about a step when it starts.
#[derive(Clone, Debug)]
pub struct Request {
    pub kind: StepKind,
    pub channel: String,
    /// What stays the same between attempts. It decides the identity.
    pub content: String,
    pub text: String,
    pub values: Vec<Option<String>>,
    pub key: Option<String>,
}

/// Held by the proxy between the start and the end of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    index: usize,
    pub step: StepId,
    /// Set when this step gets the fault.
    pub fault: Option<FaultKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Life {
    Running,
    KillRequested,
    Dead,
}

#[derive(Debug, Default)]
struct State {
    steps: Vec<Step>,
    /// Content by hash, and how often it has occurred.
    seen: HashMap<u32, (String, u32)>,
    in_flight: Vec<usize>,
    problems: Vec<Problem>,
    fired: bool,
}

/// Shared by all connections of one delivery.
#[derive(Clone, Debug)]
pub struct Gate {
    fault: Option<Fault>,
    state: Arc<Mutex<State>>,
    life: watch::Sender<Life>,
}

/// Everything that is known about a delivery after it ended.
#[derive(Clone, Debug, Default)]
pub struct Record {
    pub steps: Vec<Step>,
    pub problems: Vec<Problem>,
    /// Whether the planned fault took place.
    pub fired: bool,
}

impl Gate {
    #[must_use]
    pub fn new(fault: Option<Fault>) -> Gate {
        Gate { fault, state: Arc::default(), life: watch::Sender::new(Life::Running) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // The state is plain data and stays usable if another thread panicked.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start a step. Returns `None` once the process is being killed: from then on it has no effects.
    pub fn begin(&self, request: Request) -> Option<Ticket> {
        // Hold the state while looking at `life`, so that no step slips in after a kill.
        let mut state = self.state();
        if *self.life.borrow() != Life::Running {
            return None;
        }
        let content = hash(&request.content);
        let (known, count) = state.seen.entry(content).or_insert_with(|| (request.content.clone(), 0));
        *count += 1;
        let (known, id) = (known.clone(), StepId { content, occurrence: *count });
        if known != request.content {
            state.problems.push(Problem::Collision(id, known, request.content));
        }
        let ambiguous = state
            .in_flight
            .iter()
            .any(|&other| state.steps[other].id.content == content && state.steps[other].channel != request.channel);
        if ambiguous {
            state.problems.push(Problem::Ambiguous(request.text.clone()));
        }
        let index = state.steps.len();
        state.steps.push(Step {
            id,
            kind: request.kind,
            channel: request.channel,
            text: request.text,
            values: request.values,
            key: request.key,
            result: None,
            failed: false,
            reply: Reply::Unfinished,
            rolled_back: false,
        });
        state.in_flight.push(index);
        let fault = self.fault.filter(|fault| fault.step == id).map(|fault| fault.kind);
        Some(Ticket { index, step: id, fault })
    }

    /// The step took effect and its reply is about to be sent.
    pub fn finish(&self, ticket: Ticket, result: Option<String>, failed: bool) {
        let mut state = self.state();
        state.in_flight.retain(|&index| index != ticket.index);
        if ticket.fault.is_some() {
            state.fired = true;
        }
        let step = &mut state.steps[ticket.index];
        step.result = result;
        step.failed = failed;
        step.reply = match ticket.fault {
            None => Reply::Delivered,
            Some(FaultKind::Kill) => Reply::Killed,
            Some(FaultKind::LoseReply) => Reply::Lost,
        };
        if ticket.fault == Some(FaultKind::Kill) {
            self.life.send_replace(Life::KillRequested);
        }
    }

    pub fn mark_rolled_back(&self, tickets: &[Ticket]) {
        let mut state = self.state();
        for ticket in tickets {
            state.steps[ticket.index].rolled_back = true;
        }
    }

    pub fn problem(&self, problem: Problem) {
        let mut state = self.state();
        if !state.problems.contains(&problem) {
            state.problems.push(problem);
        }
    }

    /// Resolves when a step with a kill fault has taken effect.
    pub async fn kill_requested(&self) {
        // The sender is part of `self`, so the wait cannot fail.
        let _ = self.life.subscribe().wait_for(|life| *life != Life::Running).await;
    }

    /// Resolves when the process is dead. Until then a proxy keeps the connections open, so that the
    /// process sees nothing before it dies.
    pub async fn process_dead(&self) {
        let _ = self.life.subscribe().wait_for(|life| *life == Life::Dead).await;
    }

    pub fn set_dead(&self) {
        // Taking the lock orders this after any step that is just starting.
        let _state = self.state();
        self.life.send_replace(Life::Dead);
    }

    #[must_use]
    pub fn record(&self) -> Record {
        let state = self.state();
        Record { steps: state.steps.clone(), problems: state.problems.clone(), fired: state.fired }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(channel: &str, content: &str) -> Request {
        Request {
            kind: StepKind::Sql,
            channel: channel.into(),
            content: content.into(),
            text: content.into(),
            values: vec![],
            key: None,
        }
    }

    #[test]
    fn faults_are_written_and_read() {
        for text in ["kill@5f2c91aa.1", "lose-reply@00000001.23"] {
            assert_eq!(text.parse::<Fault>().unwrap().to_string(), text);
        }
        for bad in ["kill", "crash@5f2c91aa.1", "kill@2", "kill@5f2c91aa.0"] {
            assert!(bad.parse::<Fault>().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_fault_hits_the_named_occurrence_wherever_it_is() {
        let fault = Fault { kind: FaultKind::LoseReply, step: StepId { content: hash("a"), occurrence: 2 } };
        for order in [["a", "b", "a"], ["b", "a", "a"], ["a", "a", "b"]] {
            let gate = Gate::new(Some(fault));
            let mut hit = vec![];
            for content in order {
                let ticket = gate.begin(request("database 1", content)).unwrap();
                gate.finish(ticket, None, false);
                hit.push(ticket.fault.is_some());
            }
            let record = gate.record();
            assert!(record.fired);
            assert_eq!(hit.iter().filter(|h| **h).count(), 1);
            let step = &record.steps[hit.iter().position(|h| *h).unwrap()];
            assert_eq!((step.text.as_str(), step.id.occurrence, step.reply), ("a", 2, Reply::Lost));
        }
    }

    #[test]
    fn the_same_content_at_the_same_time_is_ambiguous() {
        let gate = Gate::new(None);
        let first = gate.begin(request("database 1", "a")).unwrap();
        gate.begin(request("database 2", "b")).unwrap();
        assert!(gate.record().problems.is_empty());
        gate.begin(request("database 2", "a")).unwrap();
        assert_eq!(gate.record().problems, [Problem::Ambiguous("a".into())]);
        // One connection answers in order, so a pipeline is not ambiguous.
        let gate = Gate::new(None);
        gate.begin(request("database 1", "a")).unwrap();
        gate.begin(request("database 1", "a")).unwrap();
        assert!(gate.record().problems.is_empty());
        gate.finish(first, None, false);
    }

    #[tokio::test]
    async fn nothing_starts_after_a_kill() {
        let fault = Fault { kind: FaultKind::Kill, step: StepId { content: hash("a"), occurrence: 1 } };
        let gate = Gate::new(Some(fault));
        let ticket = gate.begin(request("database 1", "a")).unwrap();
        gate.finish(ticket, None, false);
        gate.kill_requested().await;
        assert_eq!(gate.begin(request("database 2", "b")), None);
        gate.set_dead();
        gate.process_dead().await;
        assert_eq!(gate.begin(request("database 2", "b")), None);
        assert_eq!(gate.record().steps.len(), 1);
    }
}
