//! erpc spawn-request handler hosted by `rizer-node-blocking`.
//!
//! An [`ErpcHost`] intercepts inbound `SPAWN_REQUEST` messages with MFA
//! `erpc:execute_call/4`, dispatches them to a consumer-supplied callback on
//! a crossbeam thread pool, and replies via the OTP erpc wire protocol:
//!
//! 1. `SPAWN_REPLY` with `SpawnResponse::Accepted { pid }` -- allocates a
//!    local pid for the spawned process.
//! 2. `Node::exit(pid, {Ref, return, ReturnValue})` -- the monitor-down
//!    delivery that the OTP caller's `erpc:call` unwraps as the return value.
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
//! - Basic spawn-and-reply path via the `SpawnDecision::Defer` hook.
//! - Thread pool via crossbeam channels.
//!
//! Deferred (see `docs/crates/rizer-erpc-host-blocking.md` Out-of-scope):
//! - Alias-reply pattern (OTP 24+ `{alias, MRef}` tag).
//! - Reply-mode flags (`no_reply`, `error_only`).
//! - `noconnection` handling.
//! - `spawn_request_abandon` (OTP 26+).
//!
//! # OTP version compatibility
//!
//! Requires OTP 23+ (erpc + `DFLAG_SPAWN`). Peer-OTP range pinned in
//! `docs/crates/rizer-erpc-host-blocking.md`.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `rizer-node-blocking` (layer 7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod call;
mod error;
mod host;

pub use call::ErpcCall;
pub use error::ErpcHostError;
pub use host::{ErpcEvent, ErpcHost};
