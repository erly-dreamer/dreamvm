//! Implement OTP's `gen_server` behaviour on the Rust side, over any
//! [`NodeSubstrate`].
//!
//! Implement the [`GenServer`] callback trait, then drive it over a
//! substrate with [`spawn_genserver`], [`dispatch_event`], and
//! [`apply_outcome`]. The crate is substrate-generic: it owns the callback
//! shapes, the event routing, and the reply application, with no runtime
//! dependency. The `erly-genserver-blocking` and `erly-genserver-tokio`
//! sibling crates supply ready-made drive loops over the shipped node
//! runtimes; a bring-your-own-runtime caller links here directly.
//!
//! ## Quick start
//!
//! The model is generic over [`erly_node_substrate::NodeSubstrate`]. You
//! construct the process against your concrete substrate and drive it from
//! your event loop.
//!
//! ```ignore
//! use erly_etf::Term;
//! use erly_genserver_core::{
//!     dispatch_event, apply_outcome, spawn_genserver, GenServer, CallReply,
//!     CastReply, InfoReply, TimeoutTimer,
//! };
//! use erly_symbols::Atom;
//!
//! // 1. Implement the callback trait.
//! struct Counter { count: u64 }
//! impl GenServer for Counter {
//!     type State = u64;
//!     fn init(_args: Term) -> Result<u64, Term> { Ok(0) }
//!     fn handle_call(state: u64, env: erly_node_substrate::GenCallEnvelope)
//!         -> CallReply<u64> {
//!         CallReply::Reply { reply_term: Term::Integer(state as i32), state }
//!     }
//!     fn handle_cast(state: u64, msg: Term) -> CastReply<u64> {
//!         CastReply::Continue { state: state + 1 }
//!     }
//!     fn handle_info(state: u64, msg: Term) -> InfoReply<u64> {
//!         InfoReply::Continue { state }
//!     }
//! }
//!
//! // 2. Spawn it under a name, then drive the loop yourself.
//! let mut timer = TimeoutTimer::new();
//! spawn_genserver::<Counter, _>(
//!     &mut substrate, Atom::known("counter"), Term::Nil,
//!     |mailbox, state, pid, init_timeout| {
//!         // your drive loop: recv event, dispatch_event, apply_outcome
//!     },
//! )?;
//! ```
//!
//! Use this core crate directly only with a custom substrate. For the
//! shipped runtimes, prefer `erly-genserver-blocking` or
//! `erly-genserver-tokio`, which own the wait loop for you.
//!
//! ## Background
//!
//! OTP's `gen_server` is the canonical server behaviour: a process that
//! holds state, answers synchronous `call` requests, accepts asynchronous
//! `cast` messages, and reacts to arbitrary `info` messages. The behaviour
//! is defined by a set of callbacks (`init`, `handle_call`, `handle_cast`,
//! `handle_info`, `handle_continue`, `terminate`) whose return shapes tell
//! the drive loop whether to reply, continue, arm a timeout, hibernate, or
//! stop.
//!
//! If you are coming from Rust and have not worked with the BEAM: a
//! `gen_server` is roughly an actor with a typed message protocol. The
//! `call`/`cast` distinction maps to request/response versus fire-and-forget.
//! The state lives in the process, not shared; each event is handled in turn
//! against the current state. This crate gives you that model in Rust,
//! driven over a substrate that supplies the mailbox, pid allocation, and
//! timer ops.
//!
//! **Substrate-generic** means the callback shapes, event routing, and
//! reply application depend on no specific runtime. The
//! [`NodeSubstrate`] trait supplies the
//! primitives the model needs (spawn a named pid, deliver to a mailbox,
//! reply to a `gen_call`, arm and cancel timers). The blocking and tokio
//! crates provide concrete substrates; a bring-your-own-runtime caller
//! implements the trait and gets the full model with no porting of the
//! dispatch logic.
//!
//! ## Main entry points
//!
//! - [`GenServer`] - the callback trait. Implement `init`, `handle_call`,
//!   `handle_cast`, `handle_info`; override `handle_sys`, `handle_continue`,
//!   `trap_exit`, and `terminate` as needed.
//! - [`CallReply`] / [`CastReply`] / [`InfoReply`] / [`SysReply`] /
//!   [`ContinueReply`] - the reply enums each callback returns, mirroring
//!   OTP's `{reply, ...}` / `{noreply, ...}` / `{stop, ...}` shapes.
//! - [`spawn_genserver`] - allocate a named pid, run `init`, and hand the
//!   initialised state to a drive loop.
//! - [`classify`] - route one substrate event to the callback it drives.
//!   Pure; no I/O, no callback invocation.
//! - [`dispatch_event`] - classify plus invoke the matching callback and map
//!   its reply into an [`Outcome`].
//! - [`apply_outcome`] - perform the reply I/O an [`Outcome`] carries and
//!   report whether the loop continues.
//! - [`Outcome`] / [`ApplyResult`] - the dispatch product and apply result.
//! - [`dispatch_continue`] - the `handle_continue` step (runs before the
//!   next mailbox message when a callback returned `{continue, ...}`).
//! - [`Timeout`] / [`TimeoutTimer`] - the receive-timeout leg, threaded
//!   through the substrate timer ops.
//! - [`GenServerError`] - typed errors from [`spawn_genserver`], generic
//!   over the substrate's error type.
//!
//! ## Related crates
//!
//! - `erly-genserver-blocking` - blocking drive loop over
//!   `erly-node-blocking`.
//! - `erly-genserver-tokio` - async drive loop over `erly-node-tokio`.
//! - `erly-node-substrate` - the runtime abstraction this model is generic
//!   over.
//!
//! ## Runtime stance and limitations
//!
//! Substrate-generic and sans-io. No direct runtime dependency, no socket,
//! no threads: the crate holds the callback shapes, the event routing, and
//! the reply application, and your drive loop owns the wait.
//!
//! The receive-timeout surface ([`Timeout`] / [`TimeoutTimer`]) requires a
//! substrate that honours
//! [`NodeSubstrate::start_timer`];
//! the shipped erly node runtimes report timers as unsupported, so a
//! callback that returns a timeout on them fails loud rather than silently
//! dropping it.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod callback;
mod dispatch;
mod error;
mod timeout;

pub use callback::{CallReply, CastReply, ContinueReply, GenServer, InfoReply, SysReply};
pub use dispatch::{
    ApplyResult, ContinueApply, Dispatch, Outcome, apply_outcome, classify,
    continue_apply_from_reply, dispatch_continue, dispatch_event, outcome_from_call_reply,
    outcome_from_cast_reply, outcome_from_info_reply, outcome_from_sys_reply, spawn_genserver,
};
pub use error::GenServerError;
pub use timeout::{Timeout, TimeoutTimer, TimerVerdict};

// The vocabulary the `GenServer` callbacks and the dispatch surface take
// and hand back: `init` / `handle_cast` / `handle_info` take `Term`s,
// `handle_call` a `GenCallEnvelope` (whose reply is keyed by
// `GenCallTag`), `handle_sys` a `SystemMessage`, `dispatch_event` a
// `SubstrateEvent` over a `NodeSubstrate`, and the server is named by
// `Pid` / `Atom`.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `LinkTarget`, `SendTarget`, `SpawnOptions`,
// `SpawnResponse`, `TimerError`, `MonitorTarget` and `Ref`.
pub use erly_etf::Term;
pub use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions,
    SpawnResponse, SubstrateEvent, SystemMessage, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
