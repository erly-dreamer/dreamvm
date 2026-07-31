//! Drive a Rust-side `gen_server` over `erly-node-blocking`'s blocking
//! `Node`, using a ready-made drive loop that owns the wait.
//!
//! This crate is the blocking sibling in the gen_server family. It adds two
//! concrete helpers on top of the substrate-generic `erly-genserver-core`
//! model and re-exports that crate's full public surface, so callers of
//! `erly-genserver-blocking` do not need a second dependency to name the
//! callback and dispatch types.
//!
//! ## Quick start
//!
//! Implement the [`GenServer`] callback trait, spawn the process on a
//! blocking `Node`, run `init`, and hand the initialised state to
//! [`run_drive_loop`]:
//!
//! ```ignore
//! use erly_etf::Term;
//! use erly_genserver_blocking::{GenServer, Timeout, run_drive_loop};
//! use erly_node_blocking::{
//!     MailboxOptions, MailboxOverflowPolicy, Node,
//! };
//! use erly_symbols::Atom;
//!
//! // 1. Implement the callbacks (see `erly-genserver-core` for the trait).
//! struct MyServer;
//! impl GenServer for MyServer {
//!     type State = u64;
//!     fn init(_args: Term) -> Result<u64, Term> { Ok(0) }
//!     // handle_call / handle_cast / handle_info ...
//! }
//!
//! // 2. Spawn the named process, run init, then drive.
//! let mut node = Node::start_no_epmd(config)?;
//! let (pid, mut mailbox) = node.spawn_local_named(
//!     Atom::known("my_server"),
//!     MailboxOptions {
//!         policy: MailboxOverflowPolicy::Unbounded,
//!         trap_exit: false,
//!     },
//! )?;
//! let state = MyServer::init(Term::Nil)?;
//!
//! // `run_drive_loop` owns the wait: each iteration pumps `Node::poll`
//! // (I/O and peer lifecycle) and then `Mailbox::recv` for the next
//! // message, until a `Stop` callback fires or the mailbox is killed.
//! run_drive_loop::<MyServer>(
//!     &mut node, pid, &mut mailbox, state, Timeout::Infinity,
//! );
//! ```
//!
//! The example uses `ignore` because it needs a concrete [`GenServer`]
//! implementation and a populated node config that the caller supplies.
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
//! `erly-genserver-core`, which is *substrate-generic*: it depends on no
//! specific runtime. The `NodeSubstrate` trait (in `erly-node-substrate`)
//! supplies the primitives the model needs: spawn a named pid, deliver to a
//! mailbox, reply to a `gen_call`, arm and cancel timers. This crate wires
//! that model to `erly-node-blocking`'s concrete `Node`; the
//! `erly-genserver-tokio` sibling wires it to the async node.
//!
//! If you are coming from Rust and have not worked with the BEAM: a
//! `gen_server` is roughly an actor with a typed message protocol. The
//! `call` / `cast` distinction maps to request/response versus
//! fire-and-forget. State lives in the process, not shared; each event is
//! handled in turn against the current state.
//!
//! ## Main entry points
//!
//! - [`run_drive_loop`] - the blocking drive loop. Owns the wait via
//!   `Mailbox::recv`, drives `Node::poll` for I/O and peer lifecycle, and
//!   threads each event through the core dispatch.
//! - [`handle_node_event`] - feed one `Node::poll` event (peer connect or
//!   disconnect) through the gen_server callbacks. Use it from a custom
//!   drive loop.
//! - [`GenServer`], [`CallReply`], [`CastReply`], [`InfoReply`],
//!   [`SysReply`], [`dispatch_event`], [`apply_outcome`],
//!   [`spawn_genserver`], and [`GenServerError`] are re-exported from
//!   `erly-genserver-core` so callers name them without a second
//!   dependency.
//!
//! ## Related crates
//!
//! - `erly-genserver-core` - the substrate-generic callback model and
//!   dispatch primitives this crate drives.
//! - `erly-genserver-tokio` - async sibling over `erly-node-tokio`.
//! - `erly-node-blocking` - the blocking `Node` runtime this crate drives
//!   over.
//!
//! ## Runtime stance and limitations
//!
//! Blocking. [`run_drive_loop`] owns the wait: each iteration drives
//! `Node::poll` then `Mailbox::recv`, so peer traffic reaches the hosted
//! process before the mailbox slice begins.
//!
//! The receive-timeout leg (a callback returning `{noreply, State,
//! Timeout}`) requires a substrate that hosts a timer engine.
//! `erly-node-blocking`'s `Node` does not, so arming a timeout panics
//! rather than silently dropping it. The timeout surface is usable on a
//! timer-hosting substrate, which drives its own loop over the same core
//! primitives. No feature flags.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod drive;

// The node vocabulary the drive loop takes and hands back.
pub use erly_node_blocking::{Mailbox, Node, NodeEvent};
pub use erly_symbols::Pid;

pub use drive::{handle_node_event, run_drive_loop};
// `GenCallEnvelope` and `Term` come through the core crate's own root
// re-exports: they are the callback vocabulary of the `GenServer` trait
// re-exported here (`init` and friends take `Term`s, `handle_call` a
// `GenCallEnvelope`). The gate does not see that class -- it skips trait
// method signatures -- but an implementor reaching the trait through
// this crate still has to be able to name them.
pub use erly_genserver_core::{
    ApplyResult, CallReply, CastReply, ContinueApply, ContinueReply, Dispatch, GenCallEnvelope,
    GenServer, GenServerError, InfoReply, Outcome, SysReply, SystemMessage, Term, Timeout,
    TimeoutTimer, TimerVerdict, apply_outcome, classify, continue_apply_from_reply,
    dispatch_continue, dispatch_event, outcome_from_call_reply, outcome_from_cast_reply,
    outcome_from_info_reply, outcome_from_sys_reply, spawn_genserver,
};
