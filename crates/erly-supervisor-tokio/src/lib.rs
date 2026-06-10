//! Async tokio client for the `supervisor` BIF family.
//!
//! The async counterpart of `erly-supervisor-blocking`. Wraps the same
//! sans-io codec (`erly-supervisor`) via `AsyncClient` from
//! `erly-rpc-tokio`.
//!
//! The primary entry point is [`SupervisorClient`]. See the crate's scope doc
//! at `docs/crates/erly-supervisor-tokio.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::SupervisorClient;
pub use error::SupervisorClientError;

// Re-export codec types tool builders routinely need so they don't have to
// depend on `erly-supervisor` directly for the common cases.
pub use erly_supervisor::{
    ChildCounts, ChildInfo, ChildMutationReason, ChildState, ChildType, RestartChildOk,
    StartChildResult,
};

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
