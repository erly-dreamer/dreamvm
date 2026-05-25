//! Async tokio client for the `supervisor` BIF family.
//!
//! The async counterpart of `rizer-supervisor-blocking`. Wraps the same
//! sans-io codec (`rizer-supervisor`) via `AsyncClient` from
//! `rizer-rpc-tokio`.
//!
//! The primary entry point is [`SupervisorClient`]. See the crate's scope doc
//! at `docs/crates/rizer-supervisor-tokio.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::SupervisorClient;
pub use error::SupervisorClientError;

// Re-export codec types tool builders routinely need so they don't have to
// depend on `rizer-supervisor` directly for the common cases.
pub use rizer_supervisor::{
    ChildCounts, ChildInfo, ChildMutationReason, ChildState, ChildType, RestartChildOk,
    StartChildResult,
};
