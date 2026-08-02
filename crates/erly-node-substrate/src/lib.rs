//! Drive OTP-service host logic (a supervisor, gen_server, pg, global,
//! code, io, net_kernel, or erpc host) against any erly Node
//! implementation through a single sans-io trait.
//!
//! Implement [`NodeSubstrate`] once on your runtime's node handle and a
//! host crate runs against it unchanged, whether the runtime blocks on
//! `poll`, awaits an async mailbox, or yields at reduction boundaries
//! inside a cooperative scheduler. The trait carries no `recv`, no
//! `poll(timeout)`, no `await`: every operation is a non-blocking state
//! mutation, and the caller's drive loop produces the
//! [`SubstrateEvent`]s the host handles.
//!
//! ## Quick start
//!
//! A host is generic over the substrate and calls only synchronous,
//! non-blocking ops. Waiting lives in the caller's drive loop, never
//! behind a trait method.
//!
//! ```
//! use erly_node_substrate::{NodeSubstrate, SpawnOptions};
//!
//! fn host_drives<S: NodeSubstrate>(substrate: &mut S) {
//!     let _pid = substrate.local_pid();
//!     let _ref = substrate.local_ref();
//!     let _ = substrate.spawn_local(SpawnOptions::default());
//! }
//! ```
//!
//! Real substrates are provided by the Node crates; see *Related crates*
//! below.
//!
//! ## Background
//!
//! OTP service behaviours (supervisor, gen_server, pg, ...) need a
//! small set of process operations: spawn a child, send a message,
//! monitor, link, register a name, reply to a caller. erly's blocking
//! and tokio Node crates expose those as concrete methods on `Node`.
//! This crate lifts the operation set into a single trait so a host
//! crate is generic over the runtime. The blocking Node calls the trait
//! ops as direct state mutations; the tokio Node calls them on a guard
//! obtained by awaiting a mutex; a bring-your-own cooperative scheduler
//! maps them onto the VM's process table. One synchronous trait serves
//! all three runtimes because no operation waits: the wait is the
//! driver's job, not the trait's.
//!
//! ## Main entry points
//!
//! - [`NodeSubstrate`] - the trait. Implement once per runtime.
//! - [`SubstrateEvent`] - the inbound event the caller's drive loop
//!   produces and feeds into a host.
//! - [`SpawnOptions`] - options carried into `spawn_local`.
//! - [`SendTarget`] / [`LinkTarget`] - target enums for `send` and
//!   `link`.
//! - [`GenCallEnvelope`] / [`GenCallTag`] - decoded `'$gen_call'`
//!   envelope and its reply-tag shape.
//! - [`SystemMessage`] / [`DebugCmd`] - decoded `sys`-protocol message
//!   and its debug-command family.
//! - [`SpawnRequest`] / [`SpawnResponse`] - inbound spawn-request
//!   protocol value types.
//! - [`TimerError`] - the error returned by the default-implemented
//!   timer ops.
//! - [`NodeDownCause`] / [`node_down_reason_term`] - peer-disconnect
//!   vocabulary shared by every implementor.
//!
//! ## Related crates
//!
//! - `erly-node-blocking` - the blocking Node impl. Trait ops are
//!   direct `NodeCore` (`Rc<RefCell<...>>`) mutations.
//! - `erly-node-tokio` - the tokio Node impl. Trait ops run on a
//!   `NodeSubstrateGuard<'a>` obtained by awaiting the node mutex.
//! - `erly-file-host-core`, `erly-genserver-core`,
//!   `erly-supervisor-host-core`, `erly-pg-host-core`,
//!   `erly-global-host-core`, `erly-erpc-host-core` - host crates
//!   generic over this trait.
//! - `erly-symbols` - identity types (`Pid`, `Ref`, `Atom`,
//!   `NodeName`).
//! - `erly-etf` - the `Term` type carried in messages and reasons.
//! - `erly-erldist` - the wire-level `NodeDownReason` that lowers to
//!   [`NodeDownCause`] at the node boundary.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io. No socket, no runtime, no threads, no async executor. Every
//! op is non-blocking; all waiting is the driver's job. The trait is
//! synchronous by design: an `async` variant would force a
//! function-colour split and defeat the cooperative-scheduler caller.
//!
//! Two deliberate gaps:
//!
//! - **Timers default to unsupported.** [`NodeSubstrate::start_timer`]
//!   and [`NodeSubstrate::cancel_timer`] return
//!   [`TimerError::Unsupported`] unless a substrate overrides them. A
//!   substrate that hosts a timer engine overrides the two ops; one
//!   that does not inherits the default unchanged.
//! - **No waiting primitive on the trait.** Host logic that needs to
//!   wait does so by recording the awaited state in its own state
//!   machine and completing it when the matching [`SubstrateEvent`]
//!   arrives.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod event;
mod events;
mod options;
mod spawn;
mod substrate;
mod system;
mod timer;
mod value_types;

// The protocol, term and identity vocabulary the substrate trait and its
// event / spawn types hand back: `SpawnOpts::from_erldist_options` takes
// a `SpawnOptList` of `SpawnOption`s, `SubstrateEvent::to_term` a `Term`,
// `monitor` a `MonitorTarget`, `reply_spawn_request` a `Ref`, and the
// events name peers and processes by `NodeName` / `Pid` / `Atom`.
pub use erly_erldist::{SpawnOptList, SpawnOption};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};

pub use event::{MonitorDownTarget, SubstrateEvent, try_from_down_object};
pub use events::{NodeDownCause, PeerDirection, node_down_reason_term};
pub use options::SpawnOptions;
pub use spawn::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};
pub use substrate::NodeSubstrate;
pub use system::{
    DebugCmd, LogCmd, LogToFileCmd, StatsCmd, SystemMessage, SystemMessageEnvelope,
    classify_system_message, try_decode_system_message,
};
pub use timer::TimerError;
pub use value_types::{
    GenCallEnvelope, GenCallTag, LinkTarget, SendTarget, monitor_target_to_down_target,
    monitor_target_to_term, try_strip_gen_cast,
};
