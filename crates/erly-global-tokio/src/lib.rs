//! Async tokio client for the `global` BIF family.
//!
//! The async counterpart of `erly-global-blocking`. Wraps the same
//! sans-io codec (`erly-global`) via `AsyncClient` from `erly-rpc-tokio`.
//!
//! The primary entry point is [`GlobalClient`]. See the crate's scope doc
//! at `docs/crates/erly-global-tokio.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::GlobalClient;
pub use error::GlobalClientError;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
