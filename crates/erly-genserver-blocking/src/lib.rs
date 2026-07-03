//! Thin blocking bridge over `erly-genserver-core`.
//!
//! This crate adds two concrete pieces on top of the substrate-generic model:
//!
//! - [`run_drive_loop`] -- the blocking convenience driver that owns the wait.
//!   Each iteration drives `Node::poll` first (pumping I/O and dispatching
//!   peer connect/disconnect events through the gen_server callbacks), then
//!   `Mailbox::recv`. Without the poll step, remote peer messages never arrive
//!   and `SubstrateEvent::NodeUp` / `NodeDown` dispatch arms are unreachable.
//!
//! - [`handle_node_event`] -- the per-event helper for BYO drive loops: maps
//!   `NodeEvent::PeerConnected` / `PeerDisconnected` from `Node::poll`'s
//!   return value onto `SubstrateEvent::NodeUp` / `NodeDown` and dispatches
//!   through `dispatch_event` + `apply_outcome`. Other `NodeEvent` variants
//!   are silently ignored.
//!
//! All other public items -- the [`GenServer`] trait, reply enums, dispatch
//! helpers, and error type -- are re-exported from `erly-genserver-core` so
//! existing consumers of `erly-genserver-blocking` keep working unchanged.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-genserver-core` (8, same-layer DAG per ADR 0009) and
//! `erly-node-blocking` (7) for the concrete `run_drive_loop`. See
//! `docs/crates/erly-genserver-blocking.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod drive;

pub use drive::{handle_node_event, run_drive_loop};
pub use erly_genserver_core::{
    ApplyResult, CallReply, CastReply, Dispatch, GenServer, GenServerError, InfoReply, Outcome,
    SysReply, SystemMessage, Timeout, TimeoutTimer, TimerVerdict, apply_outcome, classify,
    dispatch_event, outcome_from_call_reply, outcome_from_cast_reply, outcome_from_info_reply,
    outcome_from_sys_reply, spawn_genserver,
};
