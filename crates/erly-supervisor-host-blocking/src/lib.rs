//! Local supervisor tree, generic over the [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (ADR 0034).
//!
//! A [`SupervisorHost`] manages a set of child processes living on a
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) -- the blocking [`Node`](erly_node_blocking::Node), the
//! tokio node, or a bring-your-own cooperative scheduler. It monitors each
//! child via the substrate's `monitor` op and reacts to `MonitorDown` events by
//! restarting children according to the configured [`RestartStrategy`]. Restart
//! intensity (max restarts in a sliding window) is enforced per OTP
//! `supervisor.erl` semantics.
//!
//! The generic surface ([`with_substrate`](SupervisorHost::with_substrate),
//! [`start_child`](SupervisorHost::start_child),
//! [`handle_event`](SupervisorHost::handle_event),
//! [`request_terminate_child`](SupervisorHost::request_terminate_child),
//! [`drive_retries`](SupervisorHost::drive_retries)) runs over any substrate. The
//! blocking convenience driver -- the synchronous
//! [`terminate_child`](SupervisorHost::terminate_child) /
//! [`handle_mailbox_event`](SupervisorHost::handle_mailbox_event) wrappers that
//! own the `Mailbox::recv` wait -- is provided for the concrete `Node` (the
//! `run_drive_loop` analogue). See `docs/decisions/0034-node-substrate-seam.md`.
//!
//! # Child lifecycle
//!
//! A child is described by a [`ChildSpec`]. The `start_fn` field is an arc'd
//! closure `Arc<dyn Fn(&mut S) -> Result<Pid, SupervisorHostError<S::Error>>>`
//! that spawns a local pid (typically via the substrate's `spawn_local_named`)
//! and returns it. The supervisor calls `start_fn` on every (re-)start.
//!
//! # Restart strategies
//!
//! - [`RestartStrategy::OneForOne`] -- restart only the failed child.
//! - [`RestartStrategy::OneForAll`] -- stop all children, restart all.
//! - [`RestartStrategy::RestForOne`] -- stop children defined after the failed
//!   one in insertion order, restart them in order.
//! - [`RestartStrategy::SimpleOneForOne`] -- all children share one spec;
//!   dynamically started, each restarted independently (like `one_for_one`).
//!
//! # Restart types
//!
//! - [`RestartType::Permanent`] -- always restarted.
//! - [`RestartType::Transient`] -- restarted only on abnormal exit
//!   (reason != `normal` and reason != `shutdown`).
//! - [`RestartType::Temporary`] -- never restarted; the spec is removed on exit.
//!
//! # Usage pattern
//!
//! ```ignore
//! use erly_supervisor_host_blocking::{
//!     SupervisorHost, RestartStrategy, ChildSpec, ChildType,
//! };
//!
//! let mut node = Node::start(config)?;
//! let mut sup = SupervisorHost::with_substrate(
//!     &mut node,
//!     RestartStrategy::OneForOne,
//!     5,   // max_restarts
//!     5,   // max_seconds
//! )?;
//!
//! sup.start_child(&mut node, ChildSpec {
//!     id: atom("my_worker"),
//!     start_fn: Arc::new(|node| {
//!         let (pid, _mb) = node.spawn_local_named(atom("my_worker"), opts)?;
//!         Ok(pid)
//!     }),
//!     restart_type: erly_supervisor_host_blocking::RestartType::Permanent,
//!     shutdown: erly_supervisor_host_blocking::Shutdown::Timeout(5_000),
//!     child_type: ChildType::Worker,
//!     modules: erly_supervisor_host_blocking::Modules::Dynamic,
//!     significant: false,
//! })?;
//!
//! // Drive loop: react to monitor-down events from the supervisor mailbox.
//! loop {
//!     let _events = node.poll(Duration::from_millis(10));
//!     while let Ok(Some(event)) = sup.mailbox().try_recv() {
//!         sup.handle_mailbox_event(event, &mut node)?;
//!     }
//!     if sup.has_pending_retries() {
//!         sup.drive_retries(&mut node)?;
//!     }
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); depends on `erly-node-blocking` (layer 7)
//! only for the concrete blocking driver. See
//! `docs/crates/erly-supervisor-host-blocking.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod event;
mod host;
mod restart;
mod spec;

pub use error::SupervisorHostError;
pub use event::SupervisorEvent;
pub use host::{ChildCounts, ChildStatus, PendingAwait, SupervisorHost, WhichChild};
pub use restart::{AutoShutdown, RestartStrategy};
pub use spec::{ChildSpec, ChildType, Modules, RestartType, Shutdown, StartFn};
