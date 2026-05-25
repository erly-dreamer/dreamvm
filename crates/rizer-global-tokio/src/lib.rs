//! Async tokio client for the `global` BIF family.
//!
//! The async counterpart of `rizer-global-blocking`. Wraps the same
//! sans-io codec (`rizer-global`) via `AsyncClient` from `rizer-rpc-tokio`.
//!
//! The primary entry point is [`GlobalClient`]. See the crate's scope doc
//! at `docs/crates/rizer-global-tokio.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::GlobalClient;
pub use error::GlobalClientError;
