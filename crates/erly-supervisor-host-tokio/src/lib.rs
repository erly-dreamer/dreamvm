//! Local supervisor tree hosted by `erly-node-tokio`.
//!
//! A [`SupervisorHost`] manages a set of child processes living under a
//! tokio [`Node`](erly_node_tokio::Node). It monitors each child via `Node::monitor` and reacts to
//! `MonitorDown` events by restarting children according to the configured
//! [`RestartStrategy`]. Restart intensity (max restarts in a sliding window)
//! is enforced per OTP `supervisor.erl` semantics.
//!
//! # Child lifecycle
//!
//! A child is described by a [`ChildSpec`]. The `start_fn` field is an
//! `Arc`-wrapped async closure `Arc<dyn Fn(&Node) -> BoxFuture<Result<Pid,
//! SupervisorHostError>> + Send + Sync>` that allocates a local pid and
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
//! # Drive loop
//!
//! The supervisor does not own a task. The consumer drives it by calling
//! [`SupervisorHost::handle_mailbox_event`] from within their async event loop:
//!
//! ```ignore
//! loop {
//!     let event = sup.mailbox().recv().await?;
//!     sup.handle_mailbox_event(event, &node).await?;
//! }
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-tokio` (layer 7). See
//! `docs/crates/erly-supervisor-host-tokio.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod restart;
mod spec;

pub use error::SupervisorHostError;
pub use host::{ChildCounts, SupervisorHost, WhichChild};
pub use restart::RestartStrategy;
pub use spec::{ChildSpec, ChildType, RestartType, StartFn};
