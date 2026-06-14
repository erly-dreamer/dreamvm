//! Substrate-generic local supervisor tree.
//!
//! `erly-supervisor-host-core` is the runtime-neutral, sans-io core of the
//! `erly-supervisor-host` family. It provides [`SupervisorHost<M>`] -- a local
//! OTP-supervisor over any
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) -- the OTP-faithful
//! restart strategies (`OneForOne`, `OneForAll`, `RestForOne`,
//! `SimpleOneForOne`), restart types (`Permanent`, `Transient`, `Temporary`),
//! shutdown semantics (`BrutalKill`, `Timeout`, `Infinity` with `kill`
//! escalation), `auto_shutdown` (OTP 24+ significant children), restart
//! intensity, deferred retry on start failure, and observability events.
//!
//! BYO-substrate consumers (DREAM) link here directly. The thin runtime
//! bridges (`erly-supervisor-host-blocking`, `erly-supervisor-host-tokio`)
//! wrap this crate, adding the user-facing `start_fn` closure storage (the
//! sync/async shapes differ across runtimes, so the closure lives in the
//! bridge, not in the core).
//!
//! ## Closure call-points
//!
//! The supervisor needs to start children on (re-)start. The core does not
//! invoke user closures; it instead emits **pending starts** that the bridge
//! drains:
//!
//! 1. The bridge calls [`SupervisorHost::handle_event`] /
//!    [`SupervisorHost::request_terminate_child`] /
//!    [`SupervisorHost::drive_retries`].
//! 2. The bridge then drains pending starts in a loop:
//!    ```ignore
//!    while let Some(idx) = host.next_pending_start() {
//!        let spec = host.spec_at(idx).clone();
//!        let pid_result = bridge_invoke_closure(&spec);
//!        host.apply_start_result(sub, idx, pid_result)?;
//!    }
//!    ```
//!
//! Initial named starts go through
//! [`validate_for_start`](SupervisorHost::validate_for_start) (bridge calls
//! closure first, gets the pid) +
//! [`register_started_child`](SupervisorHost::register_started_child) (core
//! installs the monitor + emits `ChildStarted`). The same pair for dynamic
//! children under `SimpleOneForOne` is
//! [`validate_for_dynamic_start`](SupervisorHost::validate_for_dynamic_start)
//! +
//! [`register_dynamic_started_child`](SupervisorHost::register_dynamic_started_child).
//!
//! ## Synchronous shutdown is a resumable state machine
//!
//! OTP's `supervisor` blocks in a selective receive inside its `gen_server`
//! callback while a child is shutting down. `NodeSubstrate` has no `recv` by
//! design, so the host cannot block inside its generic logic. Instead, a
//! termination is modelled as a `PendingTermination`: the generic logic sends
//! the exit signal and records the awaited child, then returns. When the
//! awaited `MonitorDown` is fed back in via [`SupervisorHost::handle_event`]
//! the state machine advances. The bridge owns the `Mailbox::recv` wait + the
//! shutdown deadline clock; the core ships
//! [`escalate_in_flight`](SupervisorHost::escalate_in_flight) and
//! [`pending_await`](SupervisorHost::pending_await) so the bridge can drive
//! the `Timeout -> kill` escalation.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); **never bound to a concrete Node**. See
//! `docs/crates/erly-supervisor-host-core.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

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
