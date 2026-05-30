//! erpc spawn-request host, generic over the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (ADR 0034).
//!
//! An [`ErpcHost`] reacts to inbound `SubstrateEvent::SpawnRequest` events with
//! MFA `erpc:execute_call/4`, dispatches them to a consumer-supplied callback on
//! a crossbeam thread pool, and replies via the OTP erpc wire protocol:
//!
//! 1. `SpawnResponse::Accepted { pid }` -- a local pid allocated for the spawned
//!    process, sent via `NodeSubstrate::reply_spawn_request`.
//! 2. `exit(pid, {Ref, return, ReturnValue})` -- the monitor-down delivery that
//!    the OTP caller's `erpc:call` unwraps as the return value.
//!
//! The same host logic serves `erly-node-blocking`, `erly-node-tokio`, and a
//! bring-your-own cooperative scheduler (DREAM): there is no installed
//! spawn-handler; every inbound request surfaces as an event the host answers in
//! the consumer's own event loop.
//!
//! # Wire protocol
//!
//! OTP's `erpc:call/4` uses the dist `SPAWN_REQUEST` / `SPAWN_REPLY` pair
//! (requires `DFLAG_SPAWN`, introduced in OTP 23). The spawned process exits
//! with a structured term that carries the call result:
//!
//! | Outcome         | Exit reason tuple                         |
//! |-----------------|-------------------------------------------|
//! | Normal return   | `{Ref, return, ReturnValue}`              |
//! | throw           | `{Ref, throw, Reason}`                    |
//! | exit            | `{Ref, exit, Reason}`                     |
//! | error           | `{Ref, error, Reason, StackTrace}`        |
//!
//! `ErpcHost` produces only the `return` and `error` shapes. The consumer's
//! handler returns a `Term` on success; panics are translated to
//! `{Ref, error, erpc_panic, []}`.
//!
//! # Scope reduction
//!
//! Shipped in the initial release:
//! - Basic spawn-and-reply path via the `SubstrateEvent::SpawnRequest` event.
//! - Thread pool via crossbeam channels.
//!
//! Deferred (see `docs/crates/erly-erpc-host-blocking.md` Out-of-scope):
//! - Alias-reply pattern (OTP 24+ `{alias, MRef}` tag).
//! - Reply-mode flags (`no_reply`, `error_only`).
//! - `noconnection` handling.
//! - `spawn_request_abandon` (OTP 26+).
//!
//! # OTP version compatibility
//!
//! Requires OTP 23+ (erpc + `DFLAG_SPAWN`). Peer-OTP range pinned in
//! `docs/crates/erly-erpc-host-blocking.md`.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); depends on `erly-node-blocking` (layer 7)
//! for the concrete `handle_node_events` bridge.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod call;
mod error;
mod host;

pub use call::ErpcCall;
pub use error::ErpcHostError;
pub use host::{ErpcEvent, ErpcHost};
