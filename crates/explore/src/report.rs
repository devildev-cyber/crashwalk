//! What a run found out. This is also the JSON format, and what the timeline shows.

use crashwalk_proxy::{ApiEffect, Fault, Step};
use crashwalk_supervisor::Exit;
use crashwalk_world::{Snapshot, Table};
use serde::{Deserialize, Serialize};

/// Raised when a field changes its meaning or disappears.
pub const FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub format: u32,
    /// The version of Crashwalk that wrote it.
    pub version: String,
    pub project: String,
    pub postgres: String,
    pub recording: Recording,
    pub scenarios: Vec<Scenario>,
    pub seconds: f64,
}

/// The job without faults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    pub delivery: Delivery,
    /// Before and after the delivery.
    pub states: Vec<Snapshot>,
    pub effects: Vec<ApiEffect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// Every invariant held.
    Survived,
    Broken,
    /// Nothing can be said, for example because the fault never fired. This is not a pass.
    Untested,
}

/// One fault and what followed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    pub fault: Fault,
    /// The position of the step in the recording, from 1. Only for people: the id identifies the step.
    pub step_number: usize,
    pub step_text: String,
    pub verdict: Verdict,
    /// What went wrong.
    pub broken: Vec<Evidence>,
    /// Why the scenario is untested.
    pub problem: Option<String>,
    /// For a broken scenario: whether a second run broke the same invariants.
    pub repeated: Option<bool>,
    /// A command that shows this scenario again.
    pub replay: String,
    pub deliveries: Vec<Delivery>,
    /// Before the first delivery, and after each one.
    pub states: Vec<Snapshot>,
    pub effects: Vec<ApiEffect>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub invariant: String,
    pub rows: Table,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub steps: Vec<Step>,
    pub ended: Ended,
    /// The end of what the service printed.
    pub output: String,
}

/// How a delivery ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "how")]
pub enum Ended {
    Exit {
        code: i32,
    },
    Signal {
        number: i32,
    },
    /// The planned kill.
    Killed,
    TimeLimit,
}

impl From<Exit> for Ended {
    fn from(exit: Exit) -> Self {
        match exit {
            Exit::Code(code) => Ended::Exit { code },
            Exit::Signal(number) => Ended::Signal { number },
            Exit::Fault => Ended::Killed,
            Exit::TimeLimit => Ended::TimeLimit,
        }
    }
}

impl Ended {
    #[must_use]
    pub fn succeeded(self) -> bool {
        self == Ended::Exit { code: 0 }
    }

    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Ended::Exit { code } => format!("exit code {code}"),
            Ended::Signal { number } => format!("ended by signal {number}"),
            Ended::Killed => "killed by the fault".to_owned(),
            Ended::TimeLimit => "still running at the time limit".to_owned(),
        }
    }
}

/// How many scenarios had each verdict.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub survived: usize,
    pub broken: usize,
    pub untested: usize,
}

impl Report {
    #[must_use]
    pub fn counts(&self) -> Counts {
        let count = |verdict| self.scenarios.iter().filter(|s| s.verdict == verdict).count();
        Counts {
            survived: count(Verdict::Survived),
            broken: count(Verdict::Broken),
            untested: count(Verdict::Untested),
        }
    }
}
