//! Processes and folders that belong to a run, and nothing else.
//!
//! Everything a run creates can be recognised later: its folder holds a lock for as long as the run
//! lives, and its processes carry the run's id in their environment. That makes it safe to clean up
//! after a run that was itself killed.

pub mod process;
pub mod run_dir;
pub mod service;
pub mod signals;

pub use run_dir::{RunDir, RunDirError};
pub use service::{Exit, ServiceCommand, ServiceEnd};
