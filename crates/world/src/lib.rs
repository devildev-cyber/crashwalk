//! The world of a scenario: a private PostgreSQL server that exists only for the run, and a fresh
//! database for every scenario.

pub mod binaries;
pub mod cluster;
pub mod inspect;

pub use binaries::Binaries;
pub use cluster::{Cluster, Database, WorldError};
pub use inspect::{BrokenInvariant, Invariant, Snapshot, Table};
