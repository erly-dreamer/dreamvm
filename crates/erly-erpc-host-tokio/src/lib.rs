//! erpc spawn-request handler hosted by `erly-node-tokio`.
//!
//! See `docs/crates/erly-erpc-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-tokio` (layer 7).
//!
//! # Status
//!
//! Handles `erpc:execute_call/4` spawn requests via the event-based spawn
//! model (ADR 0034/0035): `NodeEvent::SpawnRequest` events are fed to
//! `ErpcHost::handle_node_events` over a `NodeSubstrateGuard`; valid erpc
//! calls are accepted and dispatched as tokio tasks; results are drained back
//! via `drain_results`. There is no `SpawnDecision::Defer` or synchronous
//! `SpawnHandler` callback.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod call;
mod error;
mod host;

pub use call::ErpcCall;
pub use error::ErpcHostError;
pub use host::{DEFAULT_REPLY_CHANNEL_CAPACITY, ErpcHost};
