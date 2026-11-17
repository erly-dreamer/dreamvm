//! Process scheduling and runtime coordination for DREAM.
//!
//! Drive BEAM processes and native Rust processes on a shared scheduler that
//! budgets work in reductions, parks processes that are waiting, and folds
//! asynchronous effects (I/O, timers, distribution, host calls) back into the
//! owning resident store. [`Scheduler`] is the unit a runtime owner drives on a
//! dedicated OS thread; [`SchedulerSet`] wires the siblings that make up one VM.
//!
//! Most application authors do not use this crate directly. The application API
//! called `Node` is provided by `dreamvm-native` and is obtained from
//! `Vm::node()`. This crate is for runtime integrations that own the scheduler
//! drive loop, resident state, and the distribution and host ingress. The
//! stock `dreamvm` executable is currently that integration.
//!
//! # Example
//!
//! A runtime owner constructs schedulers, moves each onto its own OS thread,
//! and repeatedly calls [`Scheduler::run_one`] (or [`Scheduler::run`] to drive
//! until the VM stops). One step runs at most one process for its reduction
//! budget, folds boundary work into resident state, and reports the outcome
//! through [`RunResult`]:
//!
//! ```no_run
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use dreamvm_atom_table::AtomTable;
//! use dreamvm_bif_erlang::BifTable;
//! use dreamvm_sched::{RunResult, Scheduler, SchedulerRunError, SchedulerSet};
//!
//! let primary = Scheduler::new(AtomTable::default(), BifTable::default())?;
//! let set = SchedulerSet::build(primary, 4);
//! let mut schedulers = set.into_schedulers();
//! // Move each scheduler onto its own OS thread and drive it there.
//! let mut sched = schedulers.remove(0);
//! loop {
//!     match sched.run_one() {
//!         RunResult::Drained | RunResult::HaltRequested(_) => break,
//!         RunResult::Exception(pid, SchedulerRunError::OwnedUncaughtException(error)) => {
//!             eprintln!("process {pid:?} raised: {error:?}");
//!         }
//!         RunResult::Exception(pid, error) => {
//!             eprintln!("process {pid:?} could not complete: {error}");
//!         }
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
//! - [`Task`]: per-process interpreter state, co-owned with its process by the
//!   scheduler's resident store.
//! - [`BootExecutor`]: drives an OTP `.boot` script through the embedded boot
//!   driver process.
//! - [`ProcessKernel`]: the smaller native-process runtime used without the
//!   interpreter, loader, code server, ETS, ports, or distribution.
//!
//! # Related crates
//!
//! - `dreamvm-native`: the facade most applications depend on; obtains a
//!   scheduler-driven `Node` from `Vm::node()`.
//! - `dreamvm-process`: process state, mailboxes, links, monitors, and the
//!   lifecycle operations each scheduler owns.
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
//! driven on dedicated OS threads. Runtime assembly may move a complete
//! unclaimed scheduler before its first run; Store home claim then fixes boot,
//! process and fiber drive, terminal close, shutdown, and drop to that owner.
//!
//! The crate has two build shapes. The default `beam` feature provides the full
//! BEAM scheduler: interpreter integration, code loading, ports, distribution,
//! observability, and OTP runtime services. The `native-processes` feature
//! provides only [`ProcessKernel`], a smaller native process runtime without
//! the interpreter, loader, code server, ETS, ports, distribution, or BIF
//! crates. It retains the shared `dreamvm-gc` process-heap sizing dependency
//! because `ProcessKernel` owns those limits in both build shapes. The
//! two build shapes use the same process heap. The default-off `unsafe-jit`
//! feature compiles private native-code inspection support; generated runtime
//! entry remains unavailable.

#![cfg_attr(not(feature = "unsafe-jit"), deny(unsafe_code))]

#[cfg(not(any(feature = "native-processes", feature = "beam")))]
compile_error!("enable either the `native-processes` feature or the additive `beam` feature");

#[cfg(feature = "beam")]
mod classic_datagram;
mod host_attachment;
#[cfg(feature = "beam")]
mod offline_evacuation;
#[cfg(feature = "beam")]
#[allow(
    dead_code,
    reason = "original Port-home caller and owner consumers are joined next"
)]
mod port_home_operation;
#[cfg(feature = "beam")]
mod primitive_port_connect;
#[cfg(feature = "beam")]
mod process_info_probe;
mod process_kernel;

/// Run the private fixed-work alias-reply lookup comparison.
///
/// # Panics
/// Panics when workload inputs or a retained identity contract are invalid.
#[cfg(all(feature = "alias-lookup-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn alias_reply_lookup_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("alias lookup timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    {
        println!("library_test_cfg=false test_observability=false");
        process_kernel::alias_lookup_perf::run_from_env();
    }
}
/// Run the private fixed-work relationship-trace observation comparison.
///
/// # Panics
/// Panics when workload inputs or resident ownership checks are invalid.
#[cfg(all(feature = "relationship-trace-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn relationship_trace_query_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("relationship query timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    {
        println!("library_test_cfg=false test_observability=false");
        resident_store::relationship_trace_perf::run_from_env();
    }
}

/// Run the private fixed-work callback ancestry comparison.
///
/// # Panics
/// Panics for invalid controls or changed ownership/classification contracts.
#[cfg(all(feature = "callback-ancestry-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn callback_ancestry_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("ancestry timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    {
        println!("library_test_cfg=false test_observability=false");
        resident_store::callback_ancestry_perf::run_from_env();
    }
}

// The resident store is the scheduler's selected resident-ownership and
// runnable-lane authority.
mod resident_store;

#[cfg(feature = "beam")]
mod compiled_native_child;
#[cfg(feature = "beam")]
mod selected_native_execution;
#[cfg(feature = "beam")]
mod selected_native_spawn;
#[cfg(all(feature = "beam", feature = "scoped-transaction-jit"))]
#[doc(hidden)]
pub use selected_native_execution::SelectedNativeTransactionOutcome;
#[cfg(feature = "beam")]
#[doc(hidden)]
pub use selected_native_execution::{
    NativeExternalCallerControl, PreparedNativeExternalCaller, SelectedNativeContinuation,
    SelectedNativeExecutor, SelectedNativeLoanRefusal, SelectedNativeOutcome,
    SelectedNativeRunLease, SelectedNativeRunResult, SelectedNativeRunScope,
    SelectedNativeScopedRunResult, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
#[cfg(feature = "beam")]
mod selected_message_trace;
#[cfg(feature = "beam")]
mod selected_message_trace_primitive;
mod selected_timer_arm;
#[cfg(feature = "beam")]
mod selected_tracer_callback;
#[cfg(feature = "beam")]
mod selected_tracer_event;
#[cfg(feature = "beam")]
mod selected_tracer_event_document;
mod spawn_child;
#[cfg(feature = "beam")]
#[doc(hidden)]
pub use dreamvm_timer::{ClockError, TimeWarpMode, VmClock};

#[cfg(feature = "beam")]
pub use compiled_native_child::{
    SelectedNativeChildFactories, SelectedNativeChildFactoryRefusal,
    SelectedNativeChildFactoryRefusalKind, SelectedNativeChildFailure,
    SelectedNativeChildInitialization, SelectedNativeChildPlan,
};

#[cfg(feature = "beam")]
#[doc(hidden)]
pub use process_kernel::{FileDeviceServiceContext, FileDeviceServiceDriver};
pub use process_kernel::{
    NATIVE_SCHEDULER_STACK_SIZE, ProcessKernel, RootRustHostAdmissionError, RootRustHostConfig,
};
#[cfg(feature = "beam")]
#[doc(hidden)]
pub use process_kernel::{
    SelectedDistSpawnConnectionBinding, SelectedFileDeviceMailboxTakeFailure,
    SelectedFileDeviceReceiveSettlement,
};

#[doc(hidden)]
pub use spawn_child::StartupCloseInterrupted;
#[cfg(all(feature = "beam", feature = "test-observability"))]
#[doc(hidden)]
pub use spawn_child::test_bound_selected_close_raw_disconnect;
pub use spawn_child::{
    ActiveChildReceipt, ChildActivationWiring, ChildAdmission, ChildAdmissionError, ChildBuilder,
    ChildConfig, ChildFactoryPanic, ChildPlan, ChildReadyClaim, ChildReadyError, ChildReceipt,
    ChildReplyFuture, ChildReplyReceiver, ChildRequestEnqueueError, ChildRequestSendError,
    ChildRequestSender, ChildResult, ChildSeat, ChildSpawnError, ProcessLinkWitness,
    ResidentChildSpawner, ResidentRuntime, ResidentRuntimeInstaller, ResidentRuntimeReceiver,
    SpawnChildRequest, StartupCloseClaim, TestStartupCompletionObservation, resident_runtime_slot,
};

/// Per-thread counts of how dispatcher runs ended, for the laws that bound how
/// often an effect leaves the dispatcher and re-enters through settlement.
#[cfg(all(feature = "beam", feature = "test-observability"))]
pub mod effect_counters {
    use std::{
        cell::{Cell, RefCell},
        collections::BTreeMap,
    };

    /// What this thread's scheduler did since the last [`take`].
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct EffectCounts {
        /// Dispatcher entries. A slot is entered once and re-entered once per
        /// settlement or same-slot resumption.
        pub dispatcher_runs: u64,
        /// Native logical turns refilled without another Dispatcher entry.
        pub native_quiet_refills: u64,
        /// Fresh terminal cleanup preparations for fitting Dispatcher effects.
        pub fitting_effect_containment_preparations: u64,
        /// Fitting Dispatcher sends that publish without a caught incident.
        pub fitting_sends_published: u64,
        /// Settled native selected-send copy receipts.
        pub native_copy_receipts: u64,
        /// Reductions charged by those native copy receipts.
        pub native_copy_reductions: u64,
        /// Native sends paused at the original target lookup boundary.
        pub native_lookup_pauses: u64,
        /// Quiet receiver copies that publish their original pending MONITOR.
        pub direct_monitor_sends_published: u64,
        /// Alias publications through the fitting Dispatcher consumer.
        pub fitting_alias_sends_published: u64,
        /// Compact routed/ingress publications accepted by their destination.
        pub compact_routed_sends_published: u64,
        /// General-detach routed/ingress publications accepted by their destination.
        pub detached_routed_sends_published: u64,
        /// A deferred scalar intake stopped before another scalar relationship.
        pub scalar_pair_relationship_boundaries: u64,
        /// A deferred scalar intake stopped before another noncompact source.
        pub scalar_pair_other_boundaries: u64,
        /// Original synchronous relationship results installed in dispatch.
        pub fitting_relationship_terminals: u64,
        /// Selected monitor/demonitor relationships committed in dispatch.
        pub fitting_relationship_commits: u64,
        /// Fitting local process monitors committed in dispatch.
        pub fitting_monitor_commits: u64,
        /// Fitting local process demonitors committed in dispatch.
        pub fitting_demonitor_commits: u64,
        /// Self-targeted timer arms committed in dispatch.
        pub fitting_timer_arms: u64,
        /// Local timer accesses settled in dispatch.
        pub fitting_timer_accesses: u64,
        /// Ordinary General Services completed under one resident lease.
        pub fitting_signal_services: u64,
        /// Scalar arrivals published through the original rootless transaction.
        pub rootless_signal_publications: u64,
        /// Active BEAM projections that open a physical process term scope.
        pub active_beam_term_scopes: u64,
        /// Active BEAM projections lending only Task and resident metadata.
        pub active_beam_state_projections: u64,
        /// How each dispatcher run ended: the `InterpError` variant name, or
        /// `Ok` for a normal return.
        pub stops: BTreeMap<&'static str, u64>,
    }

    impl EffectCounts {
        /// Stops of one variant.
        #[must_use]
        pub fn stops_of(&self, kind: &str) -> u64 {
            self.stops.get(kind).copied().unwrap_or(0)
        }

        /// Stops that hand an effect to the scheduler for settlement: every
        /// `*Requested`, `*SettlementReady`, and `*Ready` stop.
        #[must_use]
        pub fn settlement_stops(&self) -> u64 {
            self.stops
                .iter()
                .filter(|(kind, _)| {
                    kind.ends_with("Requested")
                        || kind.ends_with("SettlementReady")
                        || kind.ends_with("Ready")
                })
                .map(|(_, count)| count)
                .sum()
        }
    }

    thread_local! {
        static COUNTS: RefCell<EffectCounts> = RefCell::new(EffectCounts::default());
        static PAUSE_NATIVE_BEFORE_LOOKUP: Cell<bool> = const { Cell::new(false) };
        static PAUSE_NATIVE_AFTER_LOOKUP: Cell<bool> = const { Cell::new(false) };
    }

    /// Pause the next native selected send immediately before target lookup.
    pub fn pause_next_native_send_before_lookup() {
        PAUSE_NATIVE_BEFORE_LOOKUP.set(true);
    }

    /// Pause the next native selected send after its accepted lookup and trace.
    pub fn pause_next_native_send_after_lookup() {
        PAUSE_NATIVE_AFTER_LOOKUP.set(true);
    }

    pub(crate) fn take_native_lookup_pause(after: bool) -> bool {
        let paused = if after {
            PAUSE_NATIVE_AFTER_LOOKUP.replace(false)
        } else {
            PAUSE_NATIVE_BEFORE_LOOKUP.replace(false)
        };
        if paused {
            COUNTS.with(|counts| counts.borrow_mut().native_lookup_pauses += 1);
        }
        paused
    }

    /// Returns and clears this thread's counts.
    #[must_use]
    pub fn take() -> EffectCounts {
        COUNTS.with(|counts| std::mem::take(&mut *counts.borrow_mut()))
    }

    #[cfg(not(feature = "fault-inject"))]
    pub(crate) fn record_rootless_signal_publication() {
        COUNTS.with(|counts| counts.borrow_mut().rootless_signal_publications += 1);
    }

    pub(crate) fn record_active_beam_projection(terms: bool) {
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            if terms {
                counts.active_beam_term_scopes += 1;
            } else {
                counts.active_beam_state_projections += 1;
            }
        });
    }

    pub(crate) fn record_fitting_effect_containment_preparation() {
        COUNTS.with(|counts| counts.borrow_mut().fitting_effect_containment_preparations += 1);
    }

    pub(crate) fn record_fitting_alias_publication() {
        COUNTS.with(|counts| counts.borrow_mut().fitting_alias_sends_published += 1);
    }

    pub(crate) fn record_routed_send_publication(compact: bool) {
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            if compact {
                counts.compact_routed_sends_published += 1;
            } else {
                counts.detached_routed_sends_published += 1;
            }
        });
    }

    pub(crate) fn record_scalar_pair_boundary(relationship: bool) {
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            if relationship {
                counts.scalar_pair_relationship_boundaries += 1;
            } else {
                counts.scalar_pair_other_boundaries += 1;
            }
        });
    }

    pub(crate) fn record_fitting_relationship_terminal() {
        COUNTS.with(|counts| counts.borrow_mut().fitting_relationship_terminals += 1);
    }

    pub(crate) fn record_fitting_relationship_commit(monitor: bool) {
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            counts.fitting_relationship_commits += 1;
            if monitor {
                counts.fitting_monitor_commits += 1;
            } else {
                counts.fitting_demonitor_commits += 1;
            }
        });
    }

    /// Refuse the next fitting relationship after its original result installs.
    /// This test-only checkpoint exercises typed terminal containment.
    pub fn refuse_next_fitting_relationship_commit() {
        crate::process_kernel::refuse_next_fitting_relationship_commit();
    }

    /// Panic at the same post-terminal checkpoint as the typed refusal probe.
    pub fn panic_next_fitting_relationship_commit() {
        crate::process_kernel::panic_next_fitting_relationship_commit();
    }

    pub(crate) fn record_fitting_timer(arm: bool) {
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            if arm {
                counts.fitting_timer_arms += 1;
            } else {
                counts.fitting_timer_accesses += 1;
            }
        });
    }

    pub(crate) fn record_fitting_send_publication() {
        COUNTS.with(|counts| counts.borrow_mut().fitting_sends_published += 1);
    }

    #[cfg(not(feature = "fault-inject"))]
    pub(crate) fn record_fitting_signal_service() {
        COUNTS.with(|counts| counts.borrow_mut().fitting_signal_services += 1);
    }

    pub(crate) fn record_native_copy_receipt(debit: u32) {
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            counts.native_copy_receipts += 1;
            counts.native_copy_reductions += u64::from(debit);
        });
    }

    pub(crate) fn record_direct_monitor_send_publication() {
        COUNTS.with(|counts| counts.borrow_mut().direct_monitor_sends_published += 1);
    }

    pub(crate) fn record_dispatcher_run() {
        COUNTS.with(|counts| counts.borrow_mut().dispatcher_runs += 1);
    }

    pub(crate) fn record_native_quiet_refill() {
        COUNTS.with(|counts| counts.borrow_mut().native_quiet_refills += 1);
    }

    pub(crate) fn record_stop<T>(result: &Result<T, dreamvm_interp::InterpError>) {
        let kind = result
            .as_ref()
            .err()
            .map_or("Ok", dreamvm_interp::InterpError::kind);
        COUNTS.with(|counts| *counts.borrow_mut().stops.entry(kind).or_default() += 1);
    }
}

/// Scheduler-thread observer types used by the stopped runtime packet.
///
/// The scheduler already owns both dependency edges. Re-exporting this narrow
/// feature-gated surface keeps assembled hosts from changing the CLI package's
/// locked dependency graph merely to read thread-local counters at shutdown.
#[cfg(all(feature = "beam", feature = "test-observability"))]
pub mod runtime_observation {
    pub use crate::authority_observation::SchedulerAuthoritySnapshot;
    pub use crate::gc_root_observation::RunningProcessGcRootSnapshot;
    pub use dreamvm_gc::{GcObservationSnapshot, take_gc_observation};
    pub use dreamvm_process::authority_observation::ProcessAuthoritySnapshot;
    pub use dreamvm_resources::cross_sched::{
        CrossSchedulerActivitySnapshot, MigrationOverrideSnapshot,
    };
}

/// Run the private scheduler resource-finalizer workload.
///
/// # Panics
/// Panics for invalid inputs or a violated workload contract.
#[cfg(all(feature = "resource-finalizer-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn resource_finalizer_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("finalizer timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    resource_finalizer_perf::run_from_env();
}

/// Run the private OS-signal drain comparison.
///
/// # Panics
/// Panics for invalid inputs or violated workload contracts.
#[cfg(all(feature = "os-signal-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn os_signal_drain_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("OS-signal timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    run_loop::drain::signal_perf::run_from_env();
}

/// Run the private child-request drain comparison.
///
/// # Panics
/// Panics for invalid inputs or violated workload contracts.
#[cfg(all(feature = "child-request-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn child_request_drain_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("child-request timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    run_loop::drain::child_request_perf::run_from_env();
}

/// Build an owned argument for the private buffer-write workload.
///
/// The result owns its source backing. No scheduler lease, resolver or
/// execution-bank loan escapes this call.
///
/// # Panics
/// Panics if the workload's prepared plan cannot be admitted or retired cleanly.
#[cfg(feature = "prim-buffer-write-bench")]
#[doc(hidden)]
pub fn prim_buffer_write_benchmark_argument(
    scheduler: &Scheduler,
    plan: dreamvm_term::PreparedTermBuildPlan,
) -> dreamvm_term::OwnedTerm {
    #[cfg(any(test, feature = "test-observability"))]
    {
        let _ = scheduler;
        drop(plan);
        panic!("buffer-write timing requires a normal library without optional observers");
    }
    #[cfg(not(any(test, feature = "test-observability")))]
    {
        let environment = scheduler.arc_environment();
        let lease = environment.acquire_scheduler_term_lease().unwrap();
        let (value, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            &lease,
            plan,
            |atom: erly_symbols::Atom| scheduler.atom_table().intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        value
    }
}

/// Run the private current-home sender capture comparison.
///
/// # Panics
/// Panics for invalid inputs or violated workload contracts.
#[cfg(all(feature = "host-op-capture-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn host_op_capture_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("sender capture timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::host_op_capture_perf::run_from_env();
}

/// Run the private owning mailbox-await comparison.
///
/// # Panics
/// Panics for invalid inputs or violated fixture, identity, or cleanup contracts.
#[cfg(all(feature = "mailbox-await-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn mailbox_await_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("await timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::mailbox_await_perf::run_from_env();
}

/// Run the private real-BEAM process-info collection comparison.
///
/// # Panics
/// Panics for invalid fixed inputs or violated source, result or cleanup laws.
#[cfg(all(
    feature = "process-info-snapshot-bench",
    target_os = "linux",
    not(loom)
))]
#[doc(hidden)]
pub fn process_info_snapshot_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("process-info timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::process_info_snapshot_perf::run_from_env();
}

/// Run the private selected-interpreter ETS slot comparison.
///
/// # Panics
/// Panics for invalid fixed inputs or violated source, output or cleanup laws.
#[cfg(all(feature = "ets-slot-rank-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn ets_slot_rank_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("ETS slot timing requires normal libraries without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::ets_slot_rank_perf::run_from_env();
}

#[cfg(feature = "beam")]
include!("beam.rs");

#[cfg(not(feature = "beam"))]
pub use process_kernel::{RunResult, Scheduler, fiber};

#[cfg(all(
    feature = "resource-finalizer-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
mod resource_finalizer_perf;

/// Run the private inet component comparison with genuine scheduler siblings.
///
/// # Panics
/// Panics for invalid inputs or violated workload contracts.
#[cfg(all(feature = "socket-exit-consumer-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn socket_exit_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("socket exit timing requires normal libraries without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::socket_exit_perf::run_from_env();
}

/// Run the private canonical socket-birth and production-drain comparison.
///
/// # Panics
/// Panics for invalid inputs or violated workload contracts.
#[cfg(all(feature = "classic-accept-poll-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn classic_accept_poll_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("classic accept polling requires normal libraries without observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::classic_accept_poll_perf::run_from_env();
}

/// Run the owning selected-exit and constructed name-binding component workload.
///
/// # Panics
///
/// Panics for invalid inputs or violated workload/lifecycle contracts.
#[cfg(all(feature = "selected-owner-exit-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn selected_owner_exit_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("selected owner-exit timing requires ordinary libraries without observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::inbound_name_perf::run_from_env();
}

/// Execute the private real selected fixation-exit workload.
#[cfg(all(feature = "ets-fixation-exit-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn ets_fixation_exit_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("fixation-exit workload requires normal non-observer libraries");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::ets_fixation_exit_perf::run_from_env();
}

/// Run the private real-BEAM sequence admission comparison.
///
/// # Panics
/// Panics for invalid fixed inputs or violated result and retirement laws.
#[cfg(all(feature = "lists-seq-admission-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn lists_seq_admission_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("sequence timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::lists_seq_admission_perf::run_from_env();
}

/// Run the private real-BEAM subtraction root-retirement comparison.
///
/// # Panics
/// Panics for invalid fixed inputs or violated result and retirement laws.
#[cfg(all(feature = "lists-subtract-roots-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn lists_subtract_roots_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("subtraction timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::lists_subtract_roots_perf::run_from_env();
}

/// Run the private real-BEAM Bif0 dispatch consumer.
///
/// # Panics
/// Panics for invalid fixed inputs or violated instruction, result or retirement laws.
#[cfg(all(feature = "bif0-dispatch-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn bif0_dispatch_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("Bif0 timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::bif0_dispatch_perf::run_from_env();
}

/// Run the private real-BEAM ChaCha20-Poly1305 consumer.
///
/// # Panics
/// Panics for invalid fixed inputs or violated vector, result or retirement laws.
#[cfg(all(feature = "crypto-aead-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn crypto_aead_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("crypto timing requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::crypto_aead_perf::run_from_env();
}

/// Run the private original-Scheduler signal readiness consumer.
///
/// # Panics
/// Panics for invalid inputs or violated fixture, identity, or cleanup contracts.
#[cfg(all(feature = "signal-readiness-bench", target_os = "linux", not(loom)))]
#[doc(hidden)]
pub fn signal_readiness_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("signal replay requires a normal library without optional observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::signal_readiness_perf::run_from_env();
}

/// Run the private real native-owner map snapshot consumer.
///
/// # Panics
/// Panics for invalid fixed inputs or violated payload and retirement laws.
#[cfg(all(
    feature = "snapshot-association-consumer",
    target_os = "linux",
    not(loom)
))]
#[doc(hidden)]
pub fn snapshot_association_benchmark(observation: dreamvm_alloc::GlobalObservation) {
    #[cfg(any(test, feature = "test-observability"))]
    {
        let _ = observation;
        panic!("snapshot timing requires a normal library without observers");
    }
    #[cfg(not(any(test, feature = "test-observability")))]
    process_kernel::snapshot_association_perf::run_from_env(observation);
}
