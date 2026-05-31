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
//! [`InfoReply`], [`SysReply`]), dispatch helpers, and error type -- are
//! re-exported from `erly-genserver-core` so consumers of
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
//! ## Limitation shared with the blocking sibling
//!
//! The convenience driver [`spawn_genserver`] waits on the mailbox only and
//! does not pump node events. `SubstrateEvent::NodeUp` / `NodeDown` arms are
//! handled correctly by [`classify`] (so a BYO loop feeding node events works),
//! but the shipped driver does not deliver them. A proper fix requires the tokio
//! awaitable node-event primitive (a node-tier change); tracked in `backlog.md`
//! (latent bugs #1/#2).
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

pub use drive::{AsyncGenServer, spawn_genserver};
pub use erly_genserver_core::{
    ApplyResult, CallReply, CastReply, Dispatch, GenServerError, InfoReply, Outcome, SysReply,
    apply_outcome, classify, dispatch_event, outcome_from_call_reply, outcome_from_cast_reply,
    outcome_from_info_reply, outcome_from_sys_reply,
};
