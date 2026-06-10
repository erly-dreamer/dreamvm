//! Async tokio client for the `pg` BIF family.
//!
//! The async counterpart of `erly-pg-blocking`. Wraps the same
//! sans-io codec (`erly-pg`) via `AsyncClient` from `erly-rpc-tokio`.
//!
//! The primary entry point is [`PgClient`]. See the crate's scope doc
//! at `docs/crates/erly-pg-tokio.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::PgClient;
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
pub use error::PgClientError;
