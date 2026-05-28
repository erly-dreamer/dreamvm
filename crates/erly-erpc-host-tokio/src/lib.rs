//! erpc spawn-request handler hosted by `erly-node-tokio`.
//!
//! See `docs/crates/erly-erpc-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-tokio` (layer 7).
//!
//! # Status
//!
//! Handles `erpc:execute_call/4` spawn requests by returning
//! `SpawnDecision::Defer`, accepting them from the async drive loop, running
//! the consumer future on a tokio task, and delivering the result through
//! `Node::exit`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod call;
mod error;
mod host;

pub use call::ErpcCall;
pub use error::ErpcHostError;
pub use host::{ErpcEvent, ErpcHost};
