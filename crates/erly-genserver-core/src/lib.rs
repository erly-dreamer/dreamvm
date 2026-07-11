//! Runtime-neutral gen_server core for Rust-side BEAM processes.
//!
//! `erly-genserver-core` is the substrate-generic, sans-io heart of the
//! `erly-genserver` family. A bring-your-own-runtime consumer (DREAM) links
//! directly here; `erly-genserver-blocking` and `erly-genserver-tokio` are
//! thin bridges that wire this crate onto the two shipped node runtimes.
//!
//! The crate holds everything that is genuinely runtime-neutral:
//!
//! - The [`GenServer`] callback trait and reply enums
//!   ([`CallReply`], [`CastReply`], [`InfoReply`], [`SysReply`],
//!   [`ContinueReply`]).
//! - [`dispatch_continue`] -- the OTP `handle_continue/2` step (the
//!   init-returns-fast contract): dispatch a `{continue, Continue}` through
//!   [`GenServer::handle_continue`] before the next mailbox message. Pure.
//! - [`Outcome`] and [`ApplyResult`] -- the dispatch product and apply result.
//! - [`GenServerError`] -- generic over the substrate error `E`.
//! - [`classify`] -- the routing decision (which callback an event drives and
//!   with what argument), plus the `outcome_from_*` mappers. Pure; no I/O.
//! - [`dispatch_event`] -- the ready-made sync dispatch surface over
//!   [`classify`] + the mappers.
//! - [`spawn_genserver`] -- an init+spawn sequence inspired by OTP's
//!   `gen_server:init_it/6` over any
//!   [`NodeSubstrate`](erly_node_substrate::NodeSubstrate); see the function
//!   doc for simplifications relative to OTP.
//! - [`apply_outcome`] -- performs reply I/O via the substrate seam and
//!   reports loop continuation. Generic over `St` (not a callback trait) so
//!   both runtimes call it.
//! - [`Timeout`] + [`TimeoutTimer`] -- the receive-timeout leg (OTP's
//!   `{noreply, State, Timeout}` / `{reply, Reply, State, Timeout}` / `{ok,
//!   State, Timeout}`), expressed over the substrate `start_timer` /
//!   `cancel_timer` ops. A drive loop threads each inbound event through
//!   [`TimeoutTimer::intercept`] and arms what the applied outcome requested.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends only on
//! `erly-node-substrate` (6), `erly-symbols` (1), `erly-etf` (2). See
//! `docs/crates/erly-genserver-core.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod callback;
mod dispatch;
mod error;
mod timeout;

pub use callback::{CallReply, CastReply, ContinueReply, GenServer, InfoReply, SysReply};
pub use dispatch::{
    ApplyResult, ContinueApply, Dispatch, Outcome, apply_outcome, classify, dispatch_continue,
    dispatch_event, outcome_from_call_reply, outcome_from_cast_reply, outcome_from_info_reply,
    outcome_from_sys_reply, spawn_genserver,
};
pub use error::GenServerError;
pub use timeout::{Timeout, TimeoutTimer, TimerVerdict};

// Re-export `SystemMessage` so consumers implementing `GenServer::handle_sys`
// can name the parameter type without taking a direct dep on
// `erly-node-substrate`.
pub use erly_node_substrate::SystemMessage;
