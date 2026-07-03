//! Thin async bridge over `erly-genserver-core`.
//!
//! `erly-genserver-tokio` wires the substrate-generic gen_server model from
//! `erly-genserver-core` onto `erly-node-tokio`'s async runtime. It adds only
//! the async-specific pieces on top of the shared core:
//!
//! - The [`AsyncGenServer`] callback trait with async methods (`init`,
//!   `handle_call`, `handle_cast`, `handle_info`, `handle_sys`, `terminate`)
//!   returning `impl Future + Send`.
//! - [`spawn_genserver`]: the async entry point (allocates a pid via the
//!   substrate seam, calls `G::init`, spawns the drive loop as a tokio task).
//!
//! All other public items -- the reply enums ([`CallReply`], [`CastReply`],
//! [`InfoReply`], [`SysReply`]), routing types, mapper helpers, and error
//! type -- are re-exported from `erly-genserver-core` so consumers of
//! `erly-genserver-tokio` get them without an extra dep.
//!
//! ## Parity with the blocking sibling
//!
//! As of this crate's current version, `erly-genserver-tokio` reaches full
//! behavioural parity with `erly-genserver-blocking`:
//!
//! - `handle_sys` with a default-ignore implementation (matching
//!   [`GenServer::handle_sys`](erly_genserver_core::GenServer::handle_sys)).
//! - `SubstrateEvent`-based routing via core's [`classify`] (identical
//!   semantics across sync and async siblings; routing drift is eliminated).
//! - OTP-faithful `terminate_local` init teardown on `G::init` failure.
//! - Killed-mailbox interception: `MailboxEvent::Killed` is intercepted before
//!   the `SubstrateEvent::from` conversion (which would map it to `Exit` and
//!   misroute it to `handle_info`). The real exit reason is forwarded verbatim
//!   to `terminate`, matching OTP's `gen_server.erl:2377-2379`.
//!
//! ## Node events in the convenience driver
//!
//! [`spawn_genserver`]'s built-in drive loop pumps node events (peer
//! connect/disconnect) via [`handle_node_event`] on every iteration, using
//! `Node::pending_events_notified` so the `select!` wakes promptly without
//! a polling tick. `SubstrateEvent::NodeUp` / `NodeDown` are delivered to
//! `handle_info` as `{nodeup, NodeName}` / `{nodedown, NodeName}` terms,
//! matching OTP gen_server behaviour.
//!
//! ## Layer
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-genserver-core` (8, same-layer DAG per ADR 0009) and
//! `erly-node-tokio` (7). See `docs/crates/erly-genserver-tokio.md` for full
//! scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod drive;

pub use drive::{AsyncGenServer, handle_node_event, spawn_genserver};
pub use erly_genserver_core::{
    ApplyResult, CallReply, CastReply, Dispatch, GenServerError, InfoReply, Outcome, SysReply,
    SystemMessage, Timeout, TimeoutTimer, TimerVerdict, apply_outcome, classify,
    outcome_from_call_reply, outcome_from_cast_reply, outcome_from_info_reply,
    outcome_from_sys_reply,
};
