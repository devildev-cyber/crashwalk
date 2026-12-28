//! Finds out what a job does step by step, breaks it at every step, and judges the outcome.

pub mod explorer;
pub mod project;
pub mod report;
mod steps;

pub use crashwalk_proxy::{Fault, FaultKind, Reply};
pub use explorer::{explore, replay, ExploreError, Options};
pub use project::{Project, ProjectError};
pub use report::{Counts, Delivery, Ended, Evidence, Recording, Report, Scenario, Verdict};
