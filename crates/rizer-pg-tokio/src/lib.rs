//! Async tokio client for the `pg` BIF family.
//!
//! The async counterpart of `rizer-pg-blocking`. Wraps the same
//! sans-io codec (`rizer-pg`) via `AsyncClient` from `rizer-rpc-tokio`.
//!
//! The primary entry point is [`PgClient`]. See the crate's scope doc
//! at `docs/crates/rizer-pg-tokio.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::PgClient;
pub use error::PgClientError;
