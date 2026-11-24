//! Run an OTP supervisor tree on a Rust-side BEAM node.
//!
//! [`SupervisorHost`] tracks child processes over any
//! [`NodeSubstrate`] and reacts to their
//! failures with OTP's restart strategies (`OneForOne`, `OneForAll`,
//! `RestForOne`, `SimpleOneForOne`), restart types (`Permanent`, `Transient`,
//! `Temporary`), shutdown semantics (`BrutalKill`, `Timeout`, `Infinity`),
//! the `auto_shutdown` significant-children policy, restart-intensity
//! limiting, deferred retry on start failure, and an observability event
//! stream.
//!
//! ## Quick start
//!
//! The host is generic over [`NodeSubstrate`]:
//! construct it with your concrete substrate (blocking or tokio) and drive it
//! from your event loop.
//!
//! ```ignore
//! use dreamvm_core_actor::supervisor::{
//!     ChildSpec, RestartStrategy, SupervisorHost,
//! };
//!
//! // `substrate` is any value implementing NodeSubstrate.
//! let mut host = SupervisorHost::with_substrate(
//!     &mut substrate,
//!     RestartStrategy::OneForOne,
//!     3,   // max_restarts
//!     60,  // max_seconds
//! )?;
//!
//! // Validate a spec, start the child, register the resulting pid.
//! host.validate_for_start(&spec)?;
//! let pid = /* start the child via your substrate */;
//! host.register_started_child(&mut substrate, spec, pid)?;
//!
//! // In the drive loop, feed mailbox events back in:
//! while let Some(event) = next_event(&mut substrate) {
//!     host.handle_event(&mut substrate, event)?;
//! }
//! ```
//!
//! `dreamvm-host-runtime` (exposed via `dreamvm::process`) provides ready-made
//! supervisor bridges that own the user `start_fn` closures across DREAM's
//! process homes. Use [`SupervisorHost`] directly when driving a custom
//! [`NodeSubstrate`].
//!
//! ## Background
//!
//! An OTP supervisor is a process that starts, monitors, and restarts child
//! processes according to a restart strategy. When a child exits, the
//! supervisor decides whether to restart it (from its restart type and exit
//! reason) and whether to restart siblings (from the strategy). Restart
//! frequency is bounded by an intensity window: more than `max_restarts`
//! within `max_seconds` tears the supervisor down.
//!
//! If you are coming from Rust and have not worked with BEAM: in Erlang, a
//! supervisor is a regular process (a `gen_server`) that links to its
//! children and receives their exit signals as messages. It does not call
//! `wait` on a thread; it reacts to mailbox messages. This crate implements
//! the reaction logic, with the mailbox driven by the substrate.
//!
//! **Substrate-generic** means the supervisor logic does not depend on a
//! runtime. The [`NodeSubstrate`] trait
//! supplies the primitives the host needs (spawn, monitor, deliver exit
//! signals). The blocking and tokio crates provide concrete substrates; a
//! bring-your-own-runtime caller implements the trait once and reuses the
//! host with no porting effort.
//!
//! The user-facing `start_fn` closure that starts each child lives in the
//! runtime bridges, not in this crate: the closure shape differs between
//! blocking (synchronous) and tokio (asynchronous), so the core stores only
//! [`ChildSpec`] metadata and asks the driver to start children via the
//! [`SupervisorHost::next_pending_start`] /
//! [`SupervisorHost::apply_start_result`] protocol.
//!
//! ## Main types
//!
//! - [`SupervisorHost`] - the host handle. Construct via
//!   [`SupervisorHost::with_substrate`] (substrate spawns the supervisor pid)
//!   or [`SupervisorHost::with_pid`] (wrap a pre-minted pid). Drive via
//!   [`SupervisorHost::handle_event`] in your event loop.
//! - [`ChildSpec`] - child specification metadata (id, restart type,
//!   shutdown, modules, significant flag).
//! - [`RestartStrategy`] / [`RestartType`] / [`Shutdown`] /
//!   [`AutoShutdown`] - the policy enums mirroring OTP's `supervisor` flags.
//! - [`SupervisorEvent`] - the observability stream, drained via
//!   [`SupervisorHost::take_events`].
//! - [`SupervisorHostError`] - typed errors from host operations.
//! - [`WhichChild`] / [`ChildStatus`] / [`ChildCounts`] - snapshot types
//!   matching OTP's `which_children/1` and `count_children/1`.
//!
//! ## Related modules and crates
//!
//! - [`crate::substrate`] - the [`NodeSubstrate`] runtime abstraction this
//!   host is generic over.
//! - `dreamvm-host-runtime` (`dreamvm::process`) - blocking, async, and
//!   scheduler-fiber supervisor bridges over DREAM's process homes.
//! - `erly-inspect` - client-side OTP `supervisor` query codecs for
//!   inspecting a remote BEAM node's supervisor.
//!
//! ## Runtime stance
//!
//! Substrate-generic. No direct runtime dependency; all substrate operations
//! (spawn, monitor, exit, demonitor, register) go through the
//! [`NodeSubstrate`] trait. The crate is
//! `forbid(unsafe_code)`.

mod error;
mod event;
mod host;
mod restart;
mod spec;

pub use error::{StartError, SupervisorHostError};
pub use event::SupervisorEvent;
pub use host::{
    ChildCounts, ChildStatus, PendingAwait, StartOutcome, SupervisorHost, WhichChild, killed_term,
};
pub use restart::{AutoShutdown, RestartStrategy};
pub use spec::{ChildSpec, ChildType, Modules, RestartType, Shutdown};

// Types this crate's public surface hands back or demands, re-exported so a
// consumer needs no direct dependency on the crate that defines them.
// `NodeSubstrate` and `SubstrateEvent` are the substrate contract every
// generic method is bounded on; the rest are the payloads carried by
// `SupervisorEvent`, `PendingAwait` and `killed_term`.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse`, `TimerError` and `MonitorTarget`.
pub use crate::substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
