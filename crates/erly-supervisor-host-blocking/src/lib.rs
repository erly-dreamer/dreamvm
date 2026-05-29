//! Local supervisor tree hosted by `erly-node-blocking`.
//!
//! A [`SupervisorHost`] manages a set of child processes living under a
//! [`Node`](erly_node_blocking::Node). It monitors each child via `Node::monitor` and reacts to
//! `MonitorDown` events by restarting children according to the configured
//! [`RestartStrategy`]. Restart intensity (max restarts in a sliding window)
//! is enforced per OTP `supervisor.erl` semantics.
//!
//! # Child lifecycle
//!
//! A child is described by a [`ChildSpec`]. The `start_fn` field is a boxed
//! closure `Box<dyn Fn(&mut Node) -> Result<Pid, SupervisorHostError> + Send>`
//! that allocates a local pid (typically via `Node::spawn_local_named`) and
//! returns it. The supervisor calls `start_fn` on every (re-)start.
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
//! let mut sup = SupervisorHost::with_node(
//!     &mut node,
//!     RestartStrategy::OneForOne,
//!     5,   // max_restarts
//!     5,   // max_seconds
//! );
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
//! // Drive loop: react to monitor-down events.
//! loop {
//!     let events = node.poll(Duration::from_millis(10));
//!     sup.handle_node_events(&events, &mut node)?;
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-blocking` (layer 7). See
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
pub use host::{ChildCounts, ChildStatus, SupervisorHost, WhichChild};
pub use restart::{AutoShutdown, RestartStrategy};
pub use spec::{ChildSpec, ChildType, Modules, RestartType, Shutdown, StartFn};
