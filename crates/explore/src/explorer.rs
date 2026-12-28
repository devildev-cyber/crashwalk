//! Records a job, runs every single fault, and delivers the job again after each.

use std::io;
use std::time::{Duration, Instant};

use crashwalk_proxy::gate::Record;
use crashwalk_proxy::{ApiEffect, FakeApi, Fault, FaultKind, Gate, Ledger, ProxyHandle, Reply, Step};
use crashwalk_supervisor::{Exit, RunDir, ServiceCommand};
use crashwalk_world::{Binaries, Cluster, Database, Snapshot, Table, WorldError};
use futures_util::{stream, StreamExt};

use crate::project::{Place, Project};
use crate::report::{Delivery, Ended, Evidence, Recording, Report, Scenario, Verdict, FORMAT};
use crate::steps::{disagreement, mistaken};

/// How long open connections may take to finish after the service has ended.
const GRACE: Duration = Duration::from_secs(2);
/// How long PostgreSQL may take to notice that a service is gone.
const SESSION_LIMIT: Duration = Duration::from_secs(10);
const INVARIANT_LIMIT: Duration = Duration::from_secs(10);

const EVERY_DELIVERY_ENDS: &str = "every delivery ends within the time limit";
const LAST_DELIVERY_SUCCEEDS: &str = "the last delivery succeeds";

#[derive(Debug, thiserror::Error)]
pub enum ExploreError {
    #[error(transparent)]
    World(#[from] WorldError),
    #[error("cannot open a port for the service: {0}")]
    Port(io::Error),
    #[error("cannot start the service with '{0}': {1}")]
    Service(String, io::Error),
    #[error("the job fails without any fault: {ended}{output}")]
    FailsAlone { ended: String, output: String },
    #[error("the job breaks its own rules without any fault:{0}")]
    BrokenAlone(String),
    #[error("the job took no step through Crashwalk; check that the service uses the addresses from [service.env]{0}")]
    NoSteps(String),
    #[error("{0}")]
    CannotJudge(String),
    #[error("the step {step} no longer exists, so this fault cannot be replayed. The job now takes these steps:{now}")]
    StepGone { step: String, now: String },
}

/// Choices for one run.
pub struct Options<'a> {
    /// How many scenarios run at the same time.
    pub lanes: usize,
    /// Turns a fault into the command that replays it.
    pub replay_command: &'a dyn Fn(Fault) -> String,
    /// Called with the number of finished scenarios and of all.
    pub progress: &'a dyn Fn(usize, usize),
}

/// A project with its running server.
struct Workshop<'a> {
    project: &'a Project,
    run: &'a RunDir,
    cluster: Cluster,
}

/// Everything about one scenario, before it is judged.
struct Outcome {
    deliveries: Vec<Delivery>,
    states: Vec<Snapshot>,
    effects: Vec<ApiEffect>,
    broken: Vec<Evidence>,
    problems: Vec<String>,
    fired: bool,
}

/// Record the job and run every single fault.
pub async fn explore(project: &Project, run: &RunDir, options: &Options<'_>) -> Result<Report, ExploreError> {
    let start = Instant::now();
    let workshop = Workshop::open(project, run).await?;
    let recording = workshop.record().await?;
    let faults: Vec<(usize, Fault)> = recording
        .delivery
        .steps
        .iter()
        .enumerate()
        .flat_map(|(at, step)| FaultKind::ALL.map(|kind| (at, Fault { kind, step: step.id })))
        .collect();
    let total = faults.len();
    let mut results = Vec::with_capacity(total);
    {
        let (workshop, recording) = (&workshop, &recording);
        let mut running = stream::iter(faults.into_iter().enumerate())
            .map(
                |(order, (at, fault))| async move { (order, workshop.test(recording, at, fault, options, true).await) },
            )
            .buffer_unordered(options.lanes.max(1));
        while let Some(result) = running.next().await {
            results.push(result);
            (options.progress)(results.len(), total);
        }
    }
    results.sort_by_key(|(order, _)| *order);
    let scenarios = results.into_iter().map(|(_, scenario)| scenario).collect();
    Ok(workshop.report(recording, scenarios, start))
}

/// Run one fault again.
pub async fn replay(
    project: &Project,
    run: &RunDir,
    fault: Fault,
    options: &Options<'_>,
) -> Result<Report, ExploreError> {
    let start = Instant::now();
    let workshop = Workshop::open(project, run).await?;
    let recording = workshop.record().await?;
    let steps = &recording.delivery.steps;
    let Some(at) = steps.iter().position(|step| step.id == fault.step) else {
        let now = steps.iter().map(|step| format!("\n  {}  {}", step.id, one_line(&step.text))).collect();
        return Err(ExploreError::StepGone { step: fault.step.to_string(), now });
    };
    let scenario = workshop.test(&recording, at, fault, options, false).await;
    Ok(workshop.report(recording, vec![scenario], start))
}

/// A text without line breaks, for lists.
#[must_use]
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl<'a> Workshop<'a> {
    async fn open(project: &'a Project, run: &'a RunDir) -> Result<Workshop<'a>, ExploreError> {
        let binaries = Binaries::find().map_err(WorldError::from)?;
        let cluster = Cluster::start(run, &binaries).await?;
        cluster.set_up(&project.setup).await?;
        Ok(Workshop { project, run, cluster })
    }

    fn report(&self, recording: Recording, scenarios: Vec<Scenario>, start: Instant) -> Report {
        Report {
            format: FORMAT,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            project: self.project.name.clone(),
            postgres: self.cluster.version().to_owned(),
            recording,
            scenarios,
            seconds: (start.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        }
    }

    /// Run the job without faults, twice. Steps that differ between the two could not be found again.
    async fn record(&self) -> Result<Recording, ExploreError> {
        let first = self.alone().await?;
        let second = self.alone().await?;
        if let Some(reason) = disagreement(&first.delivery.steps, &second.delivery.steps) {
            return Err(ExploreError::CannotJudge(reason));
        }
        Ok(first)
    }

    async fn alone(&self) -> Result<Recording, ExploreError> {
        let mut outcome = self.scenario(None).await?;
        let Some(delivery) = outcome.deliveries.pop() else {
            return Err(ExploreError::CannotJudge("the job was not delivered".into()));
        };
        // A problem explains a failure better than the failure does.
        if !outcome.problems.is_empty() {
            return Err(ExploreError::CannotJudge(outcome.problems.join("\n")));
        }
        if !delivery.ended.succeeded() {
            let output = quoted(&delivery.output);
            return Err(ExploreError::FailsAlone { ended: delivery.ended.describe(), output });
        }
        if delivery.steps.is_empty() {
            return Err(ExploreError::NoSteps(quoted(&delivery.output)));
        }
        if !outcome.broken.is_empty() {
            let broken = outcome.broken.iter().map(|e| format!("\n  {}", describe_evidence(e))).collect();
            return Err(ExploreError::BrokenAlone(broken));
        }
        Ok(Recording { delivery, states: outcome.states, effects: outcome.effects })
    }

    /// Run one fault and judge it.
    async fn test(
        &self,
        recording: &Recording,
        at: usize,
        fault: Fault,
        options: &Options<'_>,
        repeat: bool,
    ) -> Scenario {
        let recorded = &recording.delivery.steps;
        let mut scenario = Scenario {
            fault,
            step_number: at + 1,
            step_text: recorded[at].text.clone(),
            verdict: Verdict::Untested,
            broken: vec![],
            problem: None,
            repeated: None,
            replay: (options.replay_command)(fault),
            deliveries: vec![],
            states: vec![],
            effects: vec![],
        };
        let outcome = match self.scenario(Some(fault)).await {
            Ok(outcome) => outcome,
            Err(error) => {
                scenario.problem = Some(error.to_string());
                return scenario;
            }
        };
        scenario.problem = reason_untested(recorded, &outcome);
        scenario.verdict = match (&scenario.problem, outcome.broken.is_empty()) {
            (Some(_), _) => Verdict::Untested,
            (None, true) => Verdict::Survived,
            (None, false) => Verdict::Broken,
        };
        if scenario.verdict == Verdict::Broken {
            if repeat {
                let again = self.scenario(Some(fault)).await;
                let names = |broken: &[Evidence]| broken.iter().map(|e| e.invariant.clone()).collect::<Vec<_>>();
                scenario.repeated = Some(again.is_ok_and(|again| {
                    reason_untested(recorded, &again).is_none() && names(&again.broken) == names(&outcome.broken)
                }));
            }
            scenario.broken = outcome.broken;
        }
        scenario.deliveries = outcome.deliveries;
        scenario.states = outcome.states;
        scenario.effects = outcome.effects;
        scenario
    }

    /// Deliver the job in a fresh world, with a fault or without.
    async fn scenario(&self, fault: Option<Fault>) -> Result<Outcome, ExploreError> {
        let database = self.cluster.fresh_database().await?;
        let result = self.deliver_and_check(&database, fault).await;
        // Remove it also after an error, but let the first error be the one that is reported.
        let removed = database.remove().await;
        let outcome = result?;
        removed?;
        Ok(outcome)
    }

    async fn deliver_and_check(&self, database: &Database<'_>, fault: Option<Fault>) -> Result<Outcome, ExploreError> {
        let ledger = Ledger::default();
        let apis: Vec<FakeApi> =
            self.project.apis.iter().map(|spec| FakeApi::new(spec.clone(), ledger.clone())).collect();
        let mut outcome = Outcome {
            deliveries: vec![],
            states: vec![database.snapshot().await?],
            effects: vec![],
            broken: vec![],
            problems: vec![],
            fired: false,
        };
        let most = if fault.is_some() { 1 + self.project.retries } else { 1 };
        for number in 1..=most {
            let gate = Gate::new(fault.filter(|_| number == 1));
            let (delivery, record) = self.deliver(database, &apis, &gate, number).await?;
            outcome.fired |= record.fired;
            outcome.problems.extend(record.problems.iter().map(ToString::to_string));
            database.wait_until_unused(SESSION_LIMIT).await?;
            outcome.states.push(database.snapshot().await?);
            let done = delivery.ended.succeeded();
            outcome.deliveries.push(delivery);
            // A job that reports success is not delivered again. Trying again anyway would hide a service
            // that swallows an error.
            if done {
                break;
            }
        }
        outcome.effects = ledger.effects();
        let broken = database.check(&self.project.invariants, &outcome.effects, INVARIANT_LIMIT).await?;
        outcome.broken = broken.into_iter().map(|b| Evidence { invariant: b.name, rows: b.evidence }).collect();
        if fault.is_some() {
            outcome.broken.extend(check_endings(&outcome.deliveries));
        }
        Ok(outcome)
    }

    async fn deliver(
        &self,
        database: &Database<'_>,
        apis: &[FakeApi],
        gate: &Gate,
        number: usize,
    ) -> Result<(Delivery, Record), ExploreError> {
        let postgres = database.proxy().start(gate.clone()).await.map_err(ExploreError::Port)?;
        let mut servers: Vec<ProxyHandle> = Vec::new();
        for api in apis {
            servers.push(api.start(gate.clone(), number).await.map_err(ExploreError::Port)?);
        }
        let database_port = postgres.port();
        let value = |place: &Place| match place {
            Place::DatabaseUrl => format!("postgres://postgres@127.0.0.1:{database_port}/{}", database.name()),
            Place::DatabaseHost => "127.0.0.1".to_owned(),
            Place::DatabasePort => database_port.to_string(),
            Place::DatabaseName => database.name().to_owned(),
            Place::DatabaseUser => "postgres".to_owned(),
            Place::ApiUrl(name) => {
                let at = apis_position(&self.project.apis, name);
                format!("http://127.0.0.1:{}", at.and_then(|at| servers.get(at)).map_or(0, ProxyHandle::port))
            }
        };
        let mut command = self.project.command.iter().map(|part| part.fill(value));
        let command = ServiceCommand {
            program: command.next().unwrap_or_default(),
            args: command.collect(),
            folder: self.project.service_folder.clone(),
            env: self.project.env.iter().map(|(name, text)| (name.clone(), text.fill(value))).collect(),
            time_limit: self.project.time_limit,
        };
        let end = command
            .run(self.run, gate.kill_requested())
            .await
            .map_err(|error| ExploreError::Service(command.program.clone(), error))?;
        if end.exit == Exit::Fault {
            gate.set_dead();
        }
        // Otherwise PostgreSQL first finishes what it received, as it would without a proxy.
        for proxy in std::iter::once(postgres).chain(servers) {
            proxy.finish(GRACE).await;
        }
        gate.set_dead();
        let record = gate.record();
        Ok((Delivery { steps: record.steps.clone(), ended: end.exit.into(), output: end.output }, record))
    }
}

fn apis_position(apis: &[crashwalk_proxy::ApiSpec], name: &str) -> Option<usize> {
    apis.iter().position(|api| api.name == name)
}

/// Why an outcome says nothing about the fault.
fn reason_untested(recorded: &[Step], outcome: &Outcome) -> Option<String> {
    if !outcome.problems.is_empty() {
        return Some(outcome.problems.join("\n"));
    }
    let hit = outcome
        .deliveries
        .first()
        .and_then(|delivery| delivery.steps.iter().find(|step| matches!(step.reply, Reply::Killed | Reply::Lost)));
    match hit {
        Some(hit) if outcome.fired => mistaken(recorded, hit),
        Some(_) | None => {
            let ended = outcome
                .deliveries
                .first()
                .map_or_else(String::new, |d| format!(" ({}, after {} steps)", d.ended.describe(), d.steps.len()));
            Some(format!("the fault never fired: the service did not complete the step this time{ended}"))
        }
    }
}

/// Failing loudly is acceptable, staying stuck is not.
fn check_endings(deliveries: &[Delivery]) -> Vec<Evidence> {
    let evidence = |name: &str, chosen: Vec<(usize, Ended)>| Evidence {
        invariant: name.to_owned(),
        rows: Table {
            columns: vec!["delivery".into(), "ended".into()],
            rows: chosen
                .into_iter()
                .map(|(at, ended)| vec![Some((at + 1).to_string()), Some(ended.describe())])
                .collect(),
            ..Table::default()
        },
    };
    let numbered = || deliveries.iter().map(|delivery| delivery.ended).enumerate();
    let slow: Vec<(usize, Ended)> = numbered().filter(|(_, ended)| *ended == Ended::TimeLimit).collect();
    let mut found = Vec::new();
    if !slow.is_empty() {
        found.push(evidence(EVERY_DELIVERY_ENDS, slow));
    }
    if let Some(last) = numbered().next_back().filter(|(_, ended)| !ended.succeeded() && *ended != Ended::TimeLimit) {
        found.push(evidence(LAST_DELIVERY_SUCCEEDS, vec![last]));
    }
    found
}

/// One line that names the invariant and shows the rows that break it.
#[must_use]
pub fn describe_evidence(evidence: &Evidence) -> String {
    let rows = &evidence.rows;
    let shown: Vec<String> = rows
        .rows
        .iter()
        .take(3)
        .map(|row| {
            let pairs = rows.columns.iter().zip(row);
            let pairs = pairs.map(|(name, value)| format!("{name}={}", value.as_deref().unwrap_or("NULL")));
            pairs.collect::<Vec<_>>().join(" ")
        })
        .collect();
    let more = if rows.cut || rows.rows.len() > shown.len() { "; ..." } else { "" };
    format!("not true: {}  [{}{more}]", evidence.invariant, shown.join("; "))
}

fn quoted(output: &str) -> String {
    let output = output.trim_end();
    if output.is_empty() {
        return String::new();
    }
    let lines: String = output.lines().map(|line| format!("\n  | {line}")).collect();
    format!("\nThe service printed:{lines}")
}
