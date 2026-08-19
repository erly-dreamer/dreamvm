//! Process scheduling and runtime coordination for DREAM.
//!
//! Drive BEAM processes and native Rust processes on a shared scheduler that
//! budgets work in reductions, parks processes that are waiting, and folds
//! asynchronous effects (I/O, timers, distribution, host calls) back into the
//! owning process table. [`Scheduler`] is the unit a runtime owner drives on a
//! dedicated OS thread; [`SchedulerSet`] wires the siblings that make up one VM.
//!
//! Most application authors do not use this crate directly. The application API
//! called `Node` is provided by `dreamvm-native` and is obtained from
//! `Vm::node()`. This crate is for runtime integrations that own the scheduler
//! drive loop, the process table, and the distribution and host ingress. The
//! stock `dreamvm` executable is currently that integration.
//!
//! # Example
//!
//! A runtime owner constructs schedulers, moves each onto its own OS thread,
//! and repeatedly calls [`Scheduler::run_one`] (or [`Scheduler::run`] to drive
//! until the VM stops). One step runs at most one process for its reduction
//! budget, folds boundary work into the process table, and reports the outcome
//! through [`RunResult`]:
//!
//! ```no_run
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use dreamvm_atom_table::AtomTable;
//! use dreamvm_bif_erlang::BifTable;
//! use dreamvm_sched::{RunResult, Scheduler, SchedulerSet};
//!
//! let primary = Scheduler::new(AtomTable::default(), BifTable::default());
//! let set = SchedulerSet::build(primary, 4);
//! let mut schedulers = set.into_schedulers();
//! // Move each scheduler onto its own OS thread and drive it there.
//! let mut sched = schedulers.remove(0);
//! loop {
//!     match sched.run_one() {
//!         RunResult::Drained | RunResult::HaltRequested(_) => break,
//!         _ => {}
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Background: reductions and preemption
//!
//! BEAM schedules processes cooperatively. Each process is given a reduction
//! budget (4,000 reductions by default, matching OTP's `CONTEXT_REDS`); the
//! interpreter decrements it as it executes instructions, and BIFs and ETS
//! scans charge explicit costs. When the budget reaches zero the process has
//! used its turn and is re-enqueued, giving another runnable process a slot.
//! A process that blocks on `receive` with no matching message parks in a
//! waiting state and is woken when a message or signal arrives; a process
//! waiting on an asynchronous BIF (a trap) parks until the trap completes.
//!
//! DREAM implements the same model. A scheduler slot observes the halt latch,
//! expires due timers, drains staged wakeups and inbound effects, then runs one
//! process for its budget and applies the result before another process runs.
//! Native Rust host work is not reported as reductions, because arbitrary Rust
//! code has no reduction safepoints; its time is attributed separately through
//! the drive ledger.
//!
//! # Main entry points
//!
//! - [`Scheduler`]: own one OS thread's worth of processes and drive its run
//!   queue with [`Scheduler::run_one`] / [`Scheduler::run`] /
//!   [`Scheduler::run_entry`].
//! - [`SchedulerSet`]: build the sibling schedulers of one VM and wire their
//!   shared routing, static placement, and quiescence.
//! - [`Environment`]: VM-wide state (atoms, BIF tables, code and module
//!   registries, ETS, persistent terms) shared by all schedulers through an
//!   [`Arc`].
//! - [`SchedulerIo`]: the per-scheduler I/O surface (ports, distribution inbox,
//!   wake signals, pending wire replies, halt state).
//! - [`Pool`] and [`Task`]: the run queue and per-process execution state.
//! - [`PriorityQueue`] and [`Priority`]: the four BEAM priority levels
//!   (`max`, `high`, `normal`, `low`).
//! - [`BootExecutor`]: drives an OTP `.boot` script through the embedded boot
//!   driver process.
//! - [`ProcessKernel`]: the smaller native-process runtime used without the
//!   interpreter, loader, code server, ETS, ports, or distribution.
//!
//! # Related crates
//!
//! - `dreamvm-native`: the facade most applications depend on; obtains a
//!   scheduler-driven `Node` from `Vm::node()`.
//! - `dreamvm-process`: the process table, mailboxes, links, monitors, and
//!   lifecycle state each scheduler owns.
//! - `dreamvm-interp`: the bytecode interpreter a slot drives.
//! - `dreamvm-node`: distribution coordination that feeds this scheduler's
//!   distribution inbox.
//! - `dreamvm-gc`: garbage collection at scheduler boundaries.
//!
//! # Runtime stance and limitations
//!
//! This crate is runtime-bound: [`Scheduler`] owns mutable state that may only
//! be touched by its scheduler thread, and sibling schedulers coordinate
//! through message passing rather than shared mutable tables. Schedulers are
//! driven on dedicated OS threads; an OS thread may move only before any fiber
//! is polled, via the explicit deferral protocol.
//!
//! The crate has two build shapes. The default `beam` feature provides the full
//! BEAM scheduler: interpreter integration, code loading, ports, distribution,
//! observability, and OTP runtime services. The `native-processes` feature
//! provides only [`ProcessKernel`], a smaller native process runtime without
//! the interpreter, loader, code server, ETS, ports, distribution, or BIF
//! crates. The `unsafe-arena` feature selects the arena garbage collector; the
//! `unsafe-jit` feature installs the native-resume probe used by the JIT. Both
//! are off by default in this crate and enabled by the top-level facade.

#![cfg_attr(
    not(any(feature = "unsafe-jit", feature = "unsafe-arena")),
    deny(unsafe_code)
)]

#[cfg(not(any(feature = "native-processes", feature = "beam")))]
compile_error!("enable either the `native-processes` feature or the additive `beam` feature");

mod host_attachment;
mod process_kernel;
// The resident store is the scheduler's selected resident-ownership authority.
// It is complete and unit-tested, but no production path reaches it yet: the
// kernel still owns residents through `ProcessTable`. The cutover commit that
// makes the store the production owner removes this allow with it.
#[allow(dead_code)]
mod resident_store;
mod spawn_child;

#[cfg(feature = "beam")]
#[doc(hidden)]
pub use process_kernel::{FileDeviceServiceContext, FileDeviceServiceDriver};
pub use process_kernel::{
    NATIVE_SCHEDULER_STACK_SIZE, ProcessKernel, RootRustHostAdmissionError, RootRustHostConfig,
};
pub use spawn_child::{
    ActiveChildReceipt, ChildActivationWiring, ChildAdmission, ChildAdmissionError, ChildBuilder,
    ChildConfig, ChildFactoryPanic, ChildPlan, ChildReadyClaim, ChildReadyError, ChildReceipt,
    ChildReplyFuture, ChildReplyReceiver, ChildRequestSendError, ChildResult, ChildSeat,
    ChildSpawnError, ProcessLinkWitness, ResidentChildSpawner, ResidentRuntime,
    ResidentRuntimeInstaller, ResidentRuntimeReceiver, SpawnChildRequest, StartupCloseClaim,
    resident_runtime_slot,
};

/// Scheduler-thread observer types used by the stopped runtime packet.
///
/// The scheduler already owns both dependency edges. Re-exporting this narrow
/// feature-gated surface keeps assembled hosts from changing the CLI package's
/// locked dependency graph merely to read thread-local counters at shutdown.
#[cfg(all(feature = "beam", feature = "test-observability"))]
pub mod runtime_observation {
    pub use crate::authority_observation::SchedulerAuthoritySnapshot;
    pub use crate::gc_root_observation::RunningProcessGcRootSnapshot;
    pub use dreamvm_bif_inet::{
        SocketListConstructionCounts, take_socket_list_construction_counts,
    };
    pub use dreamvm_gc::{GcObservationSnapshot, take_gc_observation};
    pub use dreamvm_process::authority_observation::ProcessAuthoritySnapshot;
    pub use dreamvm_resources::cross_sched::{
        CrossSchedulerActivitySnapshot, MigrationOverrideSnapshot,
    };
}

/// Private, counter-first RA-4 PID-directory and resident-layout tournament.
///
/// The module is a shadow kernel. It does not install a directory, change PID
/// generation, or alter process and scheduler residency.
#[cfg(all(feature = "beam", feature = "pid-layout-tournament"))]
pub mod pid_layout_tournament;

/// Private, counter-first RA-3/RA-4 run-transfer lease tournament.
///
/// The module joins the selected owner-grant and boxed-resident protocols in a
/// safe shadow kernel. It does not alter production process storage, migration,
/// routing, ingress, or execution.
#[cfg(all(feature = "beam", feature = "run-transfer-tournament"))]
pub mod run_transfer_tournament;

#[cfg(feature = "beam")]
include!("beam.rs");

#[cfg(not(feature = "beam"))]
pub use process_kernel::{RunResult, Scheduler, fiber};
