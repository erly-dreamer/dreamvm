//! Answer inbound `erpc:call` requests from a blocking (thread-pool) Rust node.
//!
//! [`ErpcHost`] reacts to inbound spawn-request events whose MFA is
//! `erpc:execute_call/4`, dispatches the caller's callback on a crossbeam
//! thread pool, and replies over the OTP erpc wire protocol: a local pid is
//! allocated and reported as `Accepted`, then the call result is delivered as
//! `exit(pid, {Ref, return, ReturnValue})` for the caller's `erpc:call` to
//! unwrap.
//!
//! ## Quick start
//!
//! ```ignore
//! use erly_erpc_host_blocking::ErpcHost;
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//! use erly_node_blocking::{Node, NodeConfig};
//! use std::time::Duration;
//!
//! let mut node = Node::start_no_epmd(NodeConfig::default())?;
//!
//! // Each inbound erpc:call runs this closure on a worker thread; its `Term`
//! // return value becomes the caller's erpc:call result.
//! let mut host = ErpcHost::build(|call| {
//!     let _ = (&call.module, &call.function, call.args.as_ref());
//!     Term::Atom(Atom::known("ok"))
//! }, 4);
//!
//! loop {
//!     let events = node.poll(Duration::from_millis(100));
//!     host.handle_node_events(events, &mut node)?;
//!     host.drain_results(&mut node)?;
//! }
//! ```
//!
//! ## Background
//!
//! OTP's `erpc:call/4` (introduced in OTP 23 as the stricter successor to the
//! older `rpc` module) spawns a process on the peer node via the dist
//! `SPAWN_REQUEST` / `SPAWN_REPLY` pair and reads the return value out of the
//! spawned process's exit reason. A Rust-side node that wants to *answer*
//! `erpc:call` must allocate a pid for each request, run the user's code, and
//! deliver the result as a monitor-down exit signal.
//!
//! If you are coming from Rust: in Erlang, a remote function call is not an
//! HTTP-style request/response. The caller spawns a process on the peer node,
//! monitors it, and reads the return value from the process's exit reason.
//! This host implements the peer (server) side of that exchange.
//!
//! The host dispatches each accepted call to a worker thread from a bounded
//! crossbeam pool; the caller's handler is an ordinary `Fn(ErpcCall) -> Term`
//! closure, with no async runtime required. The substrate-facing methods are
//! generic over [`erly_node_substrate::NodeSubstrate`], so a custom substrate
//! can drive the same host; [`ErpcHost::handle_node_events`] is the ready-made
//! bridge for `erly-node-blocking`'s `Node`.
//!
//! ## Main entry points
//!
//! - [`ErpcHost`] - the host handle. Construct via [`ErpcHost::build`].
//! - [`ErpcHost::handle_node_events`] - feed drained `NodeEvent`s from the
//!   blocking `Node` into the host.
//! - [`ErpcHost::drain_results`] - deliver completed call results as exit
//!   signals via the substrate.
//! - [`ErpcCall`] - the decoded inbound request handed to your handler.
//! - [`ErpcHostError`] - typed errors from substrate operations.
//!
//! ## Related crates
//!
//! - `erly-erpc-host-tokio` - the async sibling, which dispatches handlers via
//!   `tokio::spawn` instead of a thread pool.
//! - `erly-node-blocking` - the blocking node whose events this host binds to.
//! - `erly-node-substrate` - the runtime abstraction the host logic is generic
//!   over.
//!
//! ## Runtime stance
//!
//! Blocking. Handler closures run on a fixed-size crossbeam worker thread pool
//! (set at construction); panics in a handler are caught and reported as
//! `{Ref, error, erpc_panic, [{M, F, A, []}]}`. The host-facing methods
//! (`handle_event`, `handle_node_events`, `drain_results`) are synchronous.
//!
//! A handler returns an [`ErpcOutcome`] (or a bare [`Term`], taken as
//! `ErpcOutcome::Return`) so it can select the exit-reason class the caller
//! observes: `return`, `throw`, `exit`, an erpc protocol error, or an
//! application error
//! (`erpc.erl::execute_call/4` lines 1260-1277).
//!
//! Inbound `erpc:cast` requests (`erpc:execute_cast/3`) are dispatched
//! fire-and-forget: the handler runs but no `SPAWN_REPLY` is sent and no result
//! exit signal is delivered (`erpc.erl::cast/4` lines 1243-1251).
//!
//! Requires OTP 23+ on the peer (`erpc` and the `DFLAG_SPAWN` capability).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use erly_erpc_host_core::{ErpcCall, ErpcOutcome};
pub use error::ErpcHostError;
pub use host::{ErpcEvent, ErpcHost};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse`, `TimerError`, `Term`, `Atom`,
// `MonitorTarget`, `Pid` and `Ref`.
pub use erly_etf::Term;
pub use erly_node_blocking::{Node, NodeError, NodeEvent};
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
