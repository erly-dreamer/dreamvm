//! Host a Rust-side `gen_server` on `erly-node-tokio`'s async runtime.
//!
//! This crate is the async sibling in the gen_server family. It adds an
//! async callback trait ([`AsyncGenServer`]) and a ready-made drive loop
//! ([`spawn_genserver`]) on top of the substrate-generic
//! `erly-genserver-core` model, and re-exports that crate's full public
//! surface so callers of `erly-genserver-tokio` do not need a second
//! dependency to name the callback and dispatch types.
//!
//! ## Quick start
//!
//! Implement the [`AsyncGenServer`] callback trait, then call
//! [`spawn_genserver`] to allocate a pid, run `init`, and drive the mailbox
//! loop as a tokio task:
//!
//! ```ignore
//! use erly_etf::Term;
//! use erly_genserver_tokio::{
//!     AsyncGenServer, CallReply, CastReply, InfoReply, spawn_genserver,
//! };
//! use erly_node_tokio::{GenCallEnvelope, Node};
//! use erly_symbols::Atom;
//!
//! // 1. Implement the async callbacks (see `erly-genserver-core` for the
//! //    reply enums).
//! struct EchoServer;
//! impl AsyncGenServer for EchoServer {
//!     type State = u64;
//!     async fn init(_args: Term) -> Result<u64, Term> { Ok(0) }
//!     async fn handle_call(state: u64, _env: GenCallEnvelope)
//!         -> CallReply<u64> { /* ... */ }
//!     async fn handle_cast(state: u64, _msg: Term)
//!         -> CastReply<u64> { /* ... */ }
//!     async fn handle_info(state: u64, _msg: Term)
//!         -> InfoReply<u64> { /* ... */ }
//! }
//!
//! // 2. Spawn the named process. `spawn_genserver` allocates the pid, runs
//! //    `init`, and spawns the drive loop as a tokio task.
//! # async fn run(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
//! let pid = spawn_genserver::<EchoServer>(
//!     node, Atom::known("echo"), Term::Nil,
//! ).await?;
//! # Ok(())
//! # }
//! ```
//!
//! The example uses `ignore` because it needs a concrete [`AsyncGenServer`]
//! implementation and a populated `Node` that the caller supplies.
//!
//! ## Background
//!
//! OTP's `gen_server` is the canonical server behaviour: a process that
//! holds state, answers synchronous `call` requests, accepts asynchronous
//! `cast` messages, and reacts to arbitrary `info` messages. The callback
//! return shapes tell the drive loop whether to reply, continue, arm a
//! timeout, hibernate, or stop.
//!
//! The callback shapes, event routing, and reply application live in
//! `erly-genserver-core`, which is substrate-generic: it depends on no
//! specific runtime. The `NodeSubstrate` trait (in `erly-node-substrate`)
//! supplies the primitives the model needs: spawn a named pid, deliver to a
//! mailbox, reply to a `gen_call`, arm and cancel timers. This crate wires
//! that model to `erly-node-tokio`'s async `Node`; the
//! `erly-genserver-blocking` sibling wires it to the blocking node.
//!
//! If you are coming from Rust and have not worked with the BEAM: a
//! `gen_server` is roughly an actor with a typed message protocol. The
//! `call` / `cast` distinction maps to request/response versus
//! fire-and-forget. State lives in the process, not shared; each event is
//! handled in turn against the current state.
//!
//! ## Main entry points
//!
//! - [`spawn_genserver`] - the async entry point. Allocates a pid via the
//!   substrate seam, calls `G::init`, and spawns the drive loop as a tokio
//!   task. Returns the allocated `Pid` on success.
//! - [`AsyncGenServer`] - the async callback trait (`init`, `handle_call`,
//!   `handle_cast`, `handle_info`, `handle_sys`, `terminate`), each
//!   returning `impl Future + Send`.
//! - [`handle_node_event`] - feed one `NodeEvent` (peer connect or
//!   disconnect) through the gen_server callbacks. Use it from a custom
//!   drive loop.
//! - [`CallReply`], [`CastReply`], [`InfoReply`], [`SysReply`],
//!   [`Outcome`], [`ApplyResult`], [`classify`], [`apply_outcome`], and
//!   [`GenServerError`] are re-exported from `erly-genserver-core` so
//!   callers name them without a second dependency.
//!
//! ## Related crates
//!
//! - `erly-genserver-core` - the substrate-generic callback model and
//!   dispatch primitives this crate drives.
//! - `erly-genserver-blocking` - blocking sibling over `erly-node-blocking`.
//! - `erly-node-tokio` - the async `Node` runtime this crate drives over.
//!
//! ## Runtime stance and limitations
//!
//! Tokio. [`spawn_genserver`] must be called from within a tokio runtime
//! context; the drive loop is spawned on the current runtime as a tokio
//! task. The built-in drive loop pumps node events (peer connect and
//! disconnect) on every iteration: `SubstrateEvent::NodeUp` and `NodeDown`
//! are delivered to `handle_info` as `{nodeup, NodeName}` and
//! `{nodedown, NodeName}` terms.
//!
//! The receive-timeout leg (a callback returning `{noreply, State,
//! Timeout}`) requires a substrate that hosts a timer engine.
//! `erly-node-tokio`'s `Node` does not, so arming a timeout panics rather
//! than silently dropping it. The timeout surface is usable on a
//! timer-hosting substrate, which drives its own loop over the same core
//! primitives. No feature flags.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod drive;

// The node vocabulary the drive loop takes and hands back, plus the
// callback vocabulary of the `AsyncGenServer` trait: `init` and friends
// take `Term`s and `handle_call` a `GenCallEnvelope`, and the spawned
// server is named by `Pid` / `Atom`.
pub use erly_etf::Term;
pub use erly_node_substrate::GenCallEnvelope;
pub use erly_node_tokio::{Node, NodeError, NodeEvent};
pub use erly_symbols::{Atom, Pid};

pub use drive::{AsyncGenServer, handle_node_event, spawn_genserver};
pub use erly_genserver_core::{
    ApplyResult, CallReply, CastReply, ContinueApply, ContinueReply, Dispatch, GenServerError,
    InfoReply, Outcome, SysReply, SystemMessage, Timeout, TimeoutTimer, TimerVerdict,
    apply_outcome, classify, continue_apply_from_reply, outcome_from_call_reply,
    outcome_from_cast_reply, outcome_from_info_reply, outcome_from_sys_reply,
};
