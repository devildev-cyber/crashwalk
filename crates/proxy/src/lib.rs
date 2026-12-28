//! The service under test talks to PostgreSQL and to its APIs through this crate. Every request it
//! sends is a step. The [`gate`] numbers the steps, decides where the fault goes, and keeps a record.

pub mod api;
pub mod gate;
pub mod identity;
mod listener;
pub mod postgres;
pub mod wire;

pub use api::{ApiEffect, ApiSpec, FakeApi, Idempotency, Ledger, RouteSpec};
pub use gate::{Fault, FaultKind, Gate, Problem, Reply, Step, StepKind};
pub use identity::StepId;
pub use listener::ProxyHandle;
pub use postgres::PostgresProxy;
