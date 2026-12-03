//! Sans-io state machine for OTP `rpc:call`, `rpc:cast`, and `erpc:call`.
//!
//! Encodes typed RPC requests as [`crate::DistMessage`] values and
//! matches inbound [`crate::DistEvent`] replies back to the pending
//! caller. Owns no sockets, no timers, no runtime; the caller drives the
//! underlying connection (typically via `crate::blocking` or
//! `crate::tokio`) and feeds the codec dist events as they arrive.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_etf::Term;
//! use erly_dist::DistEvent;
//! use erly_dist::rpc::{LocalCaller, Rpc, Status};
//! use erly_symbols::{Atom, NodeName};
//! use std::num::NonZeroU32;
//!
//! # fn next_peer_event() -> Option<DistEvent> { None }
//! #
//! let local = LocalCaller::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     NonZeroU32::new(1).unwrap(),
//! );
//! let mut rpc = Rpc::new(local, /* spawn_negotiated = */ true);
//!
//! // Encode a call: returns a pending id and the wire message to send.
//! let (id, outbound) = rpc.call(
//!     Atom::known("erlang"),
//!     Atom::known("node"),
//!     Term::Nil,
//! );
//!
//! // Hand `outbound` to your dist adapter, then feed each inbound
//! // DistEvent to the state machine until it reports a match. Drain
//! // `take_outbound` after every event: the state machine may owe the
//! // peer an automatic reply on the caller's behalf (today only a
//! // `MONITOR_P_EXIT { noproc }` answer against our synthesised pid).
//! while let Some(event) = next_peer_event() {
//!     if rpc.on_event(event).is_some() {
//!         break;
//!     }
//!     while let Some(reply) = rpc.take_outbound() {
//!         // hand `reply` to your dist adapter
//!     }
//! }
//!
//! match rpc.poll(id) {
//!     Status::Ready(reply) => { /* use the reply term */ }
//!     Status::Pending => { /* still waiting */ }
//!     Status::Unknown => { /* cancelled or already polled */ }
//! }
//! ```
//!
//! ## Background
//!
//! OTP's `rpc` module offers two wire shapes for invoking code on a remote
//! node:
//!
//! - **The modern erpc path** (`erpc:call/4` and `erpc:cast/4`, plus the
//!   `rpc:call/4,5` and `rpc:cast/4` wrappers, which delegate to `erpc`)
//!   spawns a worker on the remote node via `spawn_request`. `erpc:call`
//!   awaits the worker's result or its failure; `erpc:cast` requests no
//!   reply (`{reply, no}`) and returns without waiting for the worker.
//!   Requires the underlying dist handshake to have negotiated
//!   `DFLAG_SPAWN`.
//! - **The legacy rex path** (`rpc:block_call/4,5`, which still routes
//!   through the `rex` gen_server in today's OTP, and the raw
//!   `{'$gen_call', From, {call, M, F, A, GL}}` envelope every `rex`
//!   accepts) lands the request as a gen_server call to the `rex` server
//!   registered on every node; the reply arrives as a message to the
//!   caller's alias.
//!
//! [`Rpc`] exposes both: the `call` / `cast` / `block_call` verbs speak the
//! legacy rex envelope and require a peer that serves it, meaning a `rex`
//! gen_server registered under the name `rex`; the dist handshake
//! establishes the connection but not that registration. The `erpc_call` /
//! `erpc_cast` verbs speak the modern path.
//!
//! If you are coming from Rust and have not worked with BEAM distribution:
//! every wire value below is an Erlang term, modelled here by
//! [`erly_etf::Term`]. The `DistMessage` and `DistEvent` types this module
//! produces and consumes are the same ones [`crate`] uses for raw
//! node-to-node traffic; [`crate::rpc`] is a typed layer above them.
//!
//! ## Main types
//!
//! - [`Rpc`] - the state machine. Construct once per local caller identity;
//!   drive request/reply cycles via `call` / `cast` / `poll` / `on_event`.
//! - [`LocalCaller`] - the local node name and registration-assigned
//!   creation the state machine claims on the wire.
//! - [`PendingId`] - opaque handle to a pending call, returned by every
//!   call-shape encoder and passed to [`Rpc::poll`].
//! - [`Status`] - the result of polling a pending call: still in flight,
//!   matched a reply, or unknown.
//! - [`ErpcReply`] - typed decoding of the worker exit reason for erpc calls.
//! - [`GenServerTarget`] / [`GleaderSlot`] / [`ErpcOptions`] - per-verb knobs.
//! - [`RpcEnvelope`] - shared envelope type returned by sibling BIF-codec
//!   modules (`erly-inspect`'s `net_kernel`, `global`, `supervisor`, ...)
//!   for direct feed into [`Rpc::call`].
//! - [`is_badrpc`] - borrow OTP's `{badrpc, Reason}` envelope reason.
//! - [`take_badrpc_reason`] - move the reason from an owned envelope.
//!
//! ## Related modules
//!
//! - [`crate`] - the distribution protocol codec this module builds on
//!   (`DistMessage` / `DistEvent` / `Connection`).
//! - `crate::blocking` / `crate::tokio` - runtime clients that
//!   drive a dist connection end-to-end.
//! - `erly-inspect` - sibling BIF-codec modules (`net_kernel`, `global`,
//!   `supervisor`, `sys`, `system_info`, ...) whose encoders return
//!   [`RpcEnvelope`].
//!
//! ## Runtime stance
//!
//! Sans-io: no sockets, no timers, no threads, no logging. The state machine
//! is a `Send + Sync + 'static` value type; the caller owns one machine and
//! may move it between threads.
//!
//! Timeouts are not enforced here. The state machine has no clock; the
//! adapter or caller drives cancellation via [`Rpc::cancel`] when a
//! deadline fires.
//!
//! Two limitations worth noting:
//!
//! - The `erpc_call` / `erpc_cast` family returns [`SpawnNotNegotiated`] if
//!   the underlying handshake did not negotiate `DFLAG_SPAWN`. Construct
//!   [`Rpc::new`] with `spawn_negotiated = true` only when the connection
//!   has negotiated it.
//! - The default caller pid is synthesised and has no real mailbox. The
//!   state machine auto-replies `MONITOR_P_EXIT { reason: noproc }` to any
//!   peer that monitors it (mirroring OTP's behaviour for monitors against
//!   non-existent pids), but it cannot receive ordinary messages. Use
//!   [`Rpc::with_self_pid`] to bind the state machine to a real local pid
//!   when running inside a host that owns one; the bound pid's monitor
//!   handling then stays with the hosting registry, and this state machine
//!   leaves those signals to it.

mod envelope;
mod error;
mod helpers;
mod identity;
mod state;

pub use envelope::{
    QueryCall, RpcCall, RpcCallEnvelope, RpcCast, RpcEnvelope, StatelessRpcEnvelope,
};
pub use error::SpawnNotNegotiated;
pub use helpers::{is_badrpc, take_badrpc_reason};
pub use identity::{LocalCaller, ZeroCreation};
pub use state::{ErpcOptions, ErpcReply, GenServerTarget, GleaderSlot, PendingId, Rpc, Status};

// The wire vocabulary `Rpc` trades in. Every request method returns a
// `DistMessage`, `on_event` consumes a `DistEvent`, `close_reason`
// hands back a `NodeDownReason`, and arguments and replies are `Term`s
// addressed by `Atom` / `Pid` / `Ref` / `NodeName`. A caller cannot
// drive the state machine without naming all of these, so name them
// here rather than making every consumer depend on this crate,
// erly-etf and erly-symbols directly.
pub use crate::{DistEvent, DistMessage, NodeDownReason};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName, Pid, Ref};
