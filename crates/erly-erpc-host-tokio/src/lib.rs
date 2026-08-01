//! Answer inbound `erpc:call` requests from a tokio-driven Rust node.
//!
//! [`ErpcHost`] reacts to inbound spawn-request events whose MFA is
//! `erpc:execute_call/4`, runs the caller's async future on the tokio
//! runtime, and replies over the OTP erpc wire protocol: a local pid is
//! allocated and reported as `Accepted`, then the call result is delivered as
//! `exit(pid, {Ref, return, ReturnValue})` for the caller's `erpc:call` to
//! unwrap.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_erpc_host_tokio::ErpcHost;
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let mut config = erly_node_tokio::NodeConfig::default();
//! config.cookie = "secret".into();
//! let node = erly_node_tokio::Node::new(config)?;
//!
//! // Each inbound erpc:call runs this closure; its `Term` return value
//! // becomes the caller's erpc:call result.
//! let mut host = ErpcHost::build(|call| async move {
//!     let _ = (&call.module, &call.function, call.args.as_ref());
//!     Term::Atom(Atom::known("ok"))
//! });
//!
//! loop {
//!     // Arm before drain so an event arriving between arm and drain
//!     // wakes the next iteration.
//!     let notified = node.pending_events_notified();
//!     let events = node.take_pending_events().await;
//!     {
//!         let mut sub = node.substrate().await;
//!         host.handle_node_events(events, &mut sub)?;
//!         host.drain_results(&mut sub)?;
//!     }
//!     notified.await;
//! }
//! # }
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
//! Substrate-driven means the host owns no socket and no worker pool of its
//! own. It reacts to events fed in by your drive loop; the tokio runtime
//! supplies the task scheduling via `tokio::spawn`.
//!
//! ## Main entry points
//!
//! - [`ErpcHost`] - the host handle. Construct via [`ErpcHost::build`], or
//!   [`ErpcHost::build_with_reply_channel_capacity`] to tune back-pressure.
//! - [`ErpcHost::handle_node_events`] - feed drained `NodeEvent`s from the
//!   tokio [`Node`](erly_node_tokio::Node) into the host.
//! - [`ErpcHost::drain_results`] - deliver completed call results as exit
//!   signals via the substrate.
//! - [`ErpcCall`] - the decoded inbound request handed to your handler.
//! - [`ErpcHostError`] - typed errors from substrate operations.
//!
//! ## Related crates
//!
//! - `erly-erpc-host-blocking` - the blocking sibling, which dispatches
//!   handlers on a crossbeam thread pool instead of tokio.
//! - `erly-node-tokio` - the tokio node whose substrate and event stream
//!   this host binds to.
//! - `erly-node-substrate` - the runtime abstraction the host logic is
//!   generic over.
//!
//! ## Runtime stance
//!
//! Tokio. The host runs inside your tokio task; handler futures are dispatched
//! with `tokio::spawn` and polled by the runtime alongside your drive loop.
//! The host-facing methods (`handle_event`, `handle_node_events`,
//! `drain_results`) are synchronous because they execute inside the substrate
//! guard your drive loop already holds.
//!
//! A handler returns an [`ErpcOutcome`] (or a bare [`Term`], taken as
//! `ErpcOutcome::Return`) so it can select the exit-reason class the caller
//! observes: `return`, `throw`, `exit`, an erpc protocol error, or an
//! application error
//! (`erpc.erl::execute_call/4` lines 1260-1277). A panicking handler is
//! reported as `{Ref, error, erpc_panic, [...]}`.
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
pub use host::{DEFAULT_REPLY_CHANNEL_CAPACITY, ErpcHost};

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
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_node_tokio::NodeEvent;
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
