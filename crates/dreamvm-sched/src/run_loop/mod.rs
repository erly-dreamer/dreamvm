//! Drives BEAM processes through scheduler-owned execution slots.
//!
//! A slot folds boundary work into the owning process-state and resident-store
//! halves, runs at most one
//! process for its reduction budget, and applies the result before another
//! process may run. This module also owns direct process spawning, scheduler
//! parking, and slot settlement.
//!
//! [`Scheduler::run_one`] performs one scheduler step. [`Scheduler::run`] keeps
//! driving until the VM stops, and [`Scheduler::run_entry`] drives until a
//! selected entry process returns. Runtime owners with multiple workers drive
//! every pinned scheduler through the same complete [`Scheduler::run_one`]
//! boundary.

pub(crate) mod drain;
pub(crate) mod exit_policy;
pub(crate) mod helpers;
pub(crate) mod module_load;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_config::BootMode;
use dreamvm_error::Class as ExceptionClass;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_gc::ForceCloseResourceDropHook;
use dreamvm_interp::{
    CurrentProcessSlot, Dispatcher, HibernateContinuation, InterpError, LatencyPolicy,
    ProcessBifCtx, ProcessImpl, RunningSlotContext, SchedulerInfo, SchedulingPolicy,
};
use dreamvm_ir::DreamModule;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::{CanonicalMapBuildBudget, Encode, SelectedEncodeContext, SelectedEncodeRecipe};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::PendingApplyFun;
#[cfg(not(feature = "unsafe-arena"))]
use dreamvm_process::Process;
use dreamvm_process::{
    CurrentResident, ExitReason, ProcessServices, ProcessStatus, RegName, ReservedProcess,
    ResidentOps, SpawnOpts,
};
use dreamvm_resources::cross_sched::{
    MigrationOverrideReservationError, PreparedMigrationOverride,
};
use dreamvm_resources::{async_bif, native_message_inbox, resource_registry, socket_delivery};
use dreamvm_term::{AtomIndex, Pid as DreamPid};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BuiltTerm, OwnedTerm, PreparedTermBuildPlan, RegionSetTermBuildRejection};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_trace::flags::{TRACE_SCHED, TRACE_SCHED_EXIT};

#[cfg(feature = "term-heap-kernel-migration")]
use crate::process_kernel::RunningResidentMaterialization;
use crate::resident_store::{ActiveExecution, InitialMembership, ResidentExecution};
#[cfg(feature = "test-observability")]
use crate::root_inventory::RootCategory;
use crate::root_inventory::RootCountPlan;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::task::PendingResidentMaterialization;
use crate::{DirectSpawnError, EntryPoint, RunResult, Scheduler, Task};
use helpers::max_heap_size_do_kill;
#[cfg(feature = "term-heap-kernel-migration")]
use helpers::{
    SelectedSystemMonitorEvent, check_long_msgq_edges, queue_selected_system_monitor_event,
    selected_profile_mfa_at_ip, selected_system_monitor_mfa_at_ip,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use helpers::{
    atom_undefined_from_table, build_busy_port_monitor_msg, build_long_schedule_msg,
    check_long_msgq, emit_gc_monitor_messages, maybe_emit_exit_trace, mfa_term_at_ip,
    sched_trace_hook,
};
use module_load::{AutoloadFailure, AutoloadRequest};

/// Slot budget for an armed `init:stop` halt drain (see
/// `SchedulerIo::halt_drain`). Quiescence normally arrives within a handful
/// of slots (the io chain after `q().` is shell -> group -> user_drv ->
/// prim_tty); the budget only matters when a busy-looping process never
/// parks. 100k slots keeps that worst case sub-second-ish in debug builds
/// while leaving generous room for a deep io fan-out.
const HALT_DRAIN_SLOT_BUDGET: u32 = 100_000;
#[cfg(not(feature = "term-heap-kernel-migration"))]
const SCHED_TRACE_FLAGS: u32 = TRACE_SCHED | TRACE_SCHED_EXIT;
#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_NATIVE_APPLY_RETRY_DELAY_MS: u64 = 1;

/// One scheduler drive's exact reduction-accounting phase.
///
/// A resident may finish before dispatch starts, or a selected service may
/// finish the slot before the ordinary schedule-out epilogue. Only the latter
/// has a live budget to fold. Consuming that phase keeps the early-return and
/// ordinary paths on one exactly-once rule.
#[derive(Default)]
struct SlotReductionAccounting {
    open: bool,
}

impl SlotReductionAccounting {
    fn open(&mut self) {
        debug_assert!(
            !self.open,
            "a scheduler slot opens reduction accounting once"
        );
        self.open = true;
    }

    fn take_spent(&mut self, fcalls: i32) -> Option<u64> {
        if !std::mem::replace(&mut self.open, false) {
            return None;
        }
        Some((LatencyPolicy::SLOT_BUDGET as i64 - fcalls as i64).max(0) as u64)
    }
}

/// One slot's observation that process cleanup may release a shared `+P`
/// seat. The shared epoch makes the drop path idempotent across nested guards
/// and ensures unwinding cleanup still wakes every scheduler exactly once.
pub(super) struct ProcessCapacityReleaseWakeGuard {
    directory: Arc<dreamvm_process::PidDirectory>,
    observed_epoch: u64,
    notified_epoch: Arc<AtomicU64>,
    notifies: Arc<[Arc<tokio::sync::Notify>]>,
}

fn fan_out_process_capacity_epoch(
    current: u64,
    notified_epoch: &AtomicU64,
    notifies: &[Arc<tokio::sync::Notify>],
) {
    loop {
        let notified = notified_epoch.load(Ordering::Acquire);
        if notified >= current {
            return;
        }
        if notified_epoch
            .compare_exchange_weak(notified, current, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            for notify in notifies {
                notify.notify_one();
            }
            return;
        }
    }
}

impl Drop for ProcessCapacityReleaseWakeGuard {
    fn drop(&mut self) {
        let current = self.directory.process_capacity_epoch();
        if current == self.observed_epoch {
            return;
        }
        fan_out_process_capacity_epoch(current, &self.notified_epoch, &self.notifies);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum PendingResidentMaterializationAttempt {
    Installed,
    MailboxAwaitStarted,
    BeamYield,
    RustlerNifComplete,
    NativeFiber(crate::task::PendingNativeFiberSendSuccess),
    FiberEval(crate::task::PreparedResidentFiberEval),
    FiberResolver(crate::task::PreparedResidentFiberResolver),
    FiberDeliver(dreamvm_process::FiberDeliver),
    InetWaitInstalled,
    InetSignalFirst(crate::task::PendingResidentInetControl),
    ExceptionFrom(crate::task::CompletedResidentExceptionFromSequence),
    Retry(PendingResidentMaterialization),
    Fatal(InterpError),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedFiberEvalAdmission {
    Ready(DreamPid),
    Retry(crate::task::PreparedResidentFiberEval),
    Unavailable(crate::task::PreparedResidentFiberEval),
    Fatal,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedFiberEvalJoinedAdmission<P> {
    Ready(DreamPid),
    Retry(crate::task::PreparedResidentFiberEval, P),
    Unavailable(crate::task::PreparedResidentFiberEval, P),
    Fatal(P),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedFiberResolverAdmission {
    Ready {
        runner: DreamPid,
        operation: crate::task::PreparedResidentFiberResolverOperation,
    },
    Retry(crate::task::PreparedResidentFiberResolver),
    Unavailable(crate::task::PreparedResidentFiberResolverOperation),
    Fatal,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedFreshChildImport {
    Installed,
    Retry,
    Fatal,
}

fn direct_placement_reservation_error(
    error: MigrationOverrideReservationError,
) -> DirectSpawnError {
    match error {
        MigrationOverrideReservationError::Capacity => DirectSpawnError::SystemLimit,
        MigrationOverrideReservationError::ForeignPid => {
            panic!("a freshly minted pid must belong to the placement VM domain")
        }
        MigrationOverrideReservationError::AlreadyPresent => {
            panic!("a freshly minted pid cannot have stale placement metadata")
        }
    }
}

/// A fully prepared direct BEAM process.
///
/// Every member is move-only and retains one exact authority: a scheduler
/// resident seat, BEAM task, joined live/route shard and any static placement
/// metadata. Dropping this private candidate before [`Self::publish`] exposes
/// nothing and returns the `+P` reservation.
struct ReservedBeamProcess<'placement> {
    process: ReservedProcess,
    placement: Option<PreparedMigrationOverride<'placement>>,
    task: Task<LatencyPolicy>,
}

/// Closed boot-only state captured immediately before direct admission.
struct BootDriverPreparation {
    initial_call: Option<(AtomIndex, AtomIndex)>,
    group_leader: Option<DreamPid>,
}

impl BootDriverPreparation {
    fn snapshot(atom_table: &dreamvm_atom_table::AtomTable, services: &ProcessServices) -> Self {
        // OTP boot MFAs are entered through erlang:apply/2. Preserve the
        // graceful atom-cap fallback by leaving the observation absent if
        // either fixed atom cannot be interned.
        let initial_call = match (atom_table.intern("erlang"), atom_table.intern("apply")) {
            (Ok(module), Ok(function)) => Some((module, function)),
            _ => None,
        };
        // Kernel I/O bring-up runs before `user` exists. `init` stands in for
        // that window, which is the arrangement OTP boots into: `init` is pid
        // `<0.0.0>`, it registers itself before it reads the boot script
        // (`erts/preloaded/src/init.erl` `boot/1`), it is its own group leader
        // (`erl_process.c` gives a process created without one its own pid),
        // and it relays io_requests to `whereis(user)` per request. A missing
        // name or a port registration retains the process's self group-leader
        // fallback.
        //
        // The fallback is load-bearing because the boot driver is transient and
        // what it starts is not. `application_master:init/3` resolves
        // `group_leader() == whereis(init)` exactly once and records the atom
        // `init` when it holds and the raw pid when it does not; only the atom
        // form makes `relay_to_group_leader/2` re-read `whereis(user)` per
        // request (`lib/kernel/src/application_master.erl`). With the boot
        // driver as its own group leader that test failed, so every application
        // master recorded the driver's pid and relayed every later io_request
        // to a process that had already exited: no output, no `io_reply`, and
        // an `io:format/2` from anything under an application never returned.
        let resolve = |name: &str| {
            atom_table
                .intern(name)
                .ok()
                .and_then(|name| match services.whereis_name(&name) {
                    Some(RegName::Pid(pid)) => Some(pid),
                    _ => None,
                })
        };
        let group_leader = resolve("user").or_else(|| resolve("init"));
        Self {
            initial_call,
            group_leader,
        }
    }
}

impl ReservedBeamProcess<'_> {
    fn prepare_boot_driver(&mut self, preparation: BootDriverPreparation) {
        self.process
            .prepare_boot_driver(preparation.initial_call, preparation.group_leader);
    }

    /// Enter the no-error publication tail.
    ///
    /// Task storage is seated privately first, joined process liveness follows,
    /// and the run-queue token is pushed last. There is intentionally no
    /// `Result` after this method begins.
    fn prepare_fiber(&mut self) {
        self.process.prepare_beam_fiber();
    }

    fn publish(self, kernel: &mut crate::ProcessKernel) -> Result<DreamPid, DirectSpawnError> {
        let Self {
            process,
            placement,
            task,
        } = self;
        let pid = process.pid().clone();
        let (candidate, mut publication) = process
            .into_runtime_admission()
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let seat = kernel
            .residents
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Beam(Box::new(task))),
                InitialMembership::Queued,
            )
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let resident = seat.install();
        if let Some(placement) = placement {
            placement.publish();
        }
        assert!(
            publication.try_publish(),
            "a private BEAM PID publishes once"
        );
        let _ = resident.commit();
        Ok(pid)
    }

    /// Publish after one caller-owned, allocation-complete previsibility join.
    ///
    /// Every fallible process and resident-seat preparation completes before
    /// `join` receives the private PID. The join therefore forms part of the
    /// no-error publication tail: it must consume only authority whose
    /// capacity was reserved by the caller and cannot expose the process.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn publish_after_join<P>(
        self,
        kernel: &mut crate::ProcessKernel,
        payload: P,
        join: impl FnOnce(&DreamPid, P),
    ) -> Result<DreamPid, (DirectSpawnError, P)> {
        let Self {
            process,
            placement,
            task,
        } = self;
        let pid = process.pid().clone();
        let (candidate, mut publication) = match process.into_runtime_admission() {
            Ok(prepared) => prepared,
            Err(_) => return Err((DirectSpawnError::SystemLimit, payload)),
        };
        let seat = match kernel.residents.prepare_runtime_seat(
            candidate,
            &publication,
            ResidentExecution::Active(ActiveExecution::Beam(Box::new(task))),
            InitialMembership::Queued,
        ) {
            Ok(seat) => seat,
            Err(_) => return Err((DirectSpawnError::SystemLimit, payload)),
        };

        join(&pid, payload);
        let resident = seat.install();
        if let Some(placement) = placement {
            placement.publish();
        }
        assert!(
            publication.try_publish(),
            "a private BEAM PID publishes once"
        );
        let _ = resident.commit();
        Ok(pid)
    }
}

#[cfg(all(test, feature = "fault-inject"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirectAdmissionFailpoint {
    BeforeProcessReservation,
    AfterProcessReservation,
    AfterPlacementReservation,
    BeforePublication,
}

#[cfg(all(test, feature = "fault-inject"))]
thread_local! {
    static DIRECT_ADMISSION_FAILPOINT: std::cell::Cell<Option<DirectAdmissionFailpoint>> =
        const { std::cell::Cell::new(None) };
    static ABANDONED_DIRECT_PID: std::cell::RefCell<Option<DreamPid>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, feature = "fault-inject"))]
fn direct_admission_failpoint(stage: DirectAdmissionFailpoint, pid: Option<&DreamPid>) -> bool {
    DIRECT_ADMISSION_FAILPOINT.with(|armed| {
        if armed.get() != Some(stage) {
            return false;
        }
        armed.set(None);
        ABANDONED_DIRECT_PID.with(|captured| *captured.borrow_mut() = pid.cloned());
        true
    })
}

#[cfg(all(test, feature = "fault-inject"))]
pub(crate) fn arm_direct_admission_failpoint(stage: DirectAdmissionFailpoint) {
    DIRECT_ADMISSION_FAILPOINT.with(|armed| {
        assert!(
            armed.replace(Some(stage)).is_none(),
            "direct failpoint already armed"
        )
    });
    ABANDONED_DIRECT_PID.with(|captured| {
        captured.borrow_mut().take();
    });
}

#[cfg(all(test, feature = "fault-inject"))]
pub(crate) fn take_abandoned_direct_pid() -> Option<DreamPid> {
    ABANDONED_DIRECT_PID.with(|captured| captured.borrow_mut().take())
}

/// Pillar-3 virtual clock (testing-experience.md): the timer-park cap applied
/// only while an enabled virtual clock is installed on this scheduler thread.
/// The park deadline is virtual time, so a real sleep toward it would burn
/// wall-clock seconds waiting for time that only `advance` moves. Capping the
/// nap lets an idle scheduler re-check virtual now within a couple ms of an
/// `advance` and fire the now-due timer promptly. Production VMs install no
/// virtual clock, so this cap never applies to them.
const VIRTUAL_CLOCK_PARK_CAP_MS: u64 = 2;

/// Convert a relative scheduler timeout to the monotonic absolute deadline.
///
/// Native APIs deliberately saturate durations that exceed the scheduler's
/// millisecond representation. Preserve that contract when adding the current
/// clock so a very large finite wait stays far-future instead of overflowing.
#[inline]
fn absolute_deadline(now: u64, relative_ms: Option<u64>) -> Option<u64> {
    relative_ms.map(|ms| now.saturating_add(ms))
}

/// Whether a slot boundary must enter the collector.
///
/// `allocation_pressure` is distinct from `young_full`: DREAM stores the Y
/// stack outside the physical young region, so heap + stack + OTP's guard can
/// exhaust the logical BEAM block while the region itself is still below its
/// limit. That ordinary allocation-pressure edge carries no instruction
/// reservation and must still collect before the process is resumed.
///
/// `binary_vheap_full` mirrors OTP's `off_heap.overhead > bin_vheap_sz` term in
/// `erl_gc.h`'s `ERTS_IS_GC_DESIRED_INTERNAL`. A refc binary costs a fixed
/// handful of heap words no matter how large its payload, so without this term
/// a process can hold megabytes of binary while every other condition reports a
/// nearly-empty heap -- and nothing ever asks it to collect.
#[inline]
fn should_collect_at_boundary(
    young_full: bool,
    allocation_pressure: bool,
    explicit_gc: bool,
    heap_capacity_request: bool,
    binary_vheap_full: bool,
) -> bool {
    young_full || allocation_pressure || explicit_gc || heap_capacity_request || binary_vheap_full
}

#[cfg(feature = "unsafe-arena")]
fn detach_slot_escape_from_arena(result: Result<Term, InterpError>) -> Result<Term, InterpError> {
    match result {
        Ok(value) => Ok(value.copy_into(&mut dreamvm_term::Arena::off_heap())),
        Err(InterpError::Exception(mut exception)) => {
            exception.detach_from_arena();
            Err(InterpError::Exception(exception))
        }
        Err(InterpError::ApplyFunRequested {
            mut execution,
            resume_ip,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            omit_raise_site_frame,
            mut cont,
        }) => {
            // The scheduler has not installed either value in the resident
            // root inventory yet. Detach both before slot-boundary collection,
            // including the original fun and arguments of AdmissionPending.
            cont.detach_off_heap();
            execution.detach_off_heap();
            Err(InterpError::ApplyFunRequested {
                execution,
                resume_ip,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                omit_raise_site_frame,
                cont,
            })
        }
        other => other,
    }
}

struct RunningGcSnapshot {
    heap_before_gc: usize,
    young_limit: usize,
    /// Whether the process's off-heap binary payload has passed its virtual-heap
    /// limit. Read here so the `will_gc` prediction can mirror the later
    /// boundary decision without re-borrowing the process.
    binary_vheap_full: bool,
    /// Old-generation occupancy, read alongside `heap_before_gc` so the
    /// fresh-heap reservation test below can be settled before the collection
    /// rather than inside the `proc` borrow.
    old_before_gc: usize,
    /// Whether a minor pass would escalate to a full sweep. Read here so the
    /// sweep KIND is known before the `gc_*_start` trace event is emitted,
    /// mirroring OTP's decide-then-trace order (`erl_gc.c:800`).
    minor_escalates: bool,
    gc_request: Option<dreamvm_process::GcRequest>,
    trace_flags: u32,
    tracer: Option<DreamPid>,
    /// Pre-collection GC counters, captured here so the `gc_*_start` trace
    /// event can carry the same proplist
    /// `process_info(Pid, garbage_collection_info)` would report at that
    /// instant, and so the `gc_*_end` event can subtract to get OTP's
    /// `reclaimed_now`. Captured with the rest of the trace state before the
    /// exact Task and Process root projection.
    gc_info: dreamvm_process::GcInfoSnapshot,
    #[cfg(feature = "term-heap-kernel-migration")]
    max_heap_size: Option<usize>,
    #[cfg(feature = "term-heap-kernel-migration")]
    max_heap_size_kill: bool,
    #[cfg(feature = "term-heap-kernel-migration")]
    max_heap_size_error_logger: bool,
    #[cfg(feature = "term-heap-kernel-migration")]
    max_heap_size_include_shared_binaries: bool,
    #[cfg(feature = "term-heap-kernel-migration")]
    min_heap_size: usize,
    #[cfg(feature = "term-heap-kernel-migration")]
    mailbox_root_words: usize,
    #[cfg(feature = "term-heap-kernel-migration")]
    message_queue_data_off_heap: bool,
}

/// Clears the snapshot collector's process-local heap-cap state at slot exit.
///
/// The arena collector gets the same restoration from `ProcessArenaGuard`.
#[cfg(not(feature = "unsafe-arena"))]
struct SnapshotAllocPressureGuard;

#[cfg(not(feature = "unsafe-arena"))]
impl Drop for SnapshotAllocPressureGuard {
    fn drop(&mut self) {
        dreamvm_gc::clear_alloc_pressure_cap();
    }
}

impl Default for RunningGcSnapshot {
    fn default() -> Self {
        Self {
            heap_before_gc: 0,
            young_limit: usize::MAX,
            binary_vheap_full: false,
            old_before_gc: 0,
            minor_escalates: false,
            gc_request: None,
            trace_flags: 0,
            tracer: None,
            gc_info: dreamvm_process::GcInfoSnapshot::default(),
            #[cfg(feature = "term-heap-kernel-migration")]
            max_heap_size: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            max_heap_size_kill: false,
            #[cfg(feature = "term-heap-kernel-migration")]
            max_heap_size_error_logger: false,
            #[cfg(feature = "term-heap-kernel-migration")]
            max_heap_size_include_shared_binaries: false,
            #[cfg(feature = "term-heap-kernel-migration")]
            min_heap_size: dreamvm_gc::INITIAL_HEAP_SIZE,
            #[cfg(feature = "term-heap-kernel-migration")]
            mailbox_root_words: 0,
            #[cfg(feature = "term-heap-kernel-migration")]
            message_queue_data_off_heap: false,
        }
    }
}

/// Non-kernel half of one production BEAM scheduler slot.
///
/// `ProcessKernel` keeps the exact withdrawn [`crate::RunLease`] armed for the
/// whole interpreter slice. This private projection lends only the disjoint
/// scheduler I/O and observation fields needed beside that lease, so the slot
/// never recovers a second process authority or aliases the resident store.
/// It is constructed immediately before one dequeue and cannot escape that
/// lexical slot.
struct BeamSlotDriver<'slot> {
    env: &'slot Arc<crate::Environment>,
    slot_context_cache: &'slot mut crate::SlotContextCache,
    io: &'slot mut crate::io::SchedulerIo,
    code_service: &'slot dreamvm_interp::CodeServiceHandle,
    id: crate::SchedulerId,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    wakeups_scratch: &'slot mut Vec<dreamvm_interp::Wake>,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    signal_wakeups_scratch: &'slot mut Vec<DreamPid>,
    deleted_modules_scratch: &'slot mut Vec<AtomIndex>,
    sched_profile_active: &'slot mut bool,
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_profile_events: &'slot mut crate::PendingSelectedSystemProfiles,
    #[cfg(feature = "test-observability")]
    gc_root_observation: &'slot mut crate::gc_root_observation::RunningProcessGcRootCounters,
    #[cfg(feature = "test-observability")]
    work_observation: &'slot mut crate::work_observation::SchedulerWorkCounters,
    #[cfg(feature = "test-observability")]
    authority_observation: &'slot mut crate::authority_observation::SchedulerAuthorityCounters,
    msacc_acc: &'slot mut dreamvm_bif_erlang::msacc::SlotAccumulator,
    async_bif_vm_state: &'slot Arc<dreamvm_resources::async_bif::AsyncBifVmState>,
    pending_fiber_bootstraps: &'slot mut HashMap<(u32, u32), i64>,
}

/// Heap-independent identity and destination snapshot for one emulator report.
///
/// An uncaught exception retires its resident before transient apply routing
/// decides whether the emulator report is needed. Keeping this projection
/// beside the exception preserves the dying process identity, group leader,
/// and exact raw `system_logger` destination without retaining Process or Store
/// authority beyond the lease.
pub(crate) struct PendingEmulatorErrorReport {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    source: DreamPid,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    group_leader: DreamPid,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    system_logger: Term,
    #[cfg(feature = "term-heap-kernel-migration")]
    system_logger: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
    #[cfg(feature = "term-heap-kernel-migration")]
    recipe: SelectedEncodeRecipe,
}

/// Complete selected emulator report source sealed before owner close.
///
/// The exit reason is the only graph role. Every key and every other value is
/// a scalar known before the dying process gives up its resident authority.
#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedEmulatorErrorReportEncode {
    source: DreamPid,
    group_leader: DreamPid,
    reason: OwnedTerm,
    distributed: bool,
    timestamp_us: i64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Encode for SelectedEmulatorErrorReportEncode {
    fn selected_owned_role_count(&self) -> usize {
        1
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        const INNER_MAP_BUDGET: CanonicalMapBuildBudget =
            CanonicalMapBuildBudget::new(2, 4, 64, 1_024);
        const METADATA_MAP_BUDGET: CanonicalMapBuildBudget =
            CanonicalMapBuildBudget::new(4, 16, 256, 4_096);

        let reason = context.owned_role(self.reason.clone())?;
        let source = context.pid(self.source.clone())?;
        let group_leader = context.pid(self.group_leader.clone())?;
        let format = if self.distributed {
            b"Error in process ~p on node ~p with exit value:~n~p~n".as_slice()
        } else {
            b"Error in process ~p with exit value:~n~p~n".as_slice()
        };
        let mut format_list = context.nil()?;
        for byte in format.iter().rev().copied() {
            let byte = context.signed(i64::from(byte))?;
            format_list = context.cons(byte, format_list)?;
        }

        let mut args = context.nil()?;
        args = context.cons(reason, args)?;
        if self.distributed {
            let node = context.atom(self.source.node_atom())?;
            args = context.cons(node, args)?;
        }
        args = context.cons(source, args)?;

        let emulator_key = context.atom(erly_symbols::Atom::known("emulator"))?;
        let true_value = context.atom(erly_symbols::Atom::known("true"))?;
        let tag_key = context.atom(erly_symbols::Atom::known("tag"))?;
        let error_value = context.atom(erly_symbols::Atom::known("error"))?;
        let error_logger = context.canonical_map(
            &[(emulator_key, true_value), (tag_key, error_value)],
            INNER_MAP_BUDGET,
        )?;

        let error_logger_key = context.atom(erly_symbols::Atom::known("error_logger"))?;
        let gl_key = context.atom(erly_symbols::Atom::known("gl"))?;
        let pid_key = context.atom(erly_symbols::Atom::known("pid"))?;
        let time_key = context.atom(erly_symbols::Atom::known("time"))?;
        let timestamp = context.signed(self.timestamp_us)?;
        let metadata = context.canonical_map(
            &[
                (error_logger_key, error_logger),
                (gl_key, group_leader),
                (pid_key, source),
                (time_key, timestamp),
            ],
            METADATA_MAP_BUDGET,
        )?;
        let log = context.atom(erly_symbols::Atom::known("log"))?;
        let error = context.atom(erly_symbols::Atom::known("error"))?;
        context.tuple(&[log, error, format_list, args, metadata])
    }
}

impl PendingEmulatorErrorReport {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn capture(
        process: &dreamvm_process::Process,
        system_logger: Term,
    ) -> PendingEmulatorErrorReport {
        Self {
            source: process.pid.clone(),
            group_leader: process
                .group_leader
                .clone()
                .unwrap_or_else(|| process.pid.clone()),
            system_logger,
        }
    }

    /// Prepare the complete selected emulator message before the dying owner
    /// closes. Only its rootless destination and one owned exit-reason role
    /// survive into post-close settlement.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare(
        process: &dreamvm_process::Process,
        system_logger: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
        reason: OwnedTerm,
        distributed: bool,
        timestamp_us: i64,
    ) -> Result<Self, OwnedTerm> {
        let source = process.pid.clone();
        let group_leader = process
            .group_leader
            .clone()
            .unwrap_or_else(|| process.pid.clone());
        let recipe = match SelectedEncodeRecipe::try_from_owned(SelectedEmulatorErrorReportEncode {
            source: source.clone(),
            group_leader: group_leader.clone(),
            reason,
            distributed,
            timestamp_us,
        }) {
            Ok(recipe) => recipe,
            Err(failure) => return Err(failure.source.reason),
        };
        Ok(Self {
            system_logger,
            recipe,
        })
    }
}

pub(crate) enum PostBeamSlotEffect {
    None,
    ApplyResult {
        pid: DreamPid,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        result: Term,
        #[cfg(feature = "term-heap-kernel-migration")]
        result: OwnedTerm,
    },
    ApplyException {
        pid: DreamPid,
        class: ExceptionClass,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reason: Term,
        #[cfg(feature = "term-heap-kernel-migration")]
        reason: OwnedTerm,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        stacktrace: Term,
        #[cfg(feature = "term-heap-kernel-migration")]
        stacktrace: OwnedTerm,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        caught_reason: Term,
        #[cfg(feature = "term-heap-kernel-migration")]
        caught_reason: OwnedTerm,
        log_if_undelivered: bool,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        emulator_report: PendingEmulatorErrorReport,
        #[cfg(feature = "term-heap-kernel-migration")]
        emulator_report: Option<PendingEmulatorErrorReport>,
    },
    Autoload {
        pid: DreamPid,
        module: AtomIndex,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    FiberEvalStart {
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberEval,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    FiberResolverStart {
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberResolver,
    },
}

/// Heap-independent active-BEAM result retained until owner-exit commits.
///
/// The interpreter result and its scheduler post-effect cannot surface while
/// owner-exit fanout remains retryable. The selected terminal owns this DTO
/// beside its resident-close authority and releases it only after scheduler
/// cleanup and physical close have completed.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PendingActiveBeamCompletion {
    pid: DreamPid,
    outcome: PendingActiveBeamOutcome,
    post_effect: PostBeamSlotEffect,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum PendingActiveBeamOutcome {
    Returned(OwnedTerm),
    Uncaught(dreamvm_interp::OwnedUncaughtException),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingActiveBeamCompletion {
    pub(crate) fn new(pid: DreamPid, result: OwnedTerm, post_effect: PostBeamSlotEffect) -> Self {
        Self {
            pid,
            outcome: PendingActiveBeamOutcome::Returned(result),
            post_effect,
        }
    }

    fn uncaught(
        pid: DreamPid,
        exception: dreamvm_interp::OwnedUncaughtException,
        post_effect: PostBeamSlotEffect,
    ) -> Self {
        Self {
            pid,
            outcome: PendingActiveBeamOutcome::Uncaught(exception),
            post_effect,
        }
    }

    pub(crate) fn preserves_transient_route(&self) -> bool {
        matches!(
            self.post_effect,
            PostBeamSlotEffect::ApplyResult { .. } | PostBeamSlotEffect::ApplyException { .. }
        )
    }

    fn into_parts(self) -> (DreamPid, PendingActiveBeamOutcome, PostBeamSlotEffect) {
        (self.pid, self.outcome, self.post_effect)
    }
}

impl BeamSlotDriver<'_> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn take_default_message_wakes(&mut self) -> Vec<dreamvm_interp::Wake> {
        std::mem::take(self.wakeups_scratch)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn take_default_message_wakes(&mut self) -> Vec<dreamvm_interp::Wake> {
        Vec::new()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn restore_default_message_wakes(&mut self, wakes: Vec<dreamvm_interp::Wake>) {
        *self.wakeups_scratch = wakes;
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn restore_default_message_wakes(&mut self, wakes: Vec<dreamvm_interp::Wake>) {
        assert!(
            wakes.is_empty(),
            "selected resident callbacks publish no raw message wake"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn take_default_signal_wakes(&mut self) -> Vec<DreamPid> {
        std::mem::take(self.signal_wakeups_scratch)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn take_default_signal_wakes(&mut self) -> Vec<DreamPid> {
        Vec::new()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn restore_default_signal_wakes(&mut self, wakes: Vec<DreamPid>) {
        *self.signal_wakeups_scratch = wakes;
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn restore_default_signal_wakes(&mut self, wakes: Vec<DreamPid>) {
        assert!(
            wakes.is_empty(),
            "selected resident callbacks publish no raw signal wake"
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn select_active_uncaught_exception(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        task: &mut Task<LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        pid: &DreamPid,
        class: ExceptionClass,
        flags: dreamvm_error::ExceptionFlags,
        value: OwnedTerm,
        stacktrace: OwnedTerm,
        caught_reason: OwnedTerm,
        first_incident: Option<crate::host_attachment::HostPanic>,
        post_effect: &mut PostBeamSlotEffect,
    ) {
        let log_if_undelivered = matches!(class, ExceptionClass::Error | ExceptionClass::Throw);
        let system_logger = self
            .env
            .vm_registries
            .system_flags
            .system_logger_destination();
        let distributed = self
            .env
            .vm_registries
            .is_alive
            .load(std::sync::atomic::Ordering::Relaxed);
        let timestamp_us = dreamvm_bif_erlang::os_system_time_us();
        let emulator_report = PendingEmulatorErrorReport::prepare(
            active.process(),
            system_logger,
            caught_reason.clone(),
            distributed,
            timestamp_us,
        )
        .ok();
        *post_effect = PostBeamSlotEffect::ApplyException {
            pid: pid.clone(),
            class,
            reason: value.clone(),
            stacktrace: stacktrace.clone(),
            caught_reason: caught_reason.clone(),
            log_if_undelivered,
            emulator_report,
        };
        let completion = PendingActiveBeamCompletion::uncaught(
            pid.clone(),
            dreamvm_interp::OwnedUncaughtException::new(class, flags, value, stacktrace),
            std::mem::replace(post_effect, PostBeamSlotEffect::None),
        );
        active
            .exit(
                task,
                heap_scope,
                crate::process_kernel::ActiveSelectedExitReason::from_owned(caught_reason),
                completion,
            )
            .expect("active BEAM terminal prevalidation must match its exact lease");
        if let Some(incident) = first_incident {
            active.retain_active_terminal_contained_incident(incident);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[inline(never)]
fn settle_running_pending_send<'scope>(
    active_kernel: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'scope>,
    task: &mut Task<LatencyPolicy>,
    mut heap_scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
    slot: &mut BeamSlotDriver<'_>,
    pending: crate::task::PendingResidentSend,
) -> PendingResidentMaterializationAttempt {
    match active_kernel.settle_running_selected_send(
        task,
        &mut heap_scope,
        &mut slot.io.port_table,
        pending,
    ) {
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::BeamContinue,
        )
        | crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::RuntimeDebuggerContinue,
        ) => PendingResidentMaterializationAttempt::Installed,
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::BeamYield,
        ) => PendingResidentMaterializationAttempt::BeamYield,
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::NativeFiber(outcome),
        ) => PendingResidentMaterializationAttempt::NativeFiber(outcome),
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::RustHostComplete,
        ) => unreachable!("a running Task terminal cannot complete a RustHost send"),
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::RustlerNifComplete,
        ) => PendingResidentMaterializationAttempt::RustlerNifComplete,
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::NifInitContinue(request),
        ) => PendingResidentMaterializationAttempt::Retry(PendingResidentMaterialization::NifInit(
            request,
        )),
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::InetControl(pending),
        ) => PendingResidentMaterializationAttempt::Retry(
            PendingResidentMaterialization::InetControl(*pending),
        ),
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::MailboxAwaitStarted,
        ) => PendingResidentMaterializationAttempt::MailboxAwaitStarted,
        crate::process_kernel::RunningResidentSendSettlement::Retry(pending) => {
            PendingResidentMaterializationAttempt::Retry(PendingResidentMaterialization::Send(
                pending,
            ))
        }
        crate::process_kernel::RunningResidentSendSettlement::Fatal(failure) => {
            PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(failure))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[inline(never)]
fn settle_running_non_send_materialization<'scope>(
    active_kernel: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'scope>,
    task: &mut Task<LatencyPolicy>,
    mut heap_scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
    slot: &mut BeamSlotDriver<'_>,
    pending: PendingResidentMaterialization,
) -> PendingResidentMaterializationAttempt {
    match pending {
        PendingResidentMaterialization::Operand(request) => {
            match active_kernel.install_running_operand_materialization(
                task,
                &mut heap_scope,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::Operand(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::OperandMaterializationFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::ListDeconstruction(request) => {
            match active_kernel.install_running_list_deconstruction(task, &mut heap_scope, request)
            {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::ListDeconstruction(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::ListDeconstructionFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::TupleElement(request) => {
            match active_kernel.install_running_tuple_element_projection(
                task,
                &mut heap_scope,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::TupleElement(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::TupleElementProjectionFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::UpdateRecord(request) => {
            match active_kernel.install_running_update_record_materialization(
                task,
                &mut heap_scope,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::UpdateRecord(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::UpdateRecordMaterializationFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::PersistentTerm(request) => {
            match active_kernel.install_running_persistent_term_settlement(
                task,
                &mut heap_scope,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::PersistentTerm(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::PersistentTermSettlementFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::Ets(request) => {
            match active_kernel.install_running_ets_settlement(task, &mut heap_scope, request) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::Ets(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::EtsSettlementFailed(
                        failure,
                    ))
                }
            }
        }
        PendingResidentMaterialization::NifInit(request) => {
            match active_kernel.settle_running_resident_nif_init(
                task,
                &mut heap_scope,
                &slot.env.code_server,
                request,
            ) {
                crate::process_kernel::RunningResidentNifInitSettlement::ResultReady(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::StatelessBif(request),
                    )
                }
                crate::process_kernel::RunningResidentNifInitSettlement::Retry {
                    request,
                    allocation_retry: _,
                } => PendingResidentMaterializationAttempt::Retry(
                    PendingResidentMaterialization::NifInit(request),
                ),
                crate::process_kernel::RunningResidentNifInitSettlement::Send(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::Send(pending),
                    )
                }
                crate::process_kernel::RunningResidentNifInitSettlement::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::ResidentNifInitSettlementFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::SelectVal(request) => {
            match active_kernel.install_running_select_val_materialization(
                task,
                &mut heap_scope,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::SelectVal(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::SelectValMaterializationFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::PutRecord(request) => {
            match active_kernel.install_running_put_record_materialization(
                task,
                &mut heap_scope,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::PutRecord(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::PutRecordMaterializationFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::ModuleInfo(request) => {
            match active_kernel.install_running_module_info_materialization(
                task,
                &mut heap_scope,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::ModuleInfo(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::ModuleInfoMaterializationFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::TracePatternSource(request) => {
            match active_kernel.install_running_selected_trace_pattern_source(
                task,
                &mut heap_scope,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::TracePatternSource(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::SelectedTracePatternSourceFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::CallTrace(request) => {
            match active_kernel.publish_running_selected_call_trace(
                task,
                &mut slot.io.port_table,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::CallTrace(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::SelectedCallTraceEmissionFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::FiberEval(pending) => {
            match active_kernel.prepare_running_selected_fiber_eval(task, &mut heap_scope, pending)
            {
                crate::process_kernel::RunningResidentFiberEvalSettlement::Ready(request) => {
                    PendingResidentMaterializationAttempt::FiberEval(request)
                }
                crate::process_kernel::RunningResidentFiberEvalSettlement::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::FiberEval(pending),
                    )
                }
                crate::process_kernel::RunningResidentFiberEvalSettlement::Fatal => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                        dreamvm_interp::SelectedSendFailure::Detach,
                    ))
                }
            }
        }
        PendingResidentMaterialization::FiberResolver(pending) => {
            match active_kernel.prepare_running_selected_fiber_resolver(
                task,
                &mut heap_scope,
                pending,
            ) {
                crate::process_kernel::RunningResidentFiberResolverSettlement::Ready(request) => {
                    PendingResidentMaterializationAttempt::FiberResolver(request)
                }
                crate::process_kernel::RunningResidentFiberResolverSettlement::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::FiberResolver(pending),
                    )
                }
                crate::process_kernel::RunningResidentFiberResolverSettlement::Fatal => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                        dreamvm_interp::SelectedSendFailure::Detach,
                    ))
                }
            }
        }
        PendingResidentMaterialization::FiberExit(pending) => {
            match active_kernel.settle_running_selected_fiber_exit(task, &mut heap_scope, pending) {
                crate::process_kernel::RunningResidentFiberExitSettlement::Ready(deliver) => {
                    PendingResidentMaterializationAttempt::FiberDeliver(deliver)
                }
                crate::process_kernel::RunningResidentFiberExitSettlement::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::FiberExit(pending),
                    )
                }
                crate::process_kernel::RunningResidentFiberExitSettlement::Fatal => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                        dreamvm_interp::SelectedSendFailure::Publication,
                    ))
                }
            }
        }
        PendingResidentMaterialization::FiberTimerArm(pending) => {
            match active_kernel.prepare_running_selected_fiber_timer(task, &mut heap_scope, pending)
            {
                crate::process_kernel::RunningResidentFiberTimerSettlement::Ready(deliver) => {
                    PendingResidentMaterializationAttempt::FiberDeliver(deliver)
                }
                crate::process_kernel::RunningResidentFiberTimerSettlement::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::FiberTimerArm(pending),
                    )
                }
                crate::process_kernel::RunningResidentFiberTimerSettlement::Fatal => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                        dreamvm_interp::SelectedSendFailure::Detach,
                    ))
                }
            }
        }
        PendingResidentMaterialization::FiberGenCall(pending) => {
            match active_kernel.prepare_running_selected_fiber_gen_call(
                task,
                &mut heap_scope,
                pending,
            ) {
                crate::process_kernel::RunningResidentFiberGenCallSettlement::Send(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::Send(pending),
                    )
                }
                crate::process_kernel::RunningResidentFiberGenCallSettlement::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::FiberGenCall(pending),
                    )
                }
                crate::process_kernel::RunningResidentFiberGenCallSettlement::Failed(deliver) => {
                    PendingResidentMaterializationAttempt::FiberDeliver(deliver)
                }
                crate::process_kernel::RunningResidentFiberGenCallSettlement::Fatal => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                        dreamvm_interp::SelectedSendFailure::Detach,
                    ))
                }
            }
        }
        PendingResidentMaterialization::FiberMultiCall(pending) => {
            match active_kernel.prepare_running_selected_fiber_multi_call(
                task,
                &mut heap_scope,
                pending,
                dreamvm_timer::now_ms(),
            ) {
                crate::process_kernel::RunningResidentFiberMultiCallSettlement::Send(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::Send(pending),
                    )
                }
                crate::process_kernel::RunningResidentFiberMultiCallSettlement::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::FiberMultiCall(pending),
                    )
                }
                crate::process_kernel::RunningResidentFiberMultiCallSettlement::Ready(outcome) => {
                    PendingResidentMaterializationAttempt::NativeFiber(outcome)
                }
                crate::process_kernel::RunningResidentFiberMultiCallSettlement::Fatal => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                        dreamvm_interp::SelectedSendFailure::Detach,
                    ))
                }
            }
        }
        PendingResidentMaterialization::MailboxAwaitStart(pending) => {
            match active_kernel.prepare_running_selected_mailbox_await_start(pending) {
                crate::process_kernel::RunningResidentMailboxAwaitStartSettlement::Send(
                    pending,
                ) => PendingResidentMaterializationAttempt::Retry(
                    PendingResidentMaterialization::Send(pending),
                ),
                crate::process_kernel::RunningResidentMailboxAwaitStartSettlement::Retry(
                    pending,
                ) => PendingResidentMaterializationAttempt::Retry(
                    PendingResidentMaterialization::MailboxAwaitStart(pending),
                ),
                crate::process_kernel::RunningResidentMailboxAwaitStartSettlement::Fatal => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                        dreamvm_interp::SelectedSendFailure::Detach,
                    ))
                }
            }
        }
        PendingResidentMaterialization::Send(_) => {
            unreachable!("selected send materialization uses its own small frame")
        }
        PendingResidentMaterialization::InetControl(pending) => {
            match active_kernel.drive_running_selected_inet_control(task, &mut heap_scope, pending)
            {
                crate::process_kernel::RunningResidentInetControlSettlement::Send(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::Send(pending),
                    )
                }
                crate::process_kernel::RunningResidentInetControlSettlement::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::InetControl(pending),
                    )
                }
                crate::process_kernel::RunningResidentInetControlSettlement::SignalFirst(
                    pending,
                ) => PendingResidentMaterializationAttempt::InetSignalFirst(pending),
                crate::process_kernel::RunningResidentInetControlSettlement::Wait => {
                    PendingResidentMaterializationAttempt::InetWaitInstalled
                }
                crate::process_kernel::RunningResidentInetControlSettlement::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                        failure,
                    ))
                }
            }
        }
        PendingResidentMaterialization::ReceiveRemoval(pending) => {
            match active_kernel.settle_running_resident_receive_removal(
                task,
                &mut heap_scope,
                pending,
            ) {
                RunningResidentMaterialization::Installed => {
                    let _ = active_kernel.complete_receive_removal_service();
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::ReceiveRemoval(pending),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    task.interp.abort_resident_receive_candidate();
                    let _ = active_kernel.complete_receive_removal_service();
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::ResidentReceiveFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::ExceptionFrom(pending) => {
            match active_kernel
                .settle_running_exception_from_sequence(&mut slot.io.port_table, pending)
            {
                crate::process_kernel::RunningResidentExceptionFromSequenceSettlement::Complete(
                    completed,
                ) => PendingResidentMaterializationAttempt::ExceptionFrom(completed),
                crate::process_kernel::RunningResidentExceptionFromSequenceSettlement::Retry(
                    pending,
                ) => PendingResidentMaterializationAttempt::Retry(
                    PendingResidentMaterialization::ExceptionFrom(pending),
                ),
            }
        }
        PendingResidentMaterialization::WritableConstruction(request) => {
            match active_kernel.settle_running_writable_construction(task, &mut heap_scope, request)
            {
                crate::process_kernel::RunningWritableConstructionSettlement::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                crate::process_kernel::RunningWritableConstructionSettlement::RetryPhaseOne(
                    request,
                ) => PendingResidentMaterializationAttempt::Retry(
                    PendingResidentMaterialization::WritableConstruction(request),
                ),
                crate::process_kernel::RunningWritableConstructionSettlement::RetryException(
                    request,
                ) => PendingResidentMaterializationAttempt::Retry(
                    PendingResidentMaterialization::WritableConstructionException(request),
                ),
                crate::process_kernel::RunningWritableConstructionSettlement::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(failure)
                }
            }
        }
        PendingResidentMaterialization::WritableConstructionException(request) => {
            match active_kernel.install_running_writable_construction_exception(
                task,
                &mut heap_scope,
                request,
            ) {
                crate::process_kernel::RunningWritableConstructionException::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                crate::process_kernel::RunningWritableConstructionException::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::WritableConstructionException(request),
                    )
                }
                crate::process_kernel::RunningWritableConstructionException::WritableFatal(
                    failure,
                ) => PendingResidentMaterializationAttempt::Fatal(
                    InterpError::WritableConstructionSettlementFailed(failure),
                ),
                crate::process_kernel::RunningWritableConstructionException::ExceptionFatal(
                    failure,
                ) => PendingResidentMaterializationAttempt::Fatal(
                    InterpError::ResidentExceptionMaterializationFailed(failure),
                ),
            }
        }
        PendingResidentMaterialization::WritableInitialization(request) => {
            match active_kernel.install_running_writable_initialization(
                task,
                &mut heap_scope,
                request,
            ) {
                crate::process_kernel::RunningWritableInitialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                crate::process_kernel::RunningWritableInitialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::WritableInitialization(request),
                    )
                }
                crate::process_kernel::RunningWritableInitialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(failure)
                }
            }
        }
        PendingResidentMaterialization::StatelessBif(request) => {
            match active_kernel.install_running_resident_stateless_bif(
                task,
                &mut heap_scope,
                &slot.env.bifs.bif_table,
                request,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(request) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::StatelessBif(request),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::DistSpawn(pending) => {
            match active_kernel.install_running_selected_dist_spawn(task, &mut heap_scope, pending)
            {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::DistSpawn(pending),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
                    )
                }
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Scheduler {
    fn settle_active_beam_completion(
        &mut self,
        completion: (Option<RunResult>, PostBeamSlotEffect),
    ) -> RunResult {
        let (result, post_effect) = completion;
        match post_effect {
            PostBeamSlotEffect::None => {}
            PostBeamSlotEffect::ApplyResult { pid, result } => {
                self.route_transient_apply_result(&pid, result);
            }
            PostBeamSlotEffect::ApplyException {
                pid,
                class,
                reason,
                stacktrace,
                caught_reason,
                log_if_undelivered,
                emulator_report,
            } => {
                let delivered = self.route_transient_apply_exception(
                    &pid,
                    class,
                    reason,
                    stacktrace,
                    caught_reason.clone(),
                );
                if !delivered && log_if_undelivered {
                    if let Some(report) = emulator_report {
                        self.emit_selected_uncaught_error_report(report);
                    }
                }
            }
            PostBeamSlotEffect::Autoload { .. } => {
                unreachable!("an owner-exit completion cannot retain an autoload request")
            }
            PostBeamSlotEffect::FiberEvalStart { .. } => {
                unreachable!("an owner-exit completion cannot retain a Fiber Eval start")
            }
            PostBeamSlotEffect::FiberResolverStart { .. } => {
                unreachable!("an owner-exit completion cannot retain a Fiber resolver start")
            }
        }
        if let Some(reason) = self.io.pending_node_termination.take() {
            return RunResult::NodeTerminated(reason);
        }
        result.expect("a non-node active completion retains its scheduler result")
    }
}

impl BeamSlotDriver<'_> {
    /// Apply one completed autoload to the exact Task and Process leased for
    /// this slot before interpreter dispatch resumes.
    fn apply_autoload_completion(
        &mut self,
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        task: &mut Task<LatencyPolicy>,
        pid: &DreamPid,
    ) {
        assert_eq!(active.process().pid, *pid);
        let completion = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_completion(pid);
        let Some((module, completion)) = completion else {
            return;
        };
        match completion {
            crate::autoload::AutoloadCompletion::Loaded => {
                dreamvm_interp::trace_autoload_exit(module.atom().as_str(), "ok");
                task.interp.failed_autoload = None;
            }
            crate::autoload::AutoloadCompletion::NoFile => {
                dreamvm_interp::trace_autoload_exit(module.atom().as_str(), "nofile");
                task.interp.failed_autoload = Some(module);
            }
            crate::autoload::AutoloadCompletion::Failed(detail) => {
                dreamvm_interp::trace_autoload_exit(module.atom().as_str(), "error");
                dreamvm_interp::trace_autoload_error(module.atom().as_str(), &detail);
                task.interp.failed_autoload = Some(module);
            }
        }
    }

    fn hibernate_park(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        task: &mut Task<LatencyPolicy>,
        #[cfg(feature = "term-heap-kernel-migration")]
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        continuation: HibernateContinuation,
    ) -> RunResult {
        let pid = active.process().pid.clone();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let live_x = continuation.live_x();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            task.interp.assert_hibernate_handoff(continuation);
            assert!(
                live_x <= task.interp.x_regs.len(),
                "hibernate live X-register prefix exceeds the allocated bank"
            );
            task.interp.ip = continuation.resume_ip();
            for x in task.interp.x_regs.iter_mut().skip(live_x) {
                *x = Term::nil();
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        task.interp.prepare_hibernate_collection(continuation);
        if !active.process().inbox.message_is_empty() || active.process().has_pending_signals() {
            active.process_mut().status = ProcessStatus::Runnable;
            return RunResult::Yielded(pid);
        }

        let plan = RootCountPlan::hibernate(active.process(), &task.interp, continuation);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let hook = ForceCloseResourceDropHook;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let stats = active
            .with_hibernate_root_inventory(task, continuation, plan, |heap, inventory| {
                heap.hibernate_roots(inventory.rootset_mut(), Some(&hook))
            })
            .expect("an active interpreter task has no native execution owner");
        #[cfg(feature = "term-heap-kernel-migration")]
        let stats = {
            let commit = active
                .with_hibernate_root_inventory(task, continuation, plan, |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let commit = heap_scope.collect_with_region_root_inventory(
                        term_lease,
                        dreamvm_term::RegionSetCollectionKind::Hibernate,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots, post_collection) =
                                inventory.into_process_region_collection_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                roots,
                                post_collection,
                            ))
                        },
                    );
                    drop(retained_zero_roots);
                    commit
                })
                .expect("an active interpreter task has no native execution owner")
                .expect("the exact hibernate inventory must collect");
            if commit.retirement_incident {
                panic!("hibernate collection retired a contained destructor panic");
            }
            commit.stats
        };
        self.env.vm_registries.gc_accounting.record(&stats);
        let hibernate_reductions = stats.hibernate_reduction_cost();
        if hibernate_reductions > 0 {
            let scaled = (hibernate_reductions as u64)
                .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR as u64)
                / LatencyPolicy::COST_MULTIPLIER_DENOMINATOR as u64;
            active.process_mut().reductions = active.process().reductions.saturating_add(scaled);
            self.env
                .vm_registries
                .runtime_metrics
                .add_reductions(scaled);
        }
        active.process_mut().status = ProcessStatus::Waiting;
        RunResult::Waiting(pid)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn drain_slot_local_message_wakeups(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        #[cfg(feature = "term-heap-kernel-migration")]
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        wakeups: &mut Vec<dreamvm_interp::Wake>,
    ) -> usize {
        let mut woken = 0usize;
        for wake in wakeups.drain(..) {
            let kind = active
                .resident_execution_kind(&wake.pid)
                .expect("slot-local wake retains exact resident identity");
            match kind {
                Some(crate::resident_store::ResidentExecutionKind::Beam) => {
                    let eligible = active
                        .with_process(&wake.pid, |process| {
                            wake.preflipped.is_some() || process.wake_eligible()
                        })
                        .unwrap_or(false);
                    if eligible {
                        active.with_rescheduled_process_mut(&wake.pid, |process| {
                            process.status = ProcessStatus::Runnable;
                        });
                        woken = woken.saturating_add(1);
                    }
                }
                Some(crate::resident_store::ResidentExecutionKind::Fiber) => {
                    active.with_resident_ops(
                        #[cfg(feature = "term-heap-kernel-migration")]
                        heap_scope,
                        |residents| {
                            residents.publish_pending_trap(&wake.pid);
                        },
                    );
                }
                Some(
                    crate::resident_store::ResidentExecutionKind::RustHost
                    | crate::resident_store::ResidentExecutionKind::Taskless,
                ) => {
                    // A message can complete owner-served introspection or
                    // other lifecycle work for a resident with no BEAM lane.
                    // Retain the nomination until the active lease settles;
                    // the post-slot owner drain exact-leases and services it
                    // off-lane.
                    active.with_resident_ops(
                        #[cfg(feature = "term-heap-kernel-migration")]
                        heap_scope,
                        |residents| {
                            residents.queue_wakeup(wake.pid.clone());
                        },
                    );
                }
                Some(crate::resident_store::ResidentExecutionKind::PendingSpawn) | None => {}
            }
        }
        woken
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn drain_slot_local_signal_wakeups(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        #[cfg(feature = "term-heap-kernel-migration")]
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        wakeups: &mut Vec<DreamPid>,
    ) -> bool {
        let mut woke_beam = false;
        for pid in wakeups.drain(..) {
            let kind = active
                .resident_execution_kind(&pid)
                .expect("slot-local signal wake retains exact resident identity");
            match kind {
                Some(crate::resident_store::ResidentExecutionKind::Beam) => {
                    let status = active.with_process(&pid, |process| process.status.clone());
                    match status {
                        Some(ProcessStatus::TrapWaiting) => {
                            let owner_service = active
                                .with_process(&pid, |process| {
                                    process.has_pending_trap_interrupt_exit()
                                        || process.has_pending_process_liveness_barrier()
                                })
                                .unwrap_or(false);
                            active.with_resident_ops(
                                #[cfg(feature = "term-heap-kernel-migration")]
                                heap_scope,
                                |residents| {
                                    residents.publish_pending_trap(&pid);
                                    // A fatal or direct exit must also reach the
                                    // post-slot owner drain. That drain runs only
                                    // after the current BEAM lease settles, so it
                                    // can cancel the parked code operation through
                                    // the exact resident terminal path before a
                                    // ready completion becomes visible.
                                    if owner_service {
                                        residents.queue_wakeup(pid.clone());
                                    }
                                },
                            );
                        }
                        Some(ProcessStatus::Hibernated) => {
                            let owner_service = active
                                .with_process(&pid, |process| {
                                    process.has_pending_process_liveness_barrier()
                                })
                                .unwrap_or(false);
                            if owner_service {
                                active.with_resident_ops(
                                    #[cfg(feature = "term-heap-kernel-migration")]
                                    heap_scope,
                                    |residents| {
                                        residents.queue_wakeup(pid.clone());
                                    },
                                );
                            }
                        }
                        Some(ProcessStatus::Suspended) => {
                            // Suspension withholds ordinary BEAM dispatch, not
                            // owner-served signals or system tasks. Preserve
                            // this nomination until the current lease settles;
                            // the post-slot owner drain exact-leases the held
                            // peer and services it without entering a run lane.
                            active.with_resident_ops(
                                #[cfg(feature = "term-heap-kernel-migration")]
                                heap_scope,
                                |residents| {
                                    residents.queue_wakeup(pid.clone());
                                },
                            );
                        }
                        Some(_) => {
                            active.with_rescheduled_process_mut(&pid, |process| {
                                if process.wake_eligible()
                                    || process.status == ProcessStatus::Runnable
                                {
                                    process.status = ProcessStatus::Runnable;
                                }
                            });
                            woke_beam = true;
                        }
                        None => {}
                    }
                }
                Some(crate::resident_store::ResidentExecutionKind::Fiber) => {
                    active.with_resident_ops(
                        #[cfg(feature = "term-heap-kernel-migration")]
                        heap_scope,
                        |residents| {
                            residents.publish_pending_trap(&pid);
                        },
                    );
                }
                Some(
                    crate::resident_store::ResidentExecutionKind::RustHost
                    | crate::resident_store::ResidentExecutionKind::Taskless,
                ) => {
                    // Lifecycle-only residents never enter BEAM lanes. Retain
                    // the signal nomination on the Store owner until the
                    // active BEAM lease has settled; the post-slot owner drain
                    // then exact-leases and serves this resident off-lane.
                    active.with_resident_ops(
                        #[cfg(feature = "term-heap-kernel-migration")]
                        heap_scope,
                        |residents| {
                            residents.queue_wakeup(pid.clone());
                        },
                    );
                }
                Some(crate::resident_store::ResidentExecutionKind::PendingSpawn) | None => {}
            }
        }
        woke_beam
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn profile_scheduler_busy_edge(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
    ) {
        if *self.sched_profile_active
            || !dreamvm_bif_erlang::trace::system_profile_is_active_on(&self.env.vm_registries)
        {
            return;
        }
        let no_scheds = self
            .env
            .active_scheduler_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let scheduler_id = self.id.get();
        active.with_resident_ops(|residents| {
            dreamvm_bif_erlang::system_profile::emit_scheduler(
                &self.env.vm_registries,
                residents,
                scheduler_id,
                "active",
                no_scheds,
            );
        });
        *self.sched_profile_active = true;
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn close_owned_ports(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
    ) {
        let normal = Term::atom_indexed(
            self.env
                .atom_table
                .intern("normal")
                .expect("atom table cap"),
        );
        self.close_owned_ports_with_reason(active, pid, &normal);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn close_owned_ports_with_reason(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
        reason: &Term,
    ) {
        let term_pid = pid.clone();
        self.env.migration_override.remove(&term_pid);
        self.env.inet_monitor_registry.remove_watcher(&term_pid);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if let Ok(closed_ports) = self
                .io
                .port_table
                .close_ports_for_owner(&term_pid, &handle, reason)
            {
                for (port, _) in closed_ports {
                    let _ = active.services().unregister_port(&port);
                }
            }
            dreamvm_bif_inet::close_owned_sockets_for_owner_with_reason(
                &self.env.tcp_registry,
                &self.env.inet_monitor_registry,
                &term_pid,
                &handle,
                reason,
            );
            dreamvm_bif_inet::close_owned_udp_for_owner_with_reason(
                &self.env.udp_registry,
                &self.env.inet_monitor_registry,
                &term_pid,
                &handle,
                reason,
            );
        }
        self.env.prim_socket_registry.close_owned_by(&term_pid);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn close_owned_ports(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
    ) -> Result<(), dreamvm_port::PortIdentityError> {
        let normal = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
        self.close_owned_ports_with_reason(active, pid, &normal)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn close_owned_ports_with_reason(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
        reason: &OwnedTerm,
    ) -> Result<(), dreamvm_port::PortIdentityError> {
        let term_pid = pid.clone();
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| dreamvm_port::PortIdentityError::Storage)?;
        let committed = self
            .io
            .port_table
            .prepare_close_ports_for_owner(&term_pid)?
            .commit_contained(reason);
        let (closed_ports, mut incident) = committed.into_parts();
        self.env.migration_override.remove(&term_pid);
        self.env.inet_monitor_registry.remove_watcher(&term_pid);
        for closed in closed_ports {
            let (port, _owner, port_data) = closed.into_parts();
            let unregistered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = active.services().unregister_port(&port);
            }));
            if let Err(next) = unregistered {
                if incident.is_none() {
                    incident = Some(next);
                } else {
                    crate::host_attachment::retire_panic_contained(next);
                }
            }
            let retired =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port_data)));
            if let Err(next) = retired {
                if incident.is_none() {
                    incident = Some(next);
                } else {
                    crate::host_attachment::retire_panic_contained(next);
                }
            }
        }
        dreamvm_bif_inet::close_owned_sockets_for_owner_with_owned_reason(
            &self.env.tcp_registry,
            &self.env.inet_monitor_registry,
            &term_pid,
            &handle,
            reason,
        );
        dreamvm_bif_inet::close_owned_udp_for_owner_with_owned_reason(
            &self.env.udp_registry,
            &self.env.inet_monitor_registry,
            &term_pid,
            &handle,
            reason,
        );
        self.env.prim_socket_registry.close_owned_by(&term_pid);
        if let Some(incident) = incident {
            std::panic::resume_unwind(incident);
        }
        Ok(())
    }

    /// Retire selected owner resources without recoverable collection-capacity
    /// refusal after VM halt.
    ///
    /// No BEAM process will run after `HaltCalled`, so monitor DOWN publication
    /// is suppressed. The port table instead removes one exact owner at a time
    /// and hands each displaced owner to the normal service/data retirement
    /// tail before the halted resident is physically removed.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn shutdown_close_owned_ports(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
    ) {
        let term_pid = pid.clone();
        let incident = self
            .io
            .port_table
            .shutdown_close_ports_for_owner(&term_pid, |closed| {
                let (port, _owner, port_data) = closed.into_parts();
                let _ = active.services().unregister_port(&port);
                drop(port_data);
            })
            .expect("the active halt owner remains in the local identity domain");
        if let Some(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
        }
        self.env.migration_override.remove(&term_pid);
        self.env.inet_monitor_registry.remove_watcher(&term_pid);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let normal = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
            dreamvm_bif_inet::close_owned_sockets_for_owner_with_owned_reason(
                &self.env.tcp_registry,
                &self.env.inet_monitor_registry,
                &term_pid,
                &handle,
                &normal,
            );
            dreamvm_bif_inet::close_owned_udp_for_owner_with_owned_reason(
                &self.env.udp_registry,
                &self.env.inet_monitor_registry,
                &term_pid,
                &handle,
                &normal,
            );
        }
        self.env.prim_socket_registry.close_owned_by(&term_pid);
    }

    /// Retire selected ETS tables without heir publication after global halt.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn shutdown_retire_owned_ets_tables(&self, pid: &DreamPid) {
        let incident = self
            .env
            .resident_ets_registry
            .shutdown_owner_without_heir(pid, drop);
        if let Some(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn cleanup_owned_ets_tables(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
    ) {
        let hook = dreamvm_ets::EtsOwnerExitHook::new(pid.clone());
        let transfers = self
            .env
            .ets_registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .handle_owner_exit(&hook.owner);
        for (heir_pid, msg) in transfers {
            if heir_pid.local_parts(active.identity_domain()).is_none() {
                continue;
            }
            let delivered = active.with_resident_ops(|residents| residents.send(&heir_pid, msg));
            if delivered
                && active
                    .with_process(&heir_pid, dreamvm_process::Process::wake_eligible)
                    .unwrap_or(false)
            {
                active.with_rescheduled_process_mut(&heir_pid, |process| {
                    process.status = ProcessStatus::Runnable;
                });
            }
        }
    }

    fn cleanup_owned_resources(&mut self, pid: &DreamPid) {
        self.env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .discard_waiter(pid);
        self.env
            .code_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancel_caller(pid);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_application_controller_exit_policy(
        &self,
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        exited_pid: &DreamPid,
        reason_term: &Term,
    ) -> Option<Term> {
        if active
            .services()
            .name_of_pid(exited_pid)
            .is_some_and(|name| name.atom().as_str() == "application_controller")
        {
            let clean = matches!(
                reason_term.view(),
                ReprView::Atom(atom)
                    if matches!(atom.atom().as_str(), "normal" | "shutdown")
            );
            if !clean {
                return Some(reason_term.clone());
            }
        }
        None
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn apply_application_controller_exit_policy(
        &self,
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        exited_pid: &DreamPid,
        reason: &OwnedTerm,
    ) -> Option<OwnedTerm> {
        if active
            .services()
            .name_of_pid(exited_pid)
            .is_some_and(|name| name.atom().as_str() == "application_controller")
        {
            let clean = reason
                .as_portable_atom()
                .is_some_and(|atom| matches!(atom.as_str(), "normal" | "shutdown"));
            if !clean {
                return Some(reason.clone());
            }
        }
        None
    }

    /// Build one exact pending-work overflow reason under the running owner.
    ///
    /// A failure installs the reusable resident `system_limit` exception and
    /// leaves ordinary interpreter unwind to terminate the process. No partial
    /// overflow tuple becomes externally visible.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn build_pending_work_overflow_reason(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        task: &mut Task<LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        reason_atom: erly_symbols::Atom,
        limit: i64,
    ) -> Option<OwnedTerm> {
        let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
            let name = builder.atom(reason_atom)?;
            let limit = builder.small(limit)?;
            let reason = builder.tuple(&[name, limit])?;
            builder.select_result(reason)
        });
        let reason = match plan {
            Ok(plan) => active.build_running_owned_terminal(task, heap_scope, plan),
            Err(_) => Err(crate::process_kernel::RunningOwnedTermBuildFailure::BuildPlan),
        };
        match reason {
            Ok(reason) => Some(reason),
            Err(_) => {
                active.install_running_resident_transaction_failure(task, heap_scope);
                None
            }
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn emit_exit_trace(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
        reason: Term,
    ) {
        use dreamvm_bif_erlang::trace::{emit_exit_event, process_trace_pair};
        use dreamvm_trace::flags::TRACE_PROCS;
        let previous = dreamvm_bif_erlang::snapshot_current_vm();
        dreamvm_bif_erlang::set_current_vm(Arc::clone(&self.env.vm_registries));
        dreamvm_resources::blocking_pool::set_current(Arc::clone(
            &self.env.vm_registries.blocking_pool,
        ));
        active.with_resident_ops(|residents| {
            let (flags, tracer) = process_trace_pair(residents, pid);
            if flags & TRACE_PROCS != 0
                && let Some(tracer) = tracer
            {
                emit_exit_event(residents, pid, &tracer, reason);
            }
        });
        dreamvm_bif_erlang::restore_current_vm(previous);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn flush_port_monitor_downs(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
    ) {
        let downs = self.io.port_table.take_monitor_downs();
        if downs.is_empty() {
            return;
        }
        let local_node = active.services().local_node().clone();
        for down in downs {
            let observer = down.observer.clone();
            let msg = helpers::build_port_monitor_down_msg(down, &local_node, &self.env.atom_table);
            active.with_resident_ops(|residents| residents.send(&observer, msg));
            if active
                .with_process(&observer, dreamvm_process::Process::wake_eligible)
                .unwrap_or(false)
            {
                active.with_rescheduled_process_mut(&observer, |process| {
                    process.status = ProcessStatus::Runnable;
                });
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn flush_port_monitor_downs(
        &mut self,
        _active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
    ) {
        // The guarded selected DOWN source remains in PortTable until the
        // active lease is restored. The next scheduler-loop entry consumes it
        // through the off-slot destination inventory before any process can
        // execute another BEAM instruction.
    }

    fn unpark_if_pending_inbox(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
    ) -> bool {
        let has_work = active
            .with_process(pid, |process| {
                process.inbox.has_unscanned_message() || process.has_pending_signals()
            })
            .unwrap_or(false);
        if has_work {
            active.with_rescheduled_process_mut(pid, |process| {
                process.status = ProcessStatus::Runnable;
            });
        }
        has_work
    }

    fn schedule_timer_wake(&self, timeout_ms: u64) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let notify = Arc::clone(&self.io.sched_inbox_notify);
        handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(timeout_ms)).await;
            notify.notify_one();
        });
    }

    fn finish_pending_fiber_bootstrap(
        &mut self,
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
    ) {
        if let Some(key) = pid.local_parts(active.identity_domain()) {
            self.pending_fiber_bootstraps.remove(&key);
        }
    }

    fn fmt_pid(
        &self,
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        pid: &DreamPid,
    ) -> String {
        match active.services().name_of_pid(pid) {
            Some(name) => format!("{pid:?}:{}", name.atom().as_str()),
            None => format!("{pid:?}"),
        }
    }

    fn request_global_halt(&self, code: i32, kind: crate::environment::HaltKind) -> bool {
        self.env.request_global_halt(code, kind)
    }

    fn unregister_module(&mut self, module: &AtomIndex) {
        self.env.modules.remove(module);
    }
}

/// Declare the safe collector's current running-process roots.
///
/// This reads typed fields and immutable exact-count contracts only. It does
/// not open native-owner authority or call a mutable continuation visitor. A GC
/// start trace can deliver a message to the collecting process between this
/// prediction and collection, so callers refresh the plan after such a runtime
/// mutation.
#[cfg(not(feature = "unsafe-arena"))]
fn plan_running_gc_roots(
    process: &Process,
    task: &Task<LatencyPolicy>,
    x_root_extent: usize,
    y_gc_extent: usize,
) -> RootCountPlan {
    RootCountPlan::running(process, &task.interp, x_root_extent, y_gc_extent)
}

/// RAII guard that clears all VM-global thread-local registries on drop.
///
/// Created once by `install_vm_globals` and held alive across the entire
/// outer scheduler loop (`run` / `run_entry`), so the per-slot
/// `run_one_slot` no longer pays the set+clear
/// cycle for every registry on each process slot.
struct VmGlobalGuard;

impl Drop for VmGlobalGuard {
    fn drop(&mut self) {
        dreamvm_node_substrate::clear_current_native_callback_handle();
        dreamvm_resources::blocking_pool::clear_current();
        async_bif::clear_current_vm_state();
        native_message_inbox::clear_current_inbox();
        dreamvm_bif_inet::clear_current_udp_registry();
        dreamvm_bif_inet::clear_current_tcp_registry();
        dreamvm_bif_inet::clear_current_monitor_registry();
        dreamvm_bif_inet::clear_current_prim_socket_registry();
        dreamvm_bif_erlang::clear_current_vm();
        dreamvm_timer::clear_virtual_clock();
        resource_registry::clear_current_registry();
        socket_delivery::clear_current_registry();
    }
}

/// One unwind-safe process attribution around scheduler-owned work which runs
/// outside the interpreter dispatcher.
///
/// The ordinary dispatcher installs these two thread-local process identities
/// around `Dispatcher::run`. A resident yielding continuation resumes before
/// that dispatcher boundary, but it is still executing on the same withdrawn
/// process slot and may finish by admitting a bounded native trap. Keep that
/// resume under the same attribution contract without retaining either
/// identity in the continuation.
#[cfg(feature = "term-heap-kernel-migration")]
struct ProcessSlotAttributionGuard<'slot> {
    async_bif_vm_state: &'slot async_bif::AsyncBifVmState,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'slot> ProcessSlotAttributionGuard<'slot> {
    fn install(async_bif_vm_state: &'slot async_bif::AsyncBifVmState, pid: DreamPid) -> Self {
        debug_assert!(
            async_bif::owning_pid_attribution().is_none(),
            "a resident continuation starts outside another attributed process slot"
        );
        async_bif::set_slot_pid_only(async_bif_vm_state, pid.clone());
        let guard = Self { async_bif_vm_state };
        resource_registry::set_current_process(pid);
        guard
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for ProcessSlotAttributionGuard<'_> {
    fn drop(&mut self) {
        resource_registry::clear_current_process();
        async_bif::clear_slot_pid_only(self.async_bif_vm_state);
    }
}

impl Scheduler {
    /// Retry the oldest queued OTP system-profile event before another BEAM
    /// dispatch. A refusal leaves the immutable source at the FIFO front; a
    /// committed message is removed exactly once. Receiver lookup occurs here,
    /// matching OTP's system-message dispatcher rather than the edge producer.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn drain_selected_profile_events(&mut self) -> bool {
        use dreamvm_bif_erlang::vm_registries::SelectedSystemProfileTarget;

        loop {
            let port_edge = self.io.port_table.selected_port_profile_front();
            let port_first = match (self.pending_profile_events.front(), port_edge.as_ref()) {
                (None, None) => break,
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (Some(local), Some(port)) => port.sequence < local.sequence,
            };
            let event = if port_first {
                let edge = port_edge.expect("one selected port profile front was observed");
                dreamvm_bif_erlang::system_profile::SelectedProfileEvent {
                    kind: dreamvm_bif_erlang::system_profile::SelectedProfileKind::RunnablePort {
                        port: edge.port,
                        active: edge.active,
                    },
                    sequence: edge.sequence,
                    timestamp: edge.timestamp,
                }
            } else {
                self.pending_profile_events
                    .front()
                    .cloned()
                    .expect("one selected slot profile front was observed")
            };
            if !self
                .env
                .vm_registries
                .selected_system_profile_may_deliver(event.sequence)
            {
                return false;
            }
            let Some(receiver) = event.receiver(&self.env.vm_registries) else {
                if port_first {
                    self.io.port_table.selected_port_profile_pop();
                } else {
                    self.pending_profile_events.pop();
                }
                self.env
                    .vm_registries
                    .commit_selected_system_profile_delivery(event.sequence);
                continue;
            };
            match receiver {
                SelectedSystemProfileTarget::Process(pid) => {
                    let plan = match event.destination_plan() {
                        Ok(plan) => plan,
                        Err(
                            dreamvm_term::RegionSetTermBuildRejection::Allocation
                            | dreamvm_term::RegionSetTermBuildRejection::Capacity,
                        ) => return false,
                        Err(error) => panic!("valid profile event build failed: {error:?}"),
                    };
                    match self
                        .kernel
                        .publish_selected_message_build_plan(&pid, plan, true)
                    {
                        Ok(Some(_)) | Ok(None) => {}
                        Err(_) => return false,
                    }
                }
                SelectedSystemProfileTarget::Port(port) => {
                    let bytes = match event.port_etf_bytes() {
                        Ok(bytes) => bytes,
                        Err(_) => return false,
                    };
                    let mut payloads = Vec::new();
                    if payloads.try_reserve_exact(1).is_err() {
                        return false;
                    }
                    payloads.push((port, bytes));
                    let batch = match self.io.port_table.prepare_selected_trace_port_batch(payloads)
                    {
                        Ok(batch) => batch,
                        Err(_) => return false,
                    };
                    batch.commit(&mut self.io.port_table);
                }
            }
            if port_first {
                self.io.port_table.selected_port_profile_pop();
            } else {
                self.pending_profile_events.pop();
            }
            self.env
                .vm_registries
                .commit_selected_system_profile_delivery(event.sequence);
        }
        true
    }

    /// Observe one slot's process-capacity epoch and fan out any release on
    /// every return or unwind edge.
    pub(super) fn process_capacity_release_wake_guard(&self) -> ProcessCapacityReleaseWakeGuard {
        ProcessCapacityReleaseWakeGuard {
            directory: self.kernel.state().pid_directory_handle(),
            observed_epoch: self.kernel.state().process_capacity_epoch(),
            notified_epoch: Arc::clone(&self.process_capacity_notified_epoch),
            notifies: Arc::clone(&self.process_capacity_notifies),
        }
    }

    /// Publish the current process-capacity epoch to every scheduler waiter.
    pub(super) fn notify_process_capacity_epoch(&self) {
        fan_out_process_capacity_epoch(
            self.kernel.state().process_capacity_epoch(),
            &self.process_capacity_notified_epoch,
            &self.process_capacity_notifies,
        );
    }

    fn split_beam_slot_driver(&mut self) -> (&mut crate::ProcessKernel, BeamSlotDriver<'_>) {
        let Self {
            kernel,
            env,
            native_resource_domain: _,
            _native_resource_scheduler: _,
            slot_context_cache,
            runtime_helper_pid: _,
            boot_parent_pid: _,
            io,
            crashdump: _,
            code_service,
            code_operations: _,
            id,
            logical_slot_clock: _,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            wakeups_scratch,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            signal_wakeups_scratch,
            deleted_modules_scratch,
            sched_profile_active,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_profile_events,
            #[cfg(debug_assertions)]
                wedge_detections: _,
            #[cfg(feature = "test-observability")]
            gc_root_observation,
            #[cfg(feature = "test-observability")]
            work_observation,
            #[cfg(feature = "test-observability")]
            authority_observation,
            #[cfg(feature = "test-observability")]
                trap_result_observation: _,
            msacc_acc,
            msacc_cycle_start: _,
            async_bif_vm_state,
            pending_fiber_bootstraps,
            drive_ledger: _,
            _identity_runtime_owner: _,
            on_load_terminal_effects: _,
            process_capacity_notifies: _,
            process_capacity_notified_epoch: _,
        } = self;
        (
            kernel,
            BeamSlotDriver {
                env,
                slot_context_cache,
                io,
                code_service,
                id: *id,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                wakeups_scratch,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                signal_wakeups_scratch,
                deleted_modules_scratch,
                sched_profile_active,
                #[cfg(feature = "term-heap-kernel-migration")]
                pending_profile_events,
                #[cfg(feature = "test-observability")]
                gc_root_observation,
                #[cfg(feature = "test-observability")]
                work_observation,
                #[cfg(feature = "test-observability")]
                authority_observation,
                msacc_acc,
                async_bif_vm_state,
                pending_fiber_bootstraps,
            },
        )
    }

    /// `system_profile(_, [scheduler])` idle edge: this scheduler thread found
    /// its run queue drained and is about to park. Emit
    /// `{profile, scheduler, Id, inactive, NoScheds, Ts}` and drop this scheduler
    /// from the active count at the busy-to-idle transition (OTP `sched_waiting`,
    /// `erl_process.c:2941`). Gated on the per-scheduler flag alone (not the
    /// profiler), so an enable/disable cycle mid-active cannot strand a phantom
    /// count: the decrement always pairs with the earlier increment. When no
    /// profiler is attached `emit_scheduler` self-suppresses the message.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn profile_scheduler_idle_edge(
        kernel: &mut crate::process_kernel::ProcessKernel,
        env: &crate::Environment,
        scheduler_id: u32,
        active_flag: &mut bool,
    ) {
        if !*active_flag {
            return;
        }
        let no_scheds = env
            .active_scheduler_count
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_sub(1);
        kernel.with_resident_ops(|residents| {
            dreamvm_bif_erlang::system_profile::emit_scheduler(
                &env.vm_registries,
                residents,
                scheduler_id,
                "inactive",
                no_scheds,
            );
        });
        *active_flag = false;
    }

    /// True if `pid` is the currently-registered `system_profile` target.
    ///
    /// OTP's system-profile messages are enqueued to a global system-message
    /// queue and delivered by the dedicated `sys_msg_dispatcher` thread, which
    /// resolves the receiver at delivery (`receiver = erts_get_system_profile()`)
    /// and drops any message whose `from` -- the profiled process
    /// (`p->common.id`) -- equals that receiver
    /// (`erts/emulator/beam/erl_trace.c:2769`, `goto drop_sys_msg`). The upshot:
    /// a process that registered itself as the profiler never receives
    /// `runnable_procs` messages about its own runnable<->non-runnable
    /// transitions. DREAM emits inline from the schedule boundary, so the
    /// runnable_procs sites consult this to reproduce that drop and keep the
    /// delivered message set matching OTP (a self-message would otherwise loop
    /// the profiler's own wakes back into its mailbox).
    ///
    /// Only reached on the profiler-attached path (`runnable_procs_active()`
    /// gates first with a single relaxed atomic load), so the common no-profiler
    /// hot path never pays this `RwLock` read. Free of `&self` so it composes
    /// with the disjoint field borrows the schedule-in/out hooks rely on.
    ///
    /// Scheduler-activity messages are unaffected: OTP enqueues those with
    /// `from = NIL` (`erl_trace.c:1990`), which never equals a pid receiver, so
    /// they are never self-dropped.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn is_system_profiler(pid: &DreamPid, vm: &dreamvm_bif_erlang::VmRegistries) -> bool {
        dreamvm_bif_erlang::trace::system_profile_target_on(vm)
            .is_some_and(|(profiler, _)| &profiler == pid)
    }

    /// Resolve one captured emulator-log destination against current residents.
    ///
    /// The `system_logger` flag holds one of three values -- the atom `logger`
    /// (the boot value, meaning "whatever process is registered as `logger`"),
    /// the atom `undefined` (drop the event), or the pid that claimed the role,
    /// in practice `logger_proxy`. `None` means the event has nowhere to go and
    /// is dropped, which is a real state: `logger_proxy` parks the flag on
    /// `undefined` while in drop mode and after an overload kill, precisely so
    /// the emulator stops producing load it cannot absorb.
    ///
    /// A stored pid that is no longer alive resets the flag to `logger` and
    /// falls back to the registered `logger` process, mirroring the recovery in
    /// OTP's dispatcher (`erl_trace.c` `SYS_MSG_TYPE_ERRLGR`: "Bad logger
    /// process, send to kernel 'logger' process"). Without that reset a crashed
    /// proxy would silence every later emulator report.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resolve_system_logger_destination(&mut self, flag: &Term) -> Option<DreamPid> {
        let atom_table = &self.env.atom_table;
        let system_flags = &self.env.vm_registries.system_flags;
        self.kernel.with_resident_ops(|residents| {
            let registered_logger = |residents: &ResidentOps<'_>| -> Option<DreamPid> {
                let logger = atom_table.intern("logger").ok()?;
                match residents.whereis_name(&logger)? {
                    dreamvm_process::RegName::Pid(pid) => Some(pid),
                    // The emulator enqueues into a mailbox; a port registered
                    // under this name is not a system-logger destination.
                    dreamvm_process::RegName::Port(_) => None,
                }
            };
            match flag.view() {
                ReprView::Pid(pid) if residents.is_alive_observed(pid) => Some(pid.clone()),
                ReprView::Pid(_) => {
                    system_flags.swap_system_logger(&Term::atom(
                        erly_symbols::Atom::from_utf8(b"logger").expect("static atom"),
                    ));
                    registered_logger(residents)
                }
                ReprView::Atom(a) if a.atom().as_str() == "logger" => registered_logger(residents),
                // `undefined`, or anything `system_flag` could not have stored.
                _ => None,
            }
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn resolve_selected_system_logger_destination(
        &mut self,
        destination: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
    ) -> Option<DreamPid> {
        let atom_table = &self.env.atom_table;
        let system_flags = &self.env.vm_registries.system_flags;
        self.kernel.with_resident_ops(|residents| {
            let registered_logger = |residents: &ResidentOps<'_>| -> Option<DreamPid> {
                let logger = atom_table.intern("logger").ok()?;
                match residents.whereis_name(&logger)? {
                    dreamvm_process::RegName::Pid(pid) => Some(pid),
                    dreamvm_process::RegName::Port(_) => None,
                }
            };
            match destination {
                dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Pid(pid)
                    if residents.is_alive_observed(&pid) =>
                {
                    Some(pid)
                }
                dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Pid(_) => {
                    system_flags.swap_system_logger_destination(
                        dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Registered,
                    );
                    registered_logger(residents)
                }
                dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Registered => {
                    registered_logger(residents)
                }
                dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Disabled => None,
            }
        })
    }

    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    fn resolve_system_logger(&mut self) -> Option<DreamPid> {
        let flag = self.env.vm_registries.system_flags.system_logger();
        self.resolve_system_logger_destination(&flag)
    }

    /// Emit the emulator-level uncaught-error log event for a dying process.
    ///
    /// Mirrors C BEAM's `beam_common.c::terminate_proc`: when a process dies
    /// with an uncaught *error*-class exception (the `EXF_LOG` flag), the
    /// emulator logs `"Error in process ~p with exit value:~n~p~n"` with args
    /// `[Pid, Reason]` -- or the `on node ~p` variant with `[Pid, Node, Reason]`
    /// once distribution is up (`erts_is_alive`).
    ///
    /// The emulator builds the log event ITSELF and enqueues it straight into
    /// the system logger's mailbox; it calls no Erlang logging API. That is what
    /// makes an emulator event distinguishable from an `error_logger` report,
    /// and `logger_proxy` exists to make the distinction: it receives
    ///
    /// ```text
    /// {log, error, Format, Args,
    ///  #{error_logger => #{emulator => true, tag => error},
    ///    gl => GroupLeader, pid => Pid, time => MicrosSinceEpoch}}
    /// ```
    ///
    /// and re-emits it through `logger:log/4`, so the handler sees the DYING
    /// process in `pid` and its group leader in `gl`. Routing the report through
    /// `error_logger:error_msg/2` on a freshly spawned process instead would
    /// name that helper process in the metadata and stamp it with
    /// `report_cb => fun error_logger:_/_`, which is not an emulator event.
    ///
    /// OTP source: `utils.c::do_send_logger_message` builds the 5-tuple and the
    /// metadata map; `erl_trace.c::erts_queue_error_logger_message` enqueues it
    /// to `erts_get_system_logger()`.
    ///
    /// A no-op when no system logger is reachable (the bare-VM unit-test path
    /// without a kernel boot, or a proxy parked on `undefined`): there is
    /// nowhere to route to, matching OTP's `drop_sys_msg`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn emit_uncaught_error_report(
        &mut self,
        report: PendingEmulatorErrorReport,
        reason_term: &Term,
    ) {
        let atom =
            |name: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(name).expect("static atom"));

        let Some(target) = self.resolve_system_logger_destination(&report.system_logger) else {
            return;
        };

        // These identities were detached while the exact resident lease was
        // still live. The resident is already retired by the time this report
        // is emitted, so a postmortem lookup would necessarily lose it.
        let pid_term = Term::from(report.source);
        let gl_term = Term::from(report.group_leader);

        // The node-qualified format is not cosmetic: OTP switches on
        // `erts_is_alive`, so a distributed node's report names the node the
        // process died on. `remote_emulator` in `logger_proxy_SUITE` crosses
        // exactly that boundary.
        let alive = self
            .env
            .vm_registries
            .is_alive
            .load(std::sync::atomic::Ordering::Relaxed);
        let (format, args_vec) = if alive {
            let node = Term::atom(match pid_term.view() {
                ReprView::Pid(p) => p.node_atom(),
                _ => erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("static atom"),
            });
            (
                "Error in process ~p on node ~p with exit value:~n~p~n",
                vec![pid_term.clone(), node, reason_term.clone()],
            )
        } else {
            (
                "Error in process ~p with exit value:~n~p~n",
                vec![pid_term.clone(), reason_term.clone()],
            )
        };
        let format_term = format
            .bytes()
            .rev()
            .fold(Term::nil(), |tail, b| Term::cons(Term::int(b as i64), tail));
        let args_list = args_vec
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, arg| Term::cons(arg, tail));

        // `time` is microseconds since the Unix epoch, the unit `logger`'s
        // formatters expect (`ERTS_MONOTONIC_TO_USEC(erts_os_system_time())`).
        let meta = Term::map_from_pairs(vec![
            (
                atom(b"error_logger"),
                Term::map_from_pairs(vec![
                    (atom(b"emulator"), atom(b"true")),
                    (atom(b"tag"), atom(b"error")),
                ]),
            ),
            (atom(b"gl"), gl_term),
            (atom(b"pid"), pid_term),
            (
                atom(b"time"),
                Term::int(dreamvm_bif_erlang::os_system_time_us()),
            ),
        ]);

        let message = Term::tuple(vec![
            atom(b"log"),
            atom(b"error"),
            format_term,
            args_list,
            meta,
        ]);
        self.kernel
            .with_resident_ops(|residents| residents.deliver_routed(&target, message));
    }

    /// Publish one allocation-complete selected emulator report after physical
    /// owner close. Destination resolution is the only remaining observation;
    /// message construction and the exact reason role were sealed pre-close.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn emit_selected_uncaught_error_report(&mut self, report: PendingEmulatorErrorReport) {
        let PendingEmulatorErrorReport {
            system_logger,
            recipe,
        } = report;
        let Some(target) = self.resolve_selected_system_logger_destination(system_logger) else {
            return;
        };
        let (owned, plan) = recipe.into_parts();
        let _ = self
            .kernel
            .publish_selected_message_owned_build_plan(&target, plan, owned, true);
    }

    /// Compile portable ETF arguments into canonical owners for one direct
    /// selected entry. No process word or heap scope crosses this boundary.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn prepare_selected_direct_entry(
        &self,
        function: AtomIndex,
        args: &[erly_etf::Term],
    ) -> Result<EntryPoint, DirectSpawnError> {
        use dreamvm_etf::{SelectedEtfTermBuildLimits, SelectedEtfTermBuildRecipe};

        // A direct entry may carry a large proper list. Count every list cell
        // and element while keeping a finite admission bound; the reduction
        // oracle passes lists with 200,000 elements through this boundary.
        const LIMITS: SelectedEtfTermBuildLimits =
            SelectedEtfTermBuildLimits::new(1_048_576, 32 * 1024 * 1024);

        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(args.len())
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let atom_table = self.kernel.state().arc_atom_table();
        for argument in args {
            let recipe = SelectedEtfTermBuildRecipe::from_structurally_validated(
                argument,
                self.kernel.state().identity_domain(),
                LIMITS,
            )
            .map_err(|_| DirectSpawnError::SystemLimit)?;
            let plan = recipe
                .prepare_plan()
                .map_err(|_| DirectSpawnError::SystemLimit)?;
            let (argument, retirement_incident) =
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.kernel.state().term_domain_lease(),
                    Vec::new(),
                    plan,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                )
                .map_err(|_| DirectSpawnError::SystemLimit)?;
            if retirement_incident {
                return Err(DirectSpawnError::SystemLimit);
            }
            arguments.push(argument);
        }
        Ok(EntryPoint {
            function,
            args: arguments,
        })
    }

    /// Spawn a new process that will execute `entry` against `module`.
    ///
    /// The process and BEAM task are joined in `ResidentStore` and enqueued on
    /// its run lanes. Priority is read from `opts.flags.priority`
    /// so the caller has a single consistent place to express scheduling intent.
    ///
    /// Returns the VM-domain PID of the new process.
    ///
    /// This infallible surface is an owned migration bridge for established
    /// runtime call sites whose MFA and capacity are invariants. New callers
    /// should use [`Self::try_spawn`] and handle [`DirectSpawnError`]. The
    /// bridge is not the final C3 direct-admission API.
    ///
    /// # Panics
    ///
    /// Panics when direct entry resolution or capacity preparation fails.
    pub fn spawn(&mut self, module: DreamModule, entry: EntryPoint, opts: SpawnOpts) -> DreamPid {
        self.try_spawn(module, entry, opts)
            .unwrap_or_else(|error| panic!("direct BEAM spawn failed: {error}"))
    }

    /// Publish the boot driver from an exact code-server activation owner.
    ///
    /// The activated generation is retained unchanged by the new Task; no
    /// portable module is reconstructed or activated a second time.
    pub(crate) fn spawn_activated_boot_driver(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
    ) -> DreamPid {
        let preparation =
            BootDriverPreparation::snapshot(&self.env.atom_table, &self.kernel.services);
        let scheduler_count = self.scheduler_count() as usize;
        let mut reserved = Self::reserve_direct_beam_process(
            &mut self.kernel,
            &self.env.migration_override,
            scheduler_count,
            module,
            entry,
            SpawnOpts::default(),
        )
        .unwrap_or_else(|error| panic!("direct BEAM spawn failed: {error}"));
        reserved.prepare_boot_driver(preparation);
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::BeforePublication,
            Some(reserved.process.pid()),
        ) {
            panic!("direct BEAM spawn failed: system limit");
        }
        reserved
            .publish(&mut self.kernel)
            .expect("boot driver admission stays capacity-complete")
    }

    /// Prepare and publish one ordinary direct BEAM child.
    ///
    /// The entry arity and module function are resolved before Store capacity,
    /// `+P`, pid minting, or shared publication. Every later typed reservation
    /// is retained by a move-only private candidate until the no-error tail.
    ///
    /// # Errors
    ///
    /// Returns [`DirectSpawnError`] without publishing a pid when the entry is
    /// invalid or exact admission capacity cannot be retained.
    pub fn try_spawn(
        &mut self,
        module: DreamModule,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> Result<DreamPid, DirectSpawnError> {
        self.try_spawn_module_arc(Arc::new(module), entry, opts)
    }

    /// Bind one explicit direct-spawn module to this scheduler's VM.
    ///
    /// The portable owner never enters a task. Both runtime configurations
    /// return the same exact activated generation owner before process or pid
    /// admission starts.
    fn activate_direct_execution_owner(
        &mut self,
        module: Arc<DreamModule>,
    ) -> Result<Arc<ActivatedExecutionModule>, DirectSpawnError> {
        self.activate_portable_module(module)
            .map_err(|_| DirectSpawnError::SystemLimit)
    }

    /// Spawn a new process against an already-`Arc`'d module.
    ///
    /// The shared body of [`Self::spawn`]: a caller holding `Arc<DreamModule>`
    /// (a cross-module spawn resolved from `env.modules`, or the file-device
    /// get_until applier) reuses the instruction stream rather than deep-copying
    /// it. [`Self::spawn`] is the by-value entry that wraps once and delegates.
    ///
    /// An embedder that keeps its own module store, such as `dreamvm::Vm`,
    /// spawns through this entry so starting a process does not copy every
    /// instruction of the entry module.
    ///
    /// This infallible surface is an owned migration bridge over
    /// [`Self::try_spawn_module_arc`]. It remains while association-specific
    /// runtime callers migrate to the typed API; it is not the final C3 shape.
    ///
    /// # Panics
    ///
    /// Panics when direct entry resolution or capacity preparation fails.
    pub fn spawn_module_arc(
        &mut self,
        module: Arc<DreamModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> DreamPid {
        self.try_spawn_module_arc(module, entry, opts)
            .unwrap_or_else(|error| panic!("direct BEAM spawn failed: {error}"))
    }

    /// Spawn from an exact code-server activation owner.
    ///
    /// This is the holder-correct entry for code lookup and boot/runtime
    /// callers that already possess the published activated generation.
    /// Portable `DreamModule` activation remains confined to the direct
    /// embedder bridge.
    ///
    /// # Errors
    ///
    /// Returns [`DirectSpawnError`] before publication when entry resolution
    /// or an exact process-capacity reservation fails.
    pub fn try_spawn_activated_module(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> Result<DreamPid, DirectSpawnError> {
        let scheduler_count = self.scheduler_count() as usize;
        let reserved = Self::reserve_direct_beam_process(
            &mut self.kernel,
            &self.env.migration_override,
            scheduler_count,
            module,
            entry,
            opts,
        )?;
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::BeforePublication,
            Some(reserved.process.pid()),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }
        reserved.publish(&mut self.kernel)
    }

    /// Prepare and publish the VM-private on-load coordinator as one task.
    ///
    /// The terminal destination and coordinator phase are installed while the
    /// reserved task is still private. Publication then exposes a complete
    /// task and its first run-lane token together, so no postpublication idle
    /// task lookup is needed or permitted.
    pub(crate) fn try_spawn_activated_on_load_coordinator(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
        target_module: erly_symbols::Atom,
        destination: crate::task::OnLoadCoordinatorDestination,
        recover_failed: bool,
    ) -> Result<DreamPid, (DirectSpawnError, crate::task::OnLoadCoordinatorDestination)> {
        let scheduler_count = self.scheduler_count() as usize;
        let mut reserved = match Self::reserve_direct_beam_process(
            &mut self.kernel,
            &self.env.migration_override,
            scheduler_count,
            module,
            entry,
            SpawnOpts::default(),
        ) {
            Ok(reserved) => reserved,
            Err(error) => return Err((error, destination)),
        };
        assert!(
            reserved
                .task
                .on_load_destination
                .replace(destination)
                .is_none(),
            "a private coordinator task has one terminal destination"
        );
        if recover_failed {
            reserved
                .task
                .interp
                .install_failed_on_load_coordinator(target_module);
        } else {
            reserved
                .task
                .interp
                .install_on_load_coordinator(target_module);
        }
        Ok(reserved
            .publish(&mut self.kernel)
            .expect("reserved coordinator publication stays capacity-complete"))
    }

    /// Spawn from an exact activated owner when admission is an invariant.
    ///
    /// New fallible callers should use [`Self::try_spawn_activated_module`].
    /// This bridge exists for direct runtime and test drivers whose entry and
    /// capacity are fixed by their enclosing harness.
    ///
    /// # Panics
    ///
    /// Panics when direct entry resolution or capacity preparation fails.
    pub fn spawn_activated_module(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> DreamPid {
        self.try_spawn_activated_module(module, entry, opts)
            .unwrap_or_else(|error| panic!("activated BEAM spawn failed: {error}"))
    }

    /// Fallible shared-module form of [`Self::try_spawn`].
    ///
    /// # Errors
    ///
    /// Returns [`DirectSpawnError`] before externally visible admission when
    /// the entry is invalid or any exact typed capacity reservation fails.
    pub fn try_spawn_module_arc(
        &mut self,
        module: Arc<DreamModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> Result<DreamPid, DirectSpawnError> {
        let module = self.activate_direct_execution_owner(module)?;
        let scheduler_count = self.scheduler_count() as usize;
        let reserved = Self::reserve_direct_beam_process(
            &mut self.kernel,
            &self.env.migration_override,
            scheduler_count,
            module,
            entry,
            opts,
        )?;
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::BeforePublication,
            Some(reserved.process.pid()),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }
        reserved.publish(&mut self.kernel)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn spawn_beam_fiber_entry(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> DreamPid {
        let scheduler_count = self.scheduler_count() as usize;
        let mut reserved = Self::reserve_direct_beam_process(
            &mut self.kernel,
            &self.env.migration_override,
            scheduler_count,
            module,
            entry,
            opts,
        )
        .expect("fiber direct admission retains scheduler capacity");
        reserved.prepare_fiber();
        reserved
            .publish(&mut self.kernel)
            .expect("fiber direct admission publishes its retained seat")
    }

    /// Admit one selected hidden fiber entry without constructing a legacy
    /// `Term` argument vector.
    ///
    /// The private process and placement seat are retained first. Its exact
    /// fresh heap scope then creates the interpreter nil bank and installs the
    /// one immediate deposit token into `X[0]`; only the complete Task and
    /// process publish together.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn spawn_selected_beam_fiber_entry(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        function: AtomIndex,
        token: i64,
        opts: SpawnOpts,
    ) -> DreamPid {
        let scheduler_count = self.scheduler_count() as usize;
        let mut reserved = match Self::reserve_selected_beam_fiber_process(
            &mut self.kernel,
            &self.env.migration_override,
            scheduler_count,
            module,
            function,
            token,
            opts,
        ) {
            Ok(reserved) => reserved,
            Err(error) => {
                let retired = dreamvm_fiber::take_pending_fiber(token);
                debug_assert!(
                    retired.is_some(),
                    "rejected startup retains its deposited fiber"
                );
                panic!("fiber direct admission retains scheduler capacity: {error:?}");
            }
        };
        reserved.prepare_fiber();
        match reserved.publish(&mut self.kernel) {
            Ok(pid) => pid,
            Err(error) => {
                let retired = dreamvm_fiber::take_pending_fiber(token);
                debug_assert!(
                    retired.is_some(),
                    "failed publication retains its deposited fiber"
                );
                panic!("fiber direct admission publishes its retained seat: {error:?}");
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn reserve_selected_beam_fiber_process<'placement>(
        kernel: &mut crate::ProcessKernel,
        placement_directory: &'placement dreamvm_resources::cross_sched::MigrationOverride,
        scheduler_count: usize,
        module: Arc<ActivatedExecutionModule>,
        function: AtomIndex,
        token: i64,
        opts: SpawnOpts,
    ) -> Result<ReservedBeamProcess<'placement>, DirectSpawnError> {
        const ARITY: u32 = 1;
        if !module.belongs_to_vm(kernel.state().identity_domain()) {
            return Err(DirectSpawnError::ForeignModule {
                module: module.module().module_name().clone(),
            });
        }
        let portable = module.module();
        let module_name =
            module
                .atom(portable.name)
                .cloned()
                .ok_or_else(|| DirectSpawnError::ForeignModule {
                    module: portable.module_name().clone(),
                })?;
        let entry_ip = portable
            .resolve_function(function.atom(), ARITY)
            .ok_or_else(|| DirectSpawnError::UndefinedFunction {
                module: module_name,
                function: function.clone(),
                arity: ARITY,
            })?;

        let identity_domain = kernel.state().identity_domain().clone();
        let admission_home = kernel.state().cross_sched_home();
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(DirectAdmissionFailpoint::BeforeProcessReservation, None) {
            return Err(DirectSpawnError::SystemLimit);
        }
        let mut process = kernel
            .reserve_direct_process(opts)
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let pid = process.pid().clone();
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::AfterProcessReservation,
            Some(&pid),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }

        let placement = if let Some(home) = admission_home
            && crate::scheduler_set::home_index(&pid, &identity_domain, scheduler_count)
                != Some(home)
        {
            Some(
                placement_directory
                    .prepare_fresh_set(&pid, home)
                    .map_err(direct_placement_reservation_error)?,
            )
        } else {
            None
        };
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::AfterPlacementReservation,
            Some(&pid),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }

        let interp = process
            .with_selected_fiber_bootstrap_term_scope(|scope| {
                ProcessImpl::<LatencyPolicy>::new_selected_fiber_bootstrap_in_term_scope(
                    pid.clone(),
                    scope,
                    token,
                )
            })
            .map_err(|_| DirectSpawnError::SystemLimit)?
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let mut interp = interp;
        interp.ip = entry_ip;
        Ok(ReservedBeamProcess {
            process,
            placement,
            task: Task::new(pid, interp, module),
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn reserve_direct_beam_process<'placement>(
        kernel: &mut crate::ProcessKernel,
        placement_directory: &'placement dreamvm_resources::cross_sched::MigrationOverride,
        scheduler_count: usize,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> Result<ReservedBeamProcess<'placement>, DirectSpawnError> {
        let EntryPoint { function, args } = entry;
        let arity = u32::try_from(args.len())
            .map_err(|_| DirectSpawnError::ArityOverflow { arity: args.len() })?;
        if !module.belongs_to_vm(kernel.state().identity_domain()) {
            return Err(DirectSpawnError::ForeignModule {
                module: module.module().module_name().clone(),
            });
        }
        let portable = module.module();
        let module_name =
            module
                .atom(portable.name)
                .cloned()
                .ok_or_else(|| DirectSpawnError::ForeignModule {
                    module: portable.module_name().clone(),
                })?;
        let entry_ip = portable
            .resolve_function(function.atom(), arity)
            .ok_or_else(|| DirectSpawnError::UndefinedFunction {
                module: module_name,
                function: function.clone(),
                arity,
            })?;

        let identity_domain = kernel.state().identity_domain().clone();
        let admission_home = kernel.state().cross_sched_home();
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(DirectAdmissionFailpoint::BeforeProcessReservation, None) {
            return Err(DirectSpawnError::SystemLimit);
        }

        let process = kernel
            .reserve_direct_process(opts)
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let pid = process.pid().clone();
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::AfterProcessReservation,
            Some(&pid),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }

        let placement = if let Some(home) = admission_home
            && crate::scheduler_set::home_index(&pid, &identity_domain, scheduler_count)
                != Some(home)
        {
            Some(
                placement_directory
                    .prepare_fresh_set(&pid, home)
                    .map_err(direct_placement_reservation_error)?,
            )
        } else {
            None
        };
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::AfterPlacementReservation,
            Some(&pid),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }

        // All typed preparation is complete. Interpreter graph allocation uses
        // the runtime's allocator-abort policy and introduces no recoverable
        // failure after admission.
        let mut interp = ProcessImpl::<LatencyPolicy>::new(pid.clone());
        interp.set_args(&args);
        interp.ip = entry_ip;
        let task = Task::new(pid.clone(), interp, module);
        Ok(ReservedBeamProcess {
            process,
            placement,
            task,
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn reserve_direct_beam_process<'placement>(
        kernel: &mut crate::ProcessKernel,
        placement_directory: &'placement dreamvm_resources::cross_sched::MigrationOverride,
        scheduler_count: usize,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> Result<ReservedBeamProcess<'placement>, DirectSpawnError> {
        use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as ImportFailure;

        let EntryPoint { function, args } = entry;
        let argument_count = args.len();
        let arity = u32::try_from(argument_count).map_err(|_| DirectSpawnError::ArityOverflow {
            arity: argument_count,
        })?;
        if !module.belongs_to_vm(kernel.state().identity_domain()) {
            return Err(DirectSpawnError::ForeignModule {
                module: module.module().module_name().clone(),
            });
        }
        let portable = module.module();
        let module_name =
            module
                .atom(portable.name)
                .cloned()
                .ok_or_else(|| DirectSpawnError::ForeignModule {
                    module: portable.module_name().clone(),
                })?;
        let entry_ip = portable
            .resolve_function(function.atom(), arity)
            .ok_or_else(|| DirectSpawnError::UndefinedFunction {
                module: module_name,
                function: function.clone(),
                arity,
            })?;

        let identity_domain = kernel.state().identity_domain().clone();
        let admission_home = kernel.state().cross_sched_home();
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(DirectAdmissionFailpoint::BeforeProcessReservation, None) {
            return Err(DirectSpawnError::SystemLimit);
        }

        let mut process = kernel
            .reserve_direct_process(opts)
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let pid = process.pid().clone();
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::AfterProcessReservation,
            Some(&pid),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }

        let placement = if let Some(home) = admission_home
            && crate::scheduler_set::home_index(&pid, &identity_domain, scheduler_count)
                != Some(home)
        {
            Some(
                placement_directory
                    .prepare_fresh_set(&pid, home)
                    .map_err(direct_placement_reservation_error)?,
            )
        } else {
            None
        };
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::AfterPlacementReservation,
            Some(&pid),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }

        let mut interp = process
            .with_initial_term_scope(|scope| {
                ProcessImpl::<LatencyPolicy>::prepare_selected_spawn_in_term_scope(
                    pid.clone(),
                    &scope,
                    argument_count,
                )
            })
            .ok_or(DirectSpawnError::SystemLimit)?;
        let mut arguments = Some(args);
        if argument_count != 0 {
            let atom_table = kernel.state().arc_atom_table();
            let lease = kernel.state().term_domain_lease();
            let import = process.with_selected_direct_entry_term_scope(|mut scope, roots| {
                interp
                    .with_selected_spawn_argument_slots(argument_count, |outputs| {
                        let prepared = scope.prepare_guarded_owned_term_import_batch_install(
                            lease,
                            &mut arguments,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            outputs,
                            |admission| {
                                let admitted = roots.admit(admission);
                                debug_assert!(admitted.is_empty());
                                Ok::<_, core::convert::Infallible>(
                                    dreamvm_gc::Rootset::with_capacity(0),
                                )
                            },
                        );
                        let installer = match prepared {
                            Ok(installer) => installer,
                            Err(
                                ImportFailure::Inventory(_)
                                | ImportFailure::RootScratchAllocationFailure,
                            ) => return SelectedFreshChildImport::Retry,
                            Err(
                                ImportFailure::TermDomain(_)
                                | ImportFailure::OwnedTerm(_)
                                | ImportFailure::OutputArity { .. },
                            ) => return SelectedFreshChildImport::Fatal,
                        };
                        match installer.install_import_batch() {
                            Ok(commit) if !commit.retirement_incident => {
                                SelectedFreshChildImport::Installed
                            }
                            Ok(_) | Err(_) => SelectedFreshChildImport::Fatal,
                        }
                    })
                    .expect("a validated BEAM arity fits the reserved X bank")
            });
            match import {
                Ok(SelectedFreshChildImport::Installed) => {}
                Ok(SelectedFreshChildImport::Retry)
                | Ok(SelectedFreshChildImport::Fatal)
                | Err(_) => return Err(DirectSpawnError::SystemLimit),
            }
        }
        debug_assert!(arguments.as_ref().is_none_or(Vec::is_empty));
        interp.ip = entry_ip;
        let task = Task::new(pid.clone(), interp, module);
        Ok(ReservedBeamProcess {
            process,
            placement,
            task,
        })
    }

    /// Admit one private selected Fiber Eval child from canonical argument
    /// owners, then publish it only after every fallible import step completes.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn spawn_selected_fiber_eval_runner(
        &mut self,
        request: crate::task::PreparedResidentFiberEval,
    ) -> SelectedFiberEvalAdmission {
        match self.spawn_selected_fiber_eval_runner_after_join(request, (), |_, _, ()| {}) {
            SelectedFiberEvalJoinedAdmission::Ready(pid) => SelectedFiberEvalAdmission::Ready(pid),
            SelectedFiberEvalJoinedAdmission::Retry(request, ()) => {
                SelectedFiberEvalAdmission::Retry(request)
            }
            SelectedFiberEvalJoinedAdmission::Unavailable(request, ()) => {
                SelectedFiberEvalAdmission::Unavailable(request)
            }
            SelectedFiberEvalJoinedAdmission::Fatal(()) => SelectedFiberEvalAdmission::Fatal,
        }
    }

    /// Prepare one selected Fiber Eval child and join caller authority at the
    /// allocation-complete edge immediately before process visibility.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn spawn_selected_fiber_eval_runner_after_join<P>(
        &mut self,
        request: crate::task::PreparedResidentFiberEval,
        payload: P,
        join: impl FnOnce(&mut crate::io::SchedulerIo, &DreamPid, P),
    ) -> SelectedFiberEvalJoinedAdmission<P> {
        use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as ImportFailure;

        let crate::task::PreparedResidentFiberEval {
            module,
            function,
            deadline_ms,
            arguments,
        } = request;
        let argument_count = arguments.len();
        let Ok(arity) = u32::try_from(argument_count) else {
            return SelectedFiberEvalJoinedAdmission::Unavailable(
                crate::task::PreparedResidentFiberEval {
                    module,
                    function,
                    deadline_ms,
                    arguments,
                },
                payload,
            );
        };
        let module_idx = AtomIndex::pack(module.clone(), 0, 0);
        let function_idx = AtomIndex::pack(function.clone(), 0, 0);
        let activated = if let Some((module, _entry_ip)) =
            self.env
                .native_entry(module_idx.atom(), function_idx.atom(), arity)
        {
            module
        } else {
            let Some(module_owner) = self.acquire_current_dispatch_module(&module_idx) else {
                return SelectedFiberEvalJoinedAdmission::Unavailable(
                    crate::task::PreparedResidentFiberEval {
                        module,
                        function,
                        deadline_ms,
                        arguments,
                    },
                    payload,
                );
            };
            if module_owner
                .module()
                .resolve_function(function_idx.atom(), arity)
                .is_none()
            {
                return SelectedFiberEvalJoinedAdmission::Unavailable(
                    crate::task::PreparedResidentFiberEval {
                        module,
                        function,
                        deadline_ms,
                        arguments,
                    },
                    payload,
                );
            }
            module_owner
        };
        if !activated.belongs_to_vm(self.kernel.state().identity_domain()) {
            drop(arguments);
            return SelectedFiberEvalJoinedAdmission::Fatal(payload);
        }
        let Some(entry_ip) = activated
            .module()
            .resolve_function(function_idx.atom(), arity)
        else {
            return SelectedFiberEvalJoinedAdmission::Unavailable(
                crate::task::PreparedResidentFiberEval {
                    module,
                    function,
                    deadline_ms,
                    arguments,
                },
                payload,
            );
        };

        let identity_domain = self.kernel.state().identity_domain().clone();
        let admission_home = self.kernel.state().cross_sched_home();
        let mut process = match self.kernel.reserve_direct_process(SpawnOpts::default()) {
            Ok(process) => process,
            Err(_) => {
                return SelectedFiberEvalJoinedAdmission::Retry(
                    crate::task::PreparedResidentFiberEval {
                        module,
                        function,
                        deadline_ms,
                        arguments,
                    },
                    payload,
                );
            }
        };
        let pid = process.pid().clone();
        let placement = if let Some(home) = admission_home
            && crate::scheduler_set::home_index(
                &pid,
                &identity_domain,
                self.scheduler_count() as usize,
            ) != Some(home)
        {
            match self.env.migration_override.prepare_fresh_set(&pid, home) {
                Ok(placement) => Some(placement),
                Err(_) => {
                    return SelectedFiberEvalJoinedAdmission::Retry(
                        crate::task::PreparedResidentFiberEval {
                            module,
                            function,
                            deadline_ms,
                            arguments,
                        },
                        payload,
                    );
                }
            }
        } else {
            None
        };

        let mut interp = process.with_initial_term_scope(|scope| {
            ProcessImpl::<LatencyPolicy>::new_in_term_scope(pid.clone(), scope)
        });
        let mut arguments = Some(arguments);
        if argument_count != 0 {
            let atom_table = self.kernel.state().arc_atom_table();
            let lease = self.kernel.state().term_domain_lease();
            let import = process.with_selected_fiber_eval_term_scope(|mut scope, roots| {
                interp
                    .with_selected_fiber_eval_argument_slots(argument_count, |outputs| {
                        let prepared = scope.prepare_guarded_owned_term_import_batch_install(
                            lease,
                            &mut arguments,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            outputs,
                            |admission| {
                                let admitted = roots.admit(admission);
                                debug_assert!(admitted.is_empty());
                                Ok::<_, core::convert::Infallible>(
                                    dreamvm_gc::Rootset::with_capacity(0),
                                )
                            },
                        );
                        let installer = match prepared {
                            Ok(installer) => installer,
                            Err(
                                ImportFailure::Inventory(_)
                                | ImportFailure::RootScratchAllocationFailure,
                            ) => return SelectedFreshChildImport::Retry,
                            Err(
                                ImportFailure::TermDomain(_)
                                | ImportFailure::OwnedTerm(_)
                                | ImportFailure::OutputArity { .. },
                            ) => return SelectedFreshChildImport::Fatal,
                        };
                        match installer.install_import_batch() {
                            Ok(commit) if !commit.retirement_incident => {
                                SelectedFreshChildImport::Installed
                            }
                            Ok(_) | Err(_) => SelectedFreshChildImport::Fatal,
                        }
                    })
                    .expect("a validated BEAM arity fits the resident X bank")
            });
            match import {
                Ok(SelectedFreshChildImport::Installed) => {}
                Ok(SelectedFreshChildImport::Retry) => {
                    return SelectedFiberEvalJoinedAdmission::Retry(
                        crate::task::PreparedResidentFiberEval {
                            module,
                            function,
                            deadline_ms,
                            arguments: arguments
                                .take()
                                .expect("a retryable child import retains every argument"),
                        },
                        payload,
                    );
                }
                Ok(SelectedFreshChildImport::Fatal) | Err(_) => {
                    return SelectedFiberEvalJoinedAdmission::Fatal(payload);
                }
            }
        }
        debug_assert!(arguments.as_ref().is_none_or(Vec::is_empty));
        interp.ip = entry_ip;
        let reserved = ReservedBeamProcess {
            process,
            placement,
            task: Task::new(pid.clone(), interp, activated),
        };
        let io = &mut self.io;
        match reserved.publish_after_join(&mut self.kernel, payload, |pid, payload| {
            join(io, pid, payload);
        }) {
            Ok(pid) => SelectedFiberEvalJoinedAdmission::Ready(pid),
            Err((_error, payload)) => SelectedFiberEvalJoinedAdmission::Fatal(payload),
        }
    }

    /// Admit one private selected Fiber resolver child from its canonical name.
    ///
    /// The retained send or call payload never enters the child. It crosses the
    /// postlease gate as a canonical owner and stays in the one-shot result
    /// route until `whereis_name/1` returns an exact pid.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn spawn_selected_fiber_resolver_runner(
        &mut self,
        request: crate::task::PreparedResidentFiberResolver,
    ) -> SelectedFiberResolverAdmission {
        use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as ImportFailure;

        let crate::task::PreparedResidentFiberResolver {
            module,
            name,
            operation,
        } = request;
        let function = erly_symbols::Atom::known("whereis_name");
        let module_idx = AtomIndex::pack(module.clone(), 0, 0);
        let function_idx = AtomIndex::pack(function, 0, 0);
        let activated = if let Some((module, _entry_ip)) =
            self.env
                .native_entry(module_idx.atom(), function_idx.atom(), 1)
        {
            module
        } else {
            let Some(module_owner) = self.acquire_current_dispatch_module(&module_idx) else {
                drop(name);
                return SelectedFiberResolverAdmission::Unavailable(operation);
            };
            if module_owner
                .module()
                .resolve_function(function_idx.atom(), 1)
                .is_none()
            {
                drop(name);
                return SelectedFiberResolverAdmission::Unavailable(operation);
            }
            module_owner
        };
        if !activated.belongs_to_vm(self.kernel.state().identity_domain()) {
            drop((name, operation));
            return SelectedFiberResolverAdmission::Fatal;
        }
        let Some(entry_ip) = activated.module().resolve_function(function_idx.atom(), 1) else {
            drop(name);
            return SelectedFiberResolverAdmission::Unavailable(operation);
        };

        let mut arguments = Vec::new();
        if arguments.try_reserve_exact(1).is_err() || arguments.capacity() != 1 {
            return SelectedFiberResolverAdmission::Retry(
                crate::task::PreparedResidentFiberResolver {
                    module,
                    name,
                    operation,
                },
            );
        }
        arguments.push(name);

        let identity_domain = self.kernel.state().identity_domain().clone();
        let admission_home = self.kernel.state().cross_sched_home();
        let mut process = match self.kernel.reserve_direct_process(SpawnOpts::default()) {
            Ok(process) => process,
            Err(_) => {
                return SelectedFiberResolverAdmission::Retry(
                    crate::task::PreparedResidentFiberResolver {
                        module,
                        name: arguments
                            .pop()
                            .expect("a retryable resolver import retains its name"),
                        operation,
                    },
                );
            }
        };
        let pid = process.pid().clone();
        let placement = if let Some(home) = admission_home
            && crate::scheduler_set::home_index(
                &pid,
                &identity_domain,
                self.scheduler_count() as usize,
            ) != Some(home)
        {
            match self.env.migration_override.prepare_fresh_set(&pid, home) {
                Ok(placement) => Some(placement),
                Err(_) => {
                    return SelectedFiberResolverAdmission::Retry(
                        crate::task::PreparedResidentFiberResolver {
                            module,
                            name: arguments
                                .pop()
                                .expect("a retryable resolver placement retains its name"),
                            operation,
                        },
                    );
                }
            }
        } else {
            None
        };

        let mut interp = process.with_initial_term_scope(|scope| {
            ProcessImpl::<LatencyPolicy>::new_in_term_scope(pid.clone(), scope)
        });
        let mut arguments = Some(arguments);
        let atom_table = self.kernel.state().arc_atom_table();
        let lease = self.kernel.state().term_domain_lease();
        let import = process.with_selected_fiber_resolver_term_scope(|mut scope, roots| {
            interp
                .with_selected_fiber_resolver_argument_slot(|outputs| {
                    let prepared = scope.prepare_guarded_owned_term_import_batch_install(
                        lease,
                        &mut arguments,
                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                        outputs,
                        |admission| {
                            let admitted = roots.admit(admission);
                            debug_assert!(admitted.is_empty());
                            Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(
                                0,
                            ))
                        },
                    );
                    let installer = match prepared {
                        Ok(installer) => installer,
                        Err(
                            ImportFailure::Inventory(_)
                            | ImportFailure::RootScratchAllocationFailure,
                        ) => return SelectedFreshChildImport::Retry,
                        Err(
                            ImportFailure::TermDomain(_)
                            | ImportFailure::OwnedTerm(_)
                            | ImportFailure::OutputArity { .. },
                        ) => return SelectedFreshChildImport::Fatal,
                    };
                    match installer.install_import_batch() {
                        Ok(commit) if !commit.retirement_incident => {
                            SelectedFreshChildImport::Installed
                        }
                        Ok(_) | Err(_) => SelectedFreshChildImport::Fatal,
                    }
                })
                .expect("one resolver argument fits the resident X bank")
        });
        match import {
            Ok(SelectedFreshChildImport::Installed) => {}
            Ok(SelectedFreshChildImport::Retry) => {
                return SelectedFiberResolverAdmission::Retry(
                    crate::task::PreparedResidentFiberResolver {
                        module,
                        name: arguments
                            .take()
                            .and_then(|mut arguments| arguments.pop())
                            .expect("a retryable resolver import retains its name"),
                        operation,
                    },
                );
            }
            Ok(SelectedFreshChildImport::Fatal) | Err(_) => {
                return SelectedFiberResolverAdmission::Fatal;
            }
        }
        debug_assert!(arguments.as_ref().is_none_or(Vec::is_empty));
        interp.ip = entry_ip;
        let reserved = ReservedBeamProcess {
            process,
            placement,
            task: Task::new(pid.clone(), interp, activated),
        };
        match reserved.publish(&mut self.kernel) {
            Ok(runner) => SelectedFiberResolverAdmission::Ready { runner, operation },
            Err(_) => SelectedFiberResolverAdmission::Fatal,
        }
    }

    /// Drive one process for one slot.
    ///
    /// Emit the `{trace, Pid, exit, Reason}` event (if `Pid` is traced) with
    /// this scheduler's per-VM registries installed.
    ///
    /// The exit-trace emit runs in the scheduler epilogue, after the dispatch
    /// slot cleared `CURRENT_VM`. A pid tracer delivers straight to a mailbox
    /// (no VM needed), but a PORT or custom `erl_tracer` MODULE tracer is
    /// resolved through the per-VM side maps (`port_tracers` / `module_tracers`)
    /// via the thread-local -- which reads the fallback VM when nothing is
    /// installed, missing the association. Install this scheduler's VM for the
    /// emit so `route_trace_event` sees the right side maps, then restore the
    /// off-slot `None`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn emit_exit_trace(&mut self, pid: &DreamPid, reason: Term) {
        // Restore what was installed rather than clearing: `run_entry` holds an
        // outer installation for the whole entry run, and an unconditional
        // clear here would un-install it for every slot after the first process
        // exit. Every registry-driven trace decision after that point would
        // then read the empty fallback VM, which is how a session whose `send`
        // pattern is off started reporting again mid-run.
        let previous = dreamvm_bif_erlang::snapshot_current_vm();
        dreamvm_bif_erlang::set_current_vm(Arc::clone(&self.env.vm_registries));
        dreamvm_resources::blocking_pool::set_current(Arc::clone(
            &self.env.vm_registries.blocking_pool,
        ));
        maybe_emit_exit_trace(&mut self.kernel, pid, reason);
        dreamvm_bif_erlang::restore_current_vm(previous);
    }
    /// Picks the highest-priority runnable process, runs it for one
    /// scheduler slot, and returns the outcome. Returns `RunResult::Drained`
    /// if no runnable processes remain.
    ///
    /// On normal return the process is marked exited and retired from the Store.
    /// On uncaught exception the process is marked exited and the error is
    /// returned. On `WaitingForMessage` the process is parked (left in the task
    /// Store but removed from the run lanes) until a message wakes it. On
    /// interpreter fault (a framework invariant violation) this method panics --
    /// per `docs/stewardship/resilience.md`, fail-fast is the correct response
    /// to DREAM's own bugs.
    ///
    /// After each slot, `run_one` drains spawn intents and wakeups:
    /// - **Spawn intents**: processes freshly registered by `bif_spawn_3` that
    ///   carry a `SpawnIntent`. A `Task<P>` is created for each and enqueued.
    /// - **Wakeups**: PIDs of processes that received a message this slot. Each
    ///   `Waiting` process is woken by re-enqueueing it on the run queue.
    pub fn run_one(&mut self) -> RunResult {
        let result = self.run_one_slot(false);
        if matches!(
            &result,
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_)
        ) {
            self.begin_vm_shutdown();
        }
        result
    }

    /// Install all VM-global thread-local registries and return a guard that
    /// clears them on drop.
    ///
    /// Called once by the outer scheduler loops (`run`, `run_entry`) so the
    /// per-slot `run_one_slot` does not pay the
    /// registry set/clear cycle on every process slot. The test path
    /// (`run_one`) installs its own guard internally.
    fn install_vm_globals(&self) -> VmGlobalGuard {
        dreamvm_bif_erlang::set_current_vm(Arc::clone(&self.env.vm_registries));
        // Pillar-3 virtual clock: only a test-capability VM installs one, so a
        // production VM's `dreamvm_timer::now_ns()` keeps its unchanged real-clock
        // path (the thread-local stays absent).
        if self
            .env
            .vm_registries
            .virtual_clock_capable
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            dreamvm_timer::set_virtual_clock(Arc::clone(&self.env.vm_registries.virtual_clock));
        }
        socket_delivery::set_current_registry(Arc::clone(&self.env.socket_delivery_registry));
        resource_registry::set_current_registry(Arc::clone(&self.env.resource_owner_registry));
        native_message_inbox::set_current_inbox(Arc::clone(&self.env.native_message_inbox));
        dreamvm_bif_inet::set_current_udp_registry(Arc::clone(&self.env.udp_registry));
        dreamvm_bif_inet::set_current_tcp_registry(Arc::clone(&self.env.tcp_registry));
        dreamvm_bif_inet::set_current_monitor_registry(Arc::clone(&self.env.inet_monitor_registry));
        dreamvm_bif_inet::set_current_prim_socket_registry(Arc::clone(
            &self.env.prim_socket_registry,
        ));
        dreamvm_node_substrate::set_current_native_callback_handle(
            dreamvm_node_substrate::NativeCallbackHandle::new(
                self.host_op_sender(),
                Arc::clone(&self.io.native_apply_pending),
                Arc::clone(&self.env.atom_table),
                Arc::clone(&self.io.native_apply_token),
            ),
        );
        dreamvm_resources::blocking_pool::set_current(Arc::clone(
            &self.env.vm_registries.blocking_pool,
        ));
        async_bif::set_current_vm_state(Arc::clone(&self.async_bif_vm_state));
        VmGlobalGuard
    }

    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    fn finish_empty_run_queue(&mut self, process_dispatch_allowed: bool) -> Option<RunResult> {
        self.drain_spawn_intents();
        // A completed spawn-intent load can activate and front-enqueue its
        // child during this drain. In the ordinary dispatch path that means
        // the queue is no longer empty, so continue this `run_one` rather than
        // publishing a stale `Drained` snapshot to a runtime owner that may
        // park until a distant timer. An Immediate halt deliberately keeps
        // process dispatch disabled even when the drain seats a child.
        if process_dispatch_allowed && self.kernel.has_runnable_resident() {
            return None;
        }
        // A capacity release can race the slot-entry recovery attempt. Re-read
        // the shared epoch before reporting an empty queue and consume that
        // retry opportunity now. An unchanged epoch retains the exact effect
        // for the lost-wake-safe capacity wait below.
        if self.has_runnable_on_load_terminal_effect() {
            self.drive_runnable_on_load_terminal_effect();
            return None;
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        Self::profile_scheduler_idle_edge(
            &mut self.kernel,
            &self.env,
            self.id.get(),
            &mut self.sched_profile_active,
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            if self.sched_profile_active {
                let no_scheds = self
                    .env
                    .active_scheduler_count
                    .fetch_sub(1, std::sync::atomic::Ordering::Relaxed)
                    .saturating_sub(1);
                if let Some(event) = dreamvm_bif_erlang::system_profile::selected_scheduler_event(
                    &self.env.vm_registries,
                    self.id.get(),
                    false,
                    no_scheds,
                ) {
                    self.pending_profile_events.push(event);
                }
                self.sched_profile_active = false;
            }
            if !self.drain_selected_profile_events() {
                return Some(RunResult::ProfileDeliveryWait);
            }
        }
        if self.init_args().interactive_shell
            && self.io.halt_drain.is_none()
            && self
                .env
                .vm_registries
                .console_input_eof
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.request_global_halt(0, crate::environment::HaltKind::Drain);
            self.io.halt_drain = Some(crate::io::HaltDrain {
                code: 0,
                slots_left: HALT_DRAIN_SLOT_BUDGET,
            });
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Some(pid) = self.kernel.pending_resident_action_front() {
            return Some(RunResult::ResidentActionWait(pid));
        }
        self.kernel.finish_quiescence_fences();
        if self.native_resource_domain.has_pending_finalizers() {
            return None;
        }
        if let Some(drain) = self.io.halt_drain.take() {
            return Some(RunResult::HaltRequested(drain.code));
        }
        if self.has_pending_on_load_terminal_effect() {
            let epoch = self.kernel.state().process_capacity_epoch();
            debug_assert!(
                self.on_load_terminal_effects
                    .iter()
                    .all(|effect| effect.retry_after_capacity_epoch == Some(epoch))
            );
            return Some(RunResult::ProcessCapacityWait(crate::ProcessCapacityWait {
                epoch,
            }));
        }
        Some(RunResult::Drained)
    }

    #[cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]
    fn run_one_slot(&mut self, outer_drive_loop: bool) -> RunResult {
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        let _vm_global_guard = if !outer_drive_loop {
            Some(self.install_vm_globals())
        } else {
            None
        };
        self.kernel
            .claim_resident_home()
            .expect("a scheduler run entry keeps its fixed Store home");

        #[cfg(feature = "term-heap-kernel-migration")]
        // A retry restored during this external scheduler call must cross a
        // real scheduling boundary before it is polled again. Retain only its
        // PID across inner stale-lane retries; the process owns the exact
        // future and the pending index owns its publication.
        let mut selected_trap_retry_exclusions = Vec::new();

        loop {
            #[cfg(feature = "term-heap-kernel-migration")]
            if !self.drain_selected_profile_events() {
                return RunResult::ProfileDeliveryWait;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            self.io.begin_trace_delivered_ingress_pass();

            #[cfg(feature = "term-heap-kernel-migration")]
            if dreamvm_bif_erlang::trace::drain_selected_trace_session_retirements_on(
                &self.env.vm_registries,
                64,
            ) == 64
            {
                // A full batch may leave queued finalizers. Keep the idle
                // driver armed for another scheduler entry.
                self.io.socket_delivery_notify.notify_one();
            }

            // `port` monitor DOWNs queued by a port that died with its exiting
            // owner. Those are queued by the exit branches at the very END of a
            // slot, after the epilogue flush below has already run and typically
            // just before this function returns, so this entry flush is what
            // gets them out. Delivering here rather than inside the exit cleanup
            // also preserves OTP's arrival order for a process watching both the
            // owner and its port: the owner's own process DOWN (sent by
            // `exit_process`, still inside the exiting slot) lands first, then
            // the port's -- OTP terminates the port as a separate scheduled
            // activity after the owning process's signals have gone out.
            //
            // A queued DOWN must not wait for some *other* process to take a
            // slot: when the only other process is the one blocked in `receive`
            // waiting for exactly this DOWN, that never happens and it hangs.
            self.flush_port_monitor_downs();
            #[cfg(feature = "term-heap-kernel-migration")]
            self.flush_busy_port_suspends();

            // Advance this worker's clock once per logical slot so reduction
            // accounting advances at slot granularity.
            // A plain increment on this scheduler's own thread; no atomics.
            self.logical_slot_clock = self.logical_slot_clock.wrapping_add(1);

            // Microstate accounting (msacc): open / roll the per-scheduler timing
            // cycle. When enabled, the prior cycle's accumulated slot-state
            // nanoseconds (recorded across the last run_one + any park) are flushed
            // into the shared registry here, with the unaccounted remainder charged
            // to `other` from the full cycle wall span. Then a fresh cycle opens.
            // Disabled is one `Relaxed` bool load with no further work -- OTP's
            // zero-cost-when-disabled contract. The `aux` span (the pre-dispatch
            // drains) is timed from `msacc_aux_start` below.
            let msacc_on = dreamvm_bif_erlang::msacc::is_enabled_on(&self.env.vm_registries);
            let msacc_aux_start = if msacc_on {
                let now = std::time::Instant::now();
                if let Some(start) = self.msacc_cycle_start.take() {
                    let total_ns = now.duration_since(start).as_nanos() as u64;
                    let sched_id = self.id.get();
                    self.msacc_acc
                        .flush_cycle(&self.env.vm_registries, sched_id, total_ns);
                }
                self.msacc_cycle_start = Some(now);
                Some(now)
            } else {
                // Drop any half-open cycle so a re-enable starts clean rather than
                // attributing a huge `other` span across the disabled gap.
                if !msacc_on {
                    self.msacc_cycle_start = None;
                }
                None
            };

            {
                // Crashdump requests originate off-thread, but every local
                // snapshot is produced by this scheduler at an ownership-safe
                // slot boundary. Keep this lane unthrottled: fault capture has
                // a short deadline and may be the only work waking an idle VM.
                self.drain_crashdump_requests();

                // A fiber may exit while a transient resolver or eval runner is
                // still active. ResidentStore records that ownership before it
                // drops the fiber; reclaim the runner and its result route at
                // the next slot boundary.
                self.drain_fiber_apply_cancels();
                self.drain_native_resource_finalizers();
                #[cfg(feature = "term-heap-kernel-migration")]
                if let Some(completion) = self.drain_pending_selected_owner_exits() {
                    return self.settle_active_beam_completion(completion);
                }

                self.drive_runnable_on_load_terminal_effect();

                // Poll the VM-wide halt cell. If another worker published a halt
                // and this scheduler has no local halt activity, wind down too.
                //
                // Distinct from the cross-scheduler signal-inbox drain
                // (`drain_scheduler_inbox`) and from the local `pending_halt` arming in
                // the post-slot epilogue: the halt latch is VM-global state in
                // `Environment`, not a per-scheduler signal. At N=1 there is no sibling
                // publisher; the requesting scheduler has already acted on the
                // request before this poll runs again.
                //
                // The halt's kind is NOT consulted here, and deliberately so.
                // Arming the drain is what lets the halt surface at the
                // run-queue-empty gate below; the kind's effect is applied at
                // the dequeue instead (`dispatch_halted`), by withholding
                // process slots. An `erlang:halt` sibling therefore reaches the
                // empty-queue gate on its very next slot and surfaces the halt
                // at once, while an `init:stop` sibling keeps slotting through
                // its share of the shutdown walk.
                //
                // Surfacing the halt from here directly would be wrong: this
                // runs near the top of the slot, ahead of the timer, signal,
                // dist-inbox and fence drains, and a runtime owner tearing down
                // distribution drives `run_one` precisely to make that
                // machinery progress. Short-circuiting starved it and the
                // teardown failed closed.
                if self.io.halt_drain.is_none()
                    && self.io.pending_halt.is_none()
                    && let Some((code, _kind)) = self.env.halt_cell.get()
                {
                    self.io.halt_drain = Some(crate::io::HaltDrain {
                        code,
                        slots_left: HALT_DRAIN_SLOT_BUDGET,
                    });
                }

                // Fire any timers due as of now (scheduler-polled expiry, option A).
                // `expire_timers` delivers the timer message into each fired timer's
                // target mailbox: `{timeout, Ref, Msg}` for `start_timer` timers,
                // bare `Msg` for `send_after` timers, and nothing for a `receive ...
                // after` timer (`ReceiveTimeout`) -- which instead flips the target
                // Runnable and records its post-receive resume IP. All push the target
                // into pending wake nominations; `drain_resident_signal_wakeups` below
                // then transitions those targets Waiting -> Runnable before
                // Store dequeue. This runs every slot, so a timer fires on the first
                // slot at or after its deadline.
                //
                // When the run queue empties with a timer still
                // pending, `run`/`run_entry` park on `next_timer_deadline` via
                // `park_until_next_timer` and loop, so this still runs at the deadline
                // even on an otherwise-idle node. When no timer is pending but alive
                // tasks remain blocked on port I/O, `park_for_io` (notify-select, 10 ms
                // cap) wakes the scheduler as soon as the port reader delivers data.
                //
                // Empty compute slots skip the clock read entirely. The gate is the
                // timer heap, not the live-entry map: cancelled timers leave tombstones
                // in the heap, and those still need the normal expiry sweep when they
                // reach their deadline.
                if self.kernel.state().timers().has_scheduled_slots() || {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        self.kernel.has_pending_selected_timer_delivery()
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        false
                    }
                } {
                    let now = dreamvm_timer::now_ms();
                    self.kernel.expire_timers(now);
                }

                // Drain any signal wakeups that were enqueued by exit_process (e.g.
                // DOWN messages delivered when a monitored process exited last slot)
                // or by timer expiry above. This must happen before Store dequeue so
                // that processes woken by these are in the run queue before we check
                // for Drained.
                self.drain_resident_signal_wakeups();

                // Drain async socket and port messages into owner mailboxes. A
                // delivered message that targets a parked owner unparks it; this runs
                // before Store dequeue so a freshly-woken owner is on the run queue
                // before the Drained check (same contract as the wakeup drains above).
                #[cfg(feature = "term-heap-kernel-migration")]
                self.stage_selected_inet_control_quiescence();
                #[cfg(feature = "term-heap-kernel-migration")]
                self.begin_selected_inet_control_delivery_barrier();
                self.deliver_async_io_messages();
                #[cfg(feature = "term-heap-kernel-migration")]
                self.finish_selected_inet_control_delivery_barrier();
                #[cfg(feature = "term-heap-kernel-migration")]
                self.settle_selected_inet_control_quiescence();

                // Serve purge live-frame scans for tasks parked in a trapping BIF before
                // polling trap completions. Ordinary cross-process introspection still
                // runs in the target's interpreter slot.
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.serve_parked_check_process_code_requests();

                // Resume any process whose blocking-I/O BIF trap has completed: its
                // driver task pushed the result, so write it into X[0] and unpark the
                // process. Same contract as the drains above: it runs before Store dequeue
                // so a freshly-resumed process is on the run queue before the Drained
                // check. This is the resume half of the BIF trapping convention.
                //
                // Install this VM's socket-delivery registry for the trap-completion
                // poll: a connect trap that arms its socket's default `{active, true}`
                // delivery (`gen_tcp:connect` with no explicit `{active, _}`) calls
                // Registries are set once before the loop by VmGlobalGuard.
                self.enforce_fiber_pending_work_limits();
                #[cfg(feature = "term-heap-kernel-migration")]
                self.resume_completed_traps(&mut selected_trap_retry_exclusions);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                self.resume_completed_traps();

                if self
                    .env
                    .code_operation_pending
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    self.drive_code_operations();
                }

                // Drain the persistent DistInbox and apply every queued event to the
                // resident Store. Non-blocking: the inbox uses
                // Arc<Mutex<Vec>> and drain() returns immediately with an empty Vec if
                // nothing is queued. Runs before Store dequeue so events pushed by the
                // dist coordinator in the previous cycle are visible to processes woken
                // in this slot. This matches the BEAM slot-boundary semantics: messages
                // queued externally are not visible until the next slot boundary.
                // Throttle feature-specific drains (module loads, dist, host
                // ops, rust hosts, substrate queries) to every 64th slot while
                // an outer drive loop still has compute work. An empty run
                // queue always drains: an off-thread completion may be the only
                // event capable of making a parked process runnable. The
                // run_one path (tests, one-shot) also always drains.
                // For workloads that don't use distribution or NodeSubstrate
                // (ring, gen_server, most compute), these channels are always
                // empty -- try_recv costs ~6% of ring's cycles.
                // Latency for a real dist/host message is bounded to ~64 slots.
                if !outer_drive_loop
                    || self.kernel.runnable_resident_count() == 0
                    || self.logical_slot_clock.is_multiple_of(64)
                {
                    // Module preparation is off-thread. Apply its typed
                    // completions before dequeue so staging, hooks,
                    // publication, and wakeups remain scheduler-owned. The
                    // empty-channel Acquire load shares this active-work
                    // throttle with the other feature-specific drains.
                    self.drain_autoload_preparations();
                    self.drain_dist_inbox();
                    self.drain_host_ops();
                    self.drive_rust_hosts();
                    self.drain_substrate_queries();
                    self.drain_spawn_child_requests();
                }

                let inbound_signal_applied = self.drain_scheduler_inbox();

                // An inbound cross-scheduler signal is frequently the very thing
                // a process trapped on THIS scheduler is waiting for: the
                // `IntrospectReply` that answers `process_info(SiblingPid, _)`,
                // `suspend_process/1`, or `check_process_code/2`, and the
                // `{io_reply, Ref, _}` intercept a staged delivery runs. Those
                // arms fill the caller's reply slot, but the slot's
                // `resume_completed_traps` pass has already run by the time they
                // do, so the now-resolvable trap is not polled until some LATER
                // slot -- and on an otherwise-idle scheduler there is no later
                // slot to have, because the poke that carried the reply was
                // consumed waking us for this drain. The scheduler therefore
                // parks again on top of a completed trap and the caller waits out
                // the idle backstop. Measured: the whole cross-scheduler round
                // trip takes ~60 us, and `process_info` on a sibling's process
                // still cost ~2 ms because of that one missed poll.
                //
                // This is the trap-completion twin of the second
                // `drain_resident_signal_wakeups` below, and it has the same rule:
                // the poll must run after the last reply-producing drain of the
                // slot, not before it. Gated twice so the common slot pays
                // nothing: the drain must have applied something, and some trap
                // must actually be published. `has_pending_trap_candidates` is
                // the no-drain form of that check, so a scheduler with no
                // trapped process never builds the candidate list at all.
                if inbound_signal_applied && self.kernel.has_pending_trap_candidates() {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    self.resume_completed_traps(&mut selected_trap_retry_exclusions);
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    self.resume_completed_traps();
                }

                // The first wakeup drain at the top of this slot ran before the
                // inbound-event drains above
                // (`drain_dist_inbox`, `drain_host_ops`, `drain_substrate_queries`,
                // `drain_scheduler_inbox`). Those drains are Category-B producers: they
                // push a signal or mailbox message and nominate the target for
                // wakeup. The enqueue is the scheduler's job because the Store
                // owns run-lane membership. Without this second drain, a wake
                // produced by inbound dist, host, or cross-scheduler work could
                // remain staged until the next slot while Store dequeue reports
                // `Drained`, stranding the receiver until another event arrives.
                //
                // Draining again here, after every inbound producer and before
                // Store dequeue enqueues those wakeups in the same slot, so a
                // process woken by an inbound event is on the run queue before the
                // Drained check, exactly like the top-of-slot timer / async-io / trap
                // wakeups already are. With no inbound traffic this is an empty
                // `pending_wakeups` drain.
                //
                // OTP analogue: `erts_proc_notify_new_sig` enqueues the receiver onto its
                // run queue atomically with the signal append; DREAM defers the enqueue
                // to this drain, so the drain must run after the last signal-append of the
                // slot, not before it.
                self.drain_resident_signal_wakeups();
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    self.drain_pending_resident_services();
                    // A selected resident service can complete a self-introspection
                    // reply after both earlier trap polls in this slot. Settle that
                    // completion before Store dequeue, while the direct process-BIF
                    // continuation still owns the parked caller. Otherwise the same
                    // CallExtOnly can replay against its awaiting trap holder.
                    if self.kernel.has_pending_trap_candidates() {
                        self.resume_completed_traps(&mut selected_trap_retry_exclusions);
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                self.io.finish_trace_delivered_ingress_pass();

                // Store dequeue validates the lane token, resident generation,
                // and active BEAM execution together. A stale token is therefore
                // rejected at the authority boundary instead of becoming a
                // separate ghost-pid recovery path.
                // msacc: the pre-dispatch region above (timer expiry + the signal /
                // async-io / dist / host / cross-scheduler inbox drains + the wedge
                // scan) is the scheduler's `aux` bookkeeping. Record its span before
                // the dequeue; any return below (Drained / HaltRequested when the queue
                // is empty, or a dispatched slot) carries this `aux` charge into the
                // cycle flushed at the next run_one entry.
                if let Some(aux_start) = msacc_aux_start {
                    let aux_ns = aux_start.elapsed().as_nanos() as u64;
                    self.msacc_acc
                        .record(dreamvm_bif_erlang::msacc::MsaccState::Aux, aux_ns);
                }
                if let Some(reason) = self.io.pending_node_termination.take() {
                    return RunResult::NodeTerminated(reason);
                }
            }

            // `erlang:halt` withholds process slots from here on. OTP's
            // `erts_halt` flags every run queue ERTS_RUNQ_FLG_HALTING and from
            // that point "no processes will be scheduled, only ports"
            // (erl_process.c, the erts_halt header comment).
            //
            // This is narrower than "stop the VM", and the difference matters:
            // a runtime owner still drives `run_one` after the halt to finish
            // port and distribution teardown, which is OTP's ports-only phase.
            // So the slot proceeds normally through its timer, signal, dist and
            // fence drains and only the process dispatch is withheld -- the run
            // queue reads as empty, the quiescence fences settle, and the halt
            // surfaces at the gate below. Refusing the whole slot instead
            // starved that teardown and it failed closed.
            //
            // `init:stop` is unaffected: its drain is the shutdown walk, which
            // is ordinary Erlang and must keep getting slots.
            let dispatch_halted = matches!(
                self.env.halt_cell.get(),
                Some((_, crate::environment::HaltKind::Immediate))
            );

            if dispatch_halted {
                if let Some(result) = self.finish_empty_run_queue(false) {
                    return result;
                }
                continue;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            let selected_system_monitor_sender = self.host_op_sender();
            let (kernel, mut slot) = self.split_beam_slot_driver();
            #[cfg(feature = "term-heap-kernel-migration")]
            let selected_system_task_retry = std::cell::RefCell::new(None);
            #[cfg(feature = "term-heap-kernel-migration")]
            let selected_lexical_semantic_retry = std::cell::RefCell::new(None);
            #[cfg(feature = "term-heap-kernel-migration")]
            let selected_receive_removal_retry = std::cell::RefCell::new(None);
            #[cfg(feature = "term-heap-kernel-migration")]
            let selected_signal_service = std::cell::RefCell::new(None);
            #[cfg(feature = "term-heap-kernel-migration")]
            let selected_system_task_containment = std::cell::RefCell::new(None);
            #[cfg(feature = "term-heap-kernel-migration")]
            let selected_introspect_retirement = std::cell::RefCell::new(None);
            let on_load_terminal_effect = std::cell::RefCell::new(None);
            let driven = kernel.drive_next_beam(|scope| {
                #[cfg(feature = "term-heap-kernel-migration")]
                let (task, mut heap_scope, mut active_kernel) = scope.into_parts();
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let (task, mut active_kernel) = scope.into_parts();
                let erl_pid = active_kernel.process().pid.clone();
                slot.apply_autoload_completion(&active_kernel, task, &erl_pid);
                let mut post_effect = PostBeamSlotEffect::None;
                let mut on_load_returned = false;
                // `finish_slot!` is also used by selected service boundaries
                // that return before the ordinary schedule-out epilogue. Arm
                // accounting only after the true slot budget is installed, and
                // consume it through one shared fold so every exit charges once.
                let mut reduction_accounting = SlotReductionAccounting::default();
                macro_rules! fold_slot_reductions {
                    () => {{
                        if let Some(spent) =
                            reduction_accounting.take_spent(task.interp.fcalls)
                        {
                            slot.env.vm_registries.runtime_metrics.add_reductions(spent);
                            let process = active_kernel.process_mut();
                            process.reductions = process.reductions.saturating_add(spent);
                        }
                    }};
                }
                macro_rules! finish_slot {
                    ($result:expr) => {{
                        let result = $result;
                        #[cfg(feature = "term-heap-kernel-migration")]
                        if active_kernel.has_selected_terminal() {
                            // A receive candidate can request post-slot
                            // removal before the same iteration selects this
                            // resident's terminal. The terminal owns the
                            // resident from here on, so no later Service may
                            // re-lease its closing directory generation.
                            selected_receive_removal_retry.replace(None);
                        }
                        if active_kernel.has_selected_terminal()
                            && let Some(effect) = task.take_on_load_terminal_effect(
                                if on_load_returned {
                                    crate::task::OnLoadCoordinatorTerminalOutcome::Returned
                                } else {
                                    crate::task::OnLoadCoordinatorTerminalOutcome::Terminated
                                },
                            )
                        {
                            on_load_terminal_effect.replace(Some(effect));
                        }
                        fold_slot_reductions!();
                        return (result, post_effect);
                    }};
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                macro_rules! select_active_exit {
                    ($reason:expr) => {{ active_kernel.exit($reason) }};
                }
                // The process selected for this slot is held by this scheduler's
                // exact Store lease. Derive its packed local identity once and
                // retain it across scheduler entry, accounting, and common result
                // paths. The interpreter receives the same key below; no separate
                // process borrow or lifecycle authority escapes dispatch.
            erl_pid
                .local_parts(active_kernel.identity_domain())
                .expect("a scheduler slot always carries this VM's process identity");
            let current_pid_key = dreamvm_process::LocalPidKey::validated(
                active_kernel.identity_domain(),
                &erl_pid,
            )
            .expect("a scheduler slot always runs a local process");

            // Enforce DREAM's off-heap, in-transit signal-queue hard cap
            // (`[resilience] max_signal_queue_len`).
            //
            // The mailbox cap below bounds folded messages; this bounds the outer
            // queue -- the typed
            // `Process::signal_queue` of Exit / Down / Monitor / Link / Unlink
            // signals that have arrived but not yet been folded into the mailbox by
            // the interp's LoopRec / reduction-boundary drain. OTP places no length
            // bound on this queue (`sig_inq` is an unbounded linked list;
            // `erl_message.h`'s `ErtsSignalInQueue` carries no length field, and
            // `erl_proc_sig_queue.c` never rejects an enqueue), so the cap is an
            // additive DREAM correctness bound: it prevents a flood of in-transit
            // signals (e.g. a fast producer link/monitor/exit-signalling a slower
            // target across many of its own slots) from exhausting memory.
            //
            // Check at slot entry, before dispatch drains the queue, rather than
            // in the post-dispatch epilogue, because the dispatcher
            // drains the whole signal queue every slot (at LoopRec and at the
            // reduction-yield boundary, `drain_signals` in dreamvm-interp). A
            // post-dispatch check would always observe a near-empty queue and never
            // see the accumulated peak. Slot entry is the moment the in-transit
            // backlog is at its largest for this process, so it is the faithful
            // memory bound. It composes with the mailbox cap: a process can
            // breach either independently, with a reason naming exactly which.
            //
            // A process that keeps up drains to a small queue each slot, so it sits
            // well under any reasonable cap and never trips. Only a genuine backlog
            // of `>= N` undrained signals terminates the owning process with the
            // trappable reason `{signal_queue_overflow, N}` (distinct from
            // `{message_queue_overflow, N}` and OTP's `killed`, so a crash report
            // names the bound that tripped). Signals are not dropped or reordered:
            // the whole queue is reclaimed by the normal exit cascade.
            //
            // With no effective cap, the queue-length work is skipped and the
            // ordinary unbounded signal behavior is unchanged.
            let sig_limit = active_kernel.effective_pending_work_limit(
                dreamvm_process::PendingWorkKind::PendingSignals,
            );
            let sig_cap = sig_limit
                .map(dreamvm_process::PendingWorkLimit::get)
                .unwrap_or(0);
            let mut signal_queue_len = 0usize;
            let mut sigq_over_cap = false;
            let mut running_slot = RunningSlotContext::default();
            {
                let proc = active_kernel.process_mut();
                proc.status = ProcessStatus::Running;
                if sig_cap > 0 {
                    signal_queue_len = proc.pending_signal_len();
                    sigq_over_cap = (signal_queue_len as u64) >= sig_cap;
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    running_slot.pending_introspect = !proc.pending_introspect_is_empty();
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                    running_slot.pending_system_code_checks = proc.has_pending_system_code_checks();
                }
                let pending_purge = proc
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref());
                running_slot.pending_purge_scan = pending_purge.is_some();
                running_slot.pending_hard_purge =
                    pending_purge.is_some_and(|scan| scan.is_hard);
                // Mask by `sensitive`: the interp hot loop reads this cached
                // copy for its send/call trace gates, so a sensitive process
                // must see zero effective flags (OTP `all_trace_flags` ->
                // `F_SENSITIVE`, every event bit clear).
                task.interp.trace_flags = proc.flags.effective_trace_flags();
                task.interp.save_calls_depth = if proc.flags.sensitive {
                    None
                } else {
                    proc.flags.save_calls_depth
                };
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let terminal_signal_pending = {
                    let process = active_kernel.process();
                    process.has_high_priority_signal()
                        || process.has_pending_fatal_exit()
                };
                running_slot.drain_high_priority_signals_before_dispatch =
                    terminal_signal_pending;
                let service_retry_pending = active_kernel.has_pending_resident_service();
                let completed_gc_waiting = {
                    let process = active_kernel.process();
                    process.has_pending_system_gc() && process.flags.gc_request.is_none()
                };
                if completed_gc_waiting && !terminal_signal_pending && !service_retry_pending {
                    if active_kernel
                        .complete_running_selected_system_gc(task, &mut heap_scope)
                        .is_err()
                    {
                        selected_system_task_retry.replace(Some(erl_pid.clone()));
                    }
                }
                if !terminal_signal_pending
                    && !service_retry_pending
                    && !active_kernel.process().has_pending_system_gc()
                    && active_kernel.process().has_pending_system_code_checks()
                {
                    match active_kernel.complete_running_selected_system_code_checks(
                        task,
                        &mut heap_scope,
                        &slot.env.code_server,
                    ) {
                        Ok(completion) => {
                            task.interp
                                .charge_resident_system_task_reductions(completion.reductions);
                            if let Some(incident) = completion.publication_incident {
                                active_kernel.process_mut().status = ProcessStatus::Waiting;
                                selected_system_task_containment
                                    .replace(Some((erl_pid.clone(), incident)));
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                        }
                        Err(()) => {
                            active_kernel.process_mut().status = ProcessStatus::Waiting;
                            selected_system_task_retry.replace(Some(erl_pid.clone()));
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                    }
                }
                if service_retry_pending
                    && !terminal_signal_pending
                    && active_kernel.process().has_pending_selected_system_tasks()
                {
                    if let Some(observed_status) = active_kernel
                        .process()
                        .pending_selected_introspect_observed_status()
                    {
                        let resume_target = active_kernel
                            .process()
                            .pending_selected_introspect_requires_resume();
                        active_kernel.process_mut().status = if resume_target {
                            ProcessStatus::Waiting
                        } else {
                            observed_status
                        };
                    }
                    finish_slot!(RunResult::Waiting(erl_pid));
                }
                if !terminal_signal_pending
                    && !service_retry_pending
                    && !active_kernel.process().pending_introspect_is_empty()
                {
                    let observed_status = active_kernel
                        .process()
                        .pending_selected_introspect_observed_status()
                        .expect("accepted introspection retains its pre-service holder");
                    let resume_target = active_kernel
                        .process()
                        .pending_selected_introspect_requires_resume();
                    match active_kernel.complete_running_selected_introspect(task, &mut heap_scope)
                    {
                        Ok(Some(completion)) => {
                            selected_introspect_retirement
                                .replace(Some((erl_pid.clone(), completion)));
                            if resume_target {
                                active_kernel.process_mut().status = ProcessStatus::Waiting;
                                active_kernel.with_resident_ops(
                                    &mut heap_scope,
                                    |residents| {
                                        let _ = residents.publish_pending_trap(&erl_pid);
                                    },
                                );
                            } else {
                                active_kernel.process_mut().status = observed_status;
                            }
                            if !active_kernel.process().pending_introspect_is_empty() {
                                selected_system_task_retry.replace(Some(erl_pid.clone()));
                            }
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        Ok(None) => {}
                        Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Retry) => {
                            active_kernel.process_mut().status = if resume_target {
                                ProcessStatus::Waiting
                            } else {
                                observed_status
                            };
                            selected_system_task_retry.replace(Some(erl_pid.clone()));
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Fatal) => {
                            let result = OwnedTerm::portable_small(0)
                                .expect("zero belongs to the portable small domain");
                            let completion = PendingActiveBeamCompletion::new(
                                erl_pid.clone(),
                                result,
                                PostBeamSlotEffect::None,
                            );
                            if active_kernel
                                .exit(
                                    task,
                                    &mut heap_scope,
                                    crate::process_kernel::ActiveSelectedExitReason::from_owned(
                                        OwnedTerm::portable_atom(erly_symbols::Atom::known(
                                            "system_limit",
                                        )),
                                    ),
                                    completion,
                                )
                                .is_err()
                            {
                                // The request and its untouched ingress suffix
                                // remain owned. Retry only terminal preparation;
                                // never unwind after accepting this service
                                // boundary or let unrelated BEAM code run.
                                active_kernel.process_mut().status = ProcessStatus::Waiting;
                                selected_system_task_retry.replace(Some(erl_pid.clone()));
                            }
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        Err(
                            crate::process_kernel::SelectedIntrospectTargetBuildFailure::Contained(
                                _,
                            ),
                        ) => unreachable!(
                            "running introspection settles incidents after the active lease"
                        ),
                    }
                }
            }
            if sigq_over_cap {
                tracing::warn!(
                    pid = %erl_pid,
                    signal_queue_len = signal_queue_len,
                    cap = sig_cap,
                    "signal-queue hard cap (max_signal_queue_len) breached; terminating \
                     process with {{signal_queue_overflow, N}}"
                );
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let reason = {
                    let overflow_atom = slot
                        .env
                        .atom_table
                        .intern("signal_queue_overflow")
                        .expect("atom table cap");
                    Some(Term::tuple(vec![
                        Term::atom_indexed(overflow_atom),
                        Term::int(i64::from(
                            sig_limit.expect("positive cap has a checked limit"),
                        )),
                    ]))
                };
                #[cfg(feature = "term-heap-kernel-migration")]
                let reason = slot.build_pending_work_overflow_reason(
                    &mut active_kernel,
                    task,
                    &mut heap_scope,
                    erly_symbols::Atom::from_utf8(b"signal_queue_overflow")
                        .expect("static atom is valid UTF-8"),
                    i64::from(sig_limit.expect("positive cap has a checked limit")),
                );
                if let Some(reason) = reason {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let result = OwnedTerm::portable_small(0)
                            .expect("zero belongs to the portable small domain");
                        let completion = PendingActiveBeamCompletion::new(
                            erl_pid.clone(),
                            result,
                            PostBeamSlotEffect::None,
                        );
                        active_kernel
                            .exit(
                                task,
                                &mut heap_scope,
                                crate::process_kernel::ActiveSelectedExitReason::from_owned(reason),
                                completion,
                            )
                            .expect(
                                "active BEAM terminal prevalidation must match its exact lease",
                            );
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                    let node_down = {
                        slot.close_owned_ports_with_reason(&mut active_kernel, &erl_pid, &reason);
                        slot.cleanup_owned_ets_tables(&mut active_kernel, &erl_pid);
                        slot.cleanup_owned_resources(&erl_pid);
                        let node_down = slot.apply_application_controller_exit_policy(
                            &active_kernel,
                            &erl_pid,
                            &reason,
                        );
                        slot.emit_exit_trace(&mut active_kernel, &erl_pid, reason.clone());
                        node_down
                    };
                    if select_active_exit!(ExitReason::Abnormal(reason.clone()))
                        .expect("active BEAM terminal prevalidation must match its exact lease")
                        == crate::process_kernel::ResidentTerminalSelection::Deferred
                    {
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    if let Some(node_reason) = node_down {
                        finish_slot!(RunResult::NodeTerminated(node_reason));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let result = Term::from(0i64);
                    finish_slot!(RunResult::Exited(
                        erl_pid,
                        crate::SchedulerExitReason::Abnormal(reason),
                        result,
                    ));
                    }
                }
            }

            // The trace-flag and save-calls caches were synced in the entry
            // exact resident borrow above, next to the Running transition and
            // signal-cap check.

            // Reset reduction budget for this slot.
            task.interp.fcalls = LatencyPolicy::SLOT_BUDGET;
            reduction_accounting.open();

            // Emit the scheduler `running` trace at the true schedule-in edge.
            // Emit `{trace, Pid, in, MFA}` at the schedule-IN boundary when the
            // `running` (TRACE_SCHED) flag is set, or `in_exiting` when `exiting`
            // (TRACE_SCHED_EXIT) is set on an exiting process. The MFA is the
            // function the process is about to resume at (or `0` if unknown),
            // mirroring OTP's `trace_sched` (`erl_trace.c:703`). The paired `out`
            // event fires after dispatch returns (search "running` trace hook
            // (out)"). Computed here while `task` is borrowed; the MFA is an owned
            // Term so the emit can run after the borrow is dropped.
            //
            // If the slot-boundary shape moves, keep these two emit points at
            // the true schedule-in and schedule-out edges.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let sched_hook = if task.interp.trace_flags & SCHED_TRACE_FLAGS != 0 {
                active_kernel.with_resident_ops(|residents| {
                    sched_trace_hook(residents, &erl_pid, &task.module, task.interp.ip)
                })
            } else {
                None
            };
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if let Some((tracer, exiting, mfa)) = sched_hook {
                let what = if exiting { "in_exiting" } else { "in" };
                active_kernel.with_resident_ops(|residents| {
                    dreamvm_bif_erlang::trace::emit_sched_event(
                        residents, &erl_pid, &tracer, what, mfa,
                    );
                });
            }

            // system_profile(runnable_procs / scheduler) schedule-IN hook.
            //
            // OTP emits `{profile, Pid, active, {M,F,A}|0, Ts}` when a process
            // *becomes runnable* from a non-runnable state -- a previously-inactive
            // process being added to the run queue (`profile_runnable_proc(p,
            // am_active)` fires only when `(n & SUSPENDED|ACTIVE) == ACTIVE` while
            // the prior state was not, `erl_process.c:6981`/`7104`). It does NOT
            // fire on every scheduler context switch: a process that exhausts its
            // reduction budget and is re-enqueued stays runnable and emits nothing.
            //
            // DREAM detects that edge with `Task::profile_runnable`: emit `active`
            // (and arm the flag) only when this process runs while NOT already
            // counted active. A reduction-yield re-enqueue leaves the flag set
            // (cleared only at the schedule-OUT non-runnable transition below), so
            // the second and later slots of a multi-slot run emit nothing -- one
            // active per true wake, matching OTP. Computed while `task` is still
            // borrowed; the `where` MFA is an owned Term so the emit (which borrows
            // exact Task and Process Store projection is valid. Gated on a
            // registered `runnable_procs` profiler, so the hot path pays nothing.
            // The self-drop (`is_system_profiler`) reproduces OTP's dispatcher-side
            // `from == receiver` drop: a self-registered profiler observes every
            // process EXCEPT itslot. Its own transitions still arm `profile_runnable`
            // (mirroring OTP, where the state is tracked and only the message is
            // dropped at delivery), so the paired schedule-OUT `inactive` is likewise
            // suppressed for the profiler and never leaks a self-message.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if dreamvm_bif_erlang::system_profile::runnable_procs_active(
                &slot.env.vm_registries,
            )
                && !task.profile_runnable
                && !Self::is_system_profiler(&erl_pid, &slot.env.vm_registries)
            {
                let module = task
                    .interp
                    .current_dispatch_activated_module()
                    .unwrap_or(task.module.as_ref());
                let where_term = mfa_term_at_ip(module, task.interp.ip, &slot.env.atom_table);
                let vm_registries = &slot.env.vm_registries;
                active_kernel.with_resident_ops(|residents| {
                    dreamvm_bif_erlang::system_profile::emit_runnable_proc(
                        vm_registries,
                        residents,
                        &erl_pid,
                        "active",
                        where_term,
                    );
                });
                task.profile_runnable = true;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if !task.profile_runnable {
                let module = task
                    .interp
                    .current_dispatch_activated_module()
                    .unwrap_or(task.module.as_ref());
                let mfa = selected_profile_mfa_at_ip(module, task.interp.ip);
                if let Some(event) =
                    dreamvm_bif_erlang::system_profile::selected_runnable_process_event(
                        &slot.env.vm_registries,
                        erl_pid.clone(),
                        true,
                        mfa,
                    )
                {
                    slot.pending_profile_events.push(event);
                }
                task.profile_runnable = true;
            }
            // system_profile(_, [scheduler]) busy edge: this scheduler thread is
            // dispatching a process. Emit `active` only on the idle->busy TRANSITION
            // (OTP `sched_active`, `erl_process.c:2946`) -- a scheduler running many
            // back-to-back slots stays active and emits nothing until it next parks.
            // The paired `inactive` fires at the Drained park above.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            slot.profile_scheduler_busy_edge(&mut active_kernel);
            #[cfg(feature = "term-heap-kernel-migration")]
            if !*slot.sched_profile_active {
                let no_scheds = slot
                    .env
                    .active_scheduler_count
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1;
                if let Some(event) = dreamvm_bif_erlang::system_profile::selected_scheduler_event(
                    &slot.env.vm_registries,
                    slot.id.get(),
                    true,
                    no_scheds,
                ) {
                    slot.pending_profile_events.push(event);
                }
                *slot.sched_profile_active = true;
            }

            // Install the running process's young cons Region as this scheduler
            // thread's current arena. Every Term::cons built during the slot then
            // belongs to that process. The unbound guard is an explicitly unsafe
            // scheduler capability: a lexical heap borrow cannot span the slot
            // because BIFs reach this process through scoped resident operations.
            // Its Drop still guarantees context-out on early return or unwind.
            #[cfg(feature = "unsafe-arena")]
            let arena_guard = {
                let proc = active_kernel.process_mut();
                // SAFETY: this scheduler owns the process exclusively for the
                // slot. `arena_guard` drops before any exit arm can reclaim the
                // heap, and every live term is in the process root
                // set at collection boundaries.
                let arena_guard = unsafe { proc.heap.install_arena() };
                // Arena context-in also publishes this heap's allocation-
                // pressure cap. The guard restores both pieces of TLS together.
                // The optional cross-process leak diagnostic registers live
                // region ranges so a per-op foreign-pointer check can attribute a
                // dangling cons pointer to the producing process. Gated behind the
                // poison environment so normal execution pays nothing when unset.
                if dreamvm_term::leak_poison_enabled() {
                    let owner = ((erl_pid.id() as u64) << 32) | erl_pid.serial() as u64;
                    proc.heap.record_region_ranges(owner);
                }
                arena_guard
            };
            #[cfg(all(
                not(feature = "unsafe-arena"),
                not(feature = "term-heap-kernel-migration")
            ))]
            let _alloc_pressure_guard = {
                let proc = active_kernel.process();
                dreamvm_gc::arm_alloc_pressure_cap(
                    proc.heap.young_limit(),
                    proc.heap.young_len(),
                );
                SnapshotAllocPressureGuard
            };
            #[cfg(all(
                not(feature = "unsafe-arena"),
                feature = "term-heap-kernel-migration"
            ))]
            let _alloc_pressure_guard = {
                let observation = heap_scope.observation();
                dreamvm_gc::arm_alloc_pressure_cap(
                    observation.young_limit,
                    observation.young_len,
                );
                SnapshotAllocPressureGuard
            };
            dreamvm_gc::set_stack_words(task.interp.stack_words);

            let sched_wall_time_on = dreamvm_bif_erlang::scheduler_wall_time::is_enabled_on(
                &slot.env.vm_registries,
            );
            let long_schedule_timing_on =
                dreamvm_bif_erlang::trace::system_monitor_long_schedule_on(
                    &slot.env.vm_registries,
                );
            let slot_timing_on = msacc_on || sched_wall_time_on || long_schedule_timing_on;

            // Drive the process for one slot via the dispatcher.
            #[cfg(feature = "test-observability")]
            slot.work_observation.record_normal_process_slot();
            // Wire the ProcessBifCtx so that spawn/send/self BIFs can reach the
            // resident callback backend. The block scope ensures `proc_ctx` is
            // dropped before the subsequent
            // owner-aware process-exit calls below.
            #[cfg(feature = "term-heap-kernel-migration")]
            let mut operand_materialization_elapsed = std::time::Duration::ZERO;
            #[cfg(feature = "term-heap-kernel-migration")]
            let mut owned_return_value = None;
            #[cfg(feature = "term-heap-kernel-migration")]
            let mut lexical_semantic_read_used = false;
            #[cfg(feature = "term-heap-kernel-migration")]
            let mut selected_native_fiber_wait = false;
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let selected_native_fiber_wait = false;
            #[cfg_attr(
                not(feature = "term-heap-kernel-migration"),
                expect(
                    clippy::never_loop,
                    reason = "only selected resident settlements retry within the same slot"
                )
            )]
            let (
                result,
                mut wakeups,
                mut signal_wakeups,
                mut deleted_modules,
                slot_elapsed,
            ) = loop {
                #[cfg(feature = "term-heap-kernel-migration")]
                if let Some(pending) = task.pending_fiber_relationship.take() {
                    let resume_start = slot_timing_on.then(std::time::Instant::now);
                    match active_kernel.settle_running_selected_fiber_relationship(pending) {
                        crate::process_kernel::RunningResidentFiberRelationshipSettlement::Ready(
                            deliver,
                        ) => {
                            active_kernel
                                .process_mut()
                                .set_fiber_park(dreamvm_process::FiberPark::Deliver(deliver));
                            active_kernel.process_mut().status = ProcessStatus::TrapWaiting;
                            active_kernel.with_resident_ops(&mut heap_scope, |residents| {
                                residents.publish_pending_trap(&erl_pid);
                            });
                            selected_native_fiber_wait = true;
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|start| start.elapsed()),
                            );
                        }
                        crate::process_kernel::RunningResidentFiberRelationshipSettlement::Retry(
                            pending,
                        ) => {
                            task.pending_fiber_relationship = Some(pending);
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|start| start.elapsed()),
                            );
                        }
                        crate::process_kernel::RunningResidentFiberRelationshipSettlement::Fatal => {
                            break (
                                Err(InterpError::SelectedSendFailed(
                                    dreamvm_interp::SelectedSendFailure::Publication,
                                )),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|start| start.elapsed()),
                            );
                        }
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                if let Some(pending) = task.pending_resident_materialization.take() {
                    let resume_start = slot_timing_on.then(std::time::Instant::now);
                    // Keep the ordinary send terminal out of the large lexical
                    // materialization frame. A local alias can synchronously
                    // import a structured message into the current process.
                    let attempt = match pending {
                        PendingResidentMaterialization::Send(pending) =>
                            settle_running_pending_send(
                                &mut active_kernel,
                                task,
                                &mut heap_scope,
                                &mut slot,
                                pending,
                            ),
                        pending => settle_running_non_send_materialization(
                            &mut active_kernel,
                            task,
                            &mut heap_scope,
                            &mut slot,
                            pending,
                        ),
                    };
                    if let Some(elapsed) = resume_start.map(|start| start.elapsed()) {
                        operand_materialization_elapsed += elapsed;
                    }
                    match attempt {
                        PendingResidentMaterializationAttempt::Installed => continue,
                        PendingResidentMaterializationAttempt::MailboxAwaitStarted => {
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        PendingResidentMaterializationAttempt::BeamYield => {
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|_| operand_materialization_elapsed),
                            );
                        }
                        PendingResidentMaterializationAttempt::RustlerNifComplete => {
                            debug_assert!(active_kernel.process().pending_trap.is_some());
                            active_kernel.process_mut().status = ProcessStatus::TrapWaiting;
                            active_kernel.with_resident_ops(&mut heap_scope, |residents| {
                                residents.publish_pending_trap(&erl_pid);
                            });
                            selected_native_fiber_wait = true;
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        PendingResidentMaterializationAttempt::FiberEval(request) => {
                            post_effect = PostBeamSlotEffect::FiberEvalStart {
                                fiber: erl_pid.clone(),
                                request,
                            };
                            active_kernel.process_mut().status = ProcessStatus::TrapWaiting;
                            selected_native_fiber_wait = true;
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|_| operand_materialization_elapsed),
                            );
                        }
                        PendingResidentMaterializationAttempt::FiberResolver(request) => {
                            post_effect = PostBeamSlotEffect::FiberResolverStart {
                                fiber: erl_pid.clone(),
                                request,
                            };
                            active_kernel.process_mut().status = ProcessStatus::TrapWaiting;
                            selected_native_fiber_wait = true;
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|_| operand_materialization_elapsed),
                            );
                        }
                        PendingResidentMaterializationAttempt::NativeFiber(outcome) => {
                            match outcome {
                                crate::task::PendingNativeFiberSendSuccess::EffectDone => {
                                    active_kernel.process_mut().set_fiber_park(
                                        dreamvm_process::FiberPark::Deliver(
                                            dreamvm_process::FiberDeliver::EffectDone,
                                        ),
                                    );
                                }
                                crate::task::PendingNativeFiberSendSuccess::Deliver(deliver) => {
                                    active_kernel
                                        .process_mut()
                                        .set_fiber_park(dreamvm_process::FiberPark::Deliver(
                                            deliver,
                                        ));
                                }
                                crate::task::PendingNativeFiberSendSuccess::ContinueMultiCall(
                                    pending,
                                ) => {
                                    assert!(
                                        task.pending_resident_materialization
                                            .replace(PendingResidentMaterialization::FiberMultiCall(
                                                pending,
                                            ))
                                            .is_none(),
                                        "one native fiber retains one multi-call scatter"
                                    );
                                    continue;
                                }
                                crate::task::PendingNativeFiberSendSuccess::Wait { wait, park } => {
                                    assert!(
                                        task.pending_fiber_receive.replace(wait).is_none(),
                                        "one native fiber owns one selected receive wait"
                                    );
                                    active_kernel.process_mut().trap_wants_mailbox = true;
                                    active_kernel.process_mut().set_fiber_park(park);
                                }
                            }
                            active_kernel.process_mut().status = ProcessStatus::TrapWaiting;
                            active_kernel.with_resident_ops(&mut heap_scope, |residents| {
                                residents.publish_pending_trap(&erl_pid);
                            });
                            selected_native_fiber_wait = true;
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|_| operand_materialization_elapsed),
                            );
                        }
                        PendingResidentMaterializationAttempt::FiberDeliver(deliver) => {
                            active_kernel
                                .process_mut()
                                .set_fiber_park(dreamvm_process::FiberPark::Deliver(deliver));
                            active_kernel.process_mut().status = ProcessStatus::TrapWaiting;
                            active_kernel.with_resident_ops(&mut heap_scope, |residents| {
                                residents.publish_pending_trap(&erl_pid);
                            });
                            selected_native_fiber_wait = true;
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|_| operand_materialization_elapsed),
                            );
                        }
                        PendingResidentMaterializationAttempt::InetWaitInstalled => {
                            debug_assert_eq!(
                                active_kernel.process().status,
                                ProcessStatus::TrapWaiting
                            );
                            debug_assert!(active_kernel.process().pending_trap.is_some());
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        PendingResidentMaterializationAttempt::InetSignalFirst(pending) => {
                            assert!(
                                task.pending_resident_materialization
                                    .replace(PendingResidentMaterialization::InetControl(pending))
                                    .is_none(),
                                "one inet transfer restores one signal-first holder"
                            );
                        }
                        PendingResidentMaterializationAttempt::ExceptionFrom(completed) => {
                            let crate::task::CompletedResidentExceptionFromSequence {
                                tracee,
                                class,
                                value,
                                continuation,
                                first_incident,
                            } = completed;
                            debug_assert_eq!(tracee, erl_pid);
                            match continuation {
                                crate::task::PendingResidentExceptionContinuation::Caught => {
                                    let Some(incident) = first_incident else {
                                        continue;
                                    };
                                    let completion = PendingActiveBeamCompletion::new(
                                        erl_pid.clone(),
                                        OwnedTerm::portable_nil(),
                                        PostBeamSlotEffect::None,
                                    );
                                    active_kernel
                                        .exit(
                                            task,
                                            &mut heap_scope,
                                            crate::process_kernel::ActiveSelectedExitReason::from_owned(
                                                OwnedTerm::portable_atom(erly_symbols::Atom::known(
                                                    "system_limit",
                                                )),
                                            ),
                                            completion,
                                        )
                                        .expect(
                                            "active BEAM containment must match its exact lease",
                                        );
                                    active_kernel
                                        .retain_active_terminal_contained_incident(incident);
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                crate::task::PendingResidentExceptionContinuation::Uncaught {
                                    flags,
                                    stacktrace,
                                    exit_reason,
                                } => {
                                    slot.select_active_uncaught_exception(
                                        &mut active_kernel,
                                        task,
                                        &mut heap_scope,
                                        &erl_pid,
                                        class,
                                        flags,
                                        value,
                                        stacktrace,
                                        exit_reason,
                                        first_incident,
                                        &mut post_effect,
                                    );
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                            }
                        }
                        PendingResidentMaterializationAttempt::Retry(request) => {
                            if matches!(
                                &request,
                                PendingResidentMaterialization::ReceiveRemoval(_)
                            ) {
                                let attempt = active_kernel
                                    .receive_removal_service_attempt()
                                    .unwrap_or(0)
                                    .saturating_add(1)
                                    .max(1);
                                selected_receive_removal_retry
                                    .replace(Some((erl_pid.clone(), attempt)));
                            }
                            task.pending_resident_materialization = Some(request);
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|_| operand_materialization_elapsed),
                            );
                        }
                        PendingResidentMaterializationAttempt::Fatal(error) => {
                            break (
                                Err(error),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                resume_start.map(|_| operand_materialization_elapsed),
                            );
                        }
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                if task.interp.has_resident_yielding_bif() {
                    let resume_start = slot_timing_on.then(std::time::Instant::now);
                    let yielding_slice = {
                        let _attribution = ProcessSlotAttributionGuard::install(
                            slot.async_bif_vm_state,
                            erl_pid.clone(),
                        );
                        active_kernel.resume_running_yielding_bif(
                            task,
                            &mut heap_scope,
                            &slot.io.port_table,
                        )
                    };
                    match yielding_slice {
                        Ok(crate::process_kernel::RunningYieldingSlice::Yielded) => {
                            let elapsed = resume_start.map(|start| start.elapsed());
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                std::mem::take(slot.deleted_modules_scratch),
                                elapsed,
                            );
                        }
                        Ok(crate::process_kernel::RunningYieldingSlice::TrapInstalled) => {
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        Ok(crate::process_kernel::RunningYieldingSlice::Complete {
                            dist_spawn,
                        }) => {
                            if let Some(dist_spawn) = dist_spawn {
                                match dist_spawn {
                                    dreamvm_process::SelectedDistSpawnTicketOutcome::Ready(
                                        publication,
                                    ) => {
                                        task.pending_resident_materialization = Some(
                                            PendingResidentMaterialization::DistSpawn(
                                                crate::task::PendingResidentDistSpawn::new(
                                                    publication,
                                                ),
                                            ),
                                        );
                                        continue;
                                    }
                                    dreamvm_process::SelectedDistSpawnTicketOutcome::Canceled {
                                        retirement_incident: false,
                                    } => {}
                                    dreamvm_process::SelectedDistSpawnTicketOutcome::Canceled {
                                        retirement_incident: true,
                                    }
                                    | dreamvm_process::SelectedDistSpawnTicketOutcome::Pending => {
                                        active_kernel
                                            .install_running_resident_transaction_failure(
                                                task,
                                                &mut heap_scope,
                                            );
                                    }
                                }
                            }
                        }
                        Err(_) => {
                            active_kernel.install_running_resident_transaction_failure(
                                task,
                                &mut heap_scope,
                            );
                        }
                    }
                }
                let (
                    iteration_result,
                    iteration_wakeups,
                    iteration_signal_wakeups,
                    iteration_deleted_modules,
                    iteration_elapsed,
                ) = {
                // Snapshot the read-mostly slot context handles. The cache refreshes
                // only when a generation changed; unchanged compute slots avoid the
                // module/init-args read locks entirely.
                let init_args_arc = slot.slot_context_cache.init_args(slot.env);
                let module_table = slot
                    .env
                    .modules
                    .acquire_current_dispatch_snapshot()
                    .dispatch;
                // Snapshot the runtime scheduler count for this slot's
                // `system_info` replies (Relaxed: set once at boot, never races a
                // reader). Bound before `proc_ctx` so the `&mut slot.io`/`&mut
                // active resident borrows below do not conflict with the `&slot.env`
                // read.
                let scheduler_count = slot
                    .env
                    .scheduler_count
                    .load(std::sync::atomic::Ordering::Relaxed);
                let process_services = active_kernel.services().clone();
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    task.with_optional_lexical_semantic_workspace(
                        |interp, workspace, home_module| {
                            // Every resident view is created below the Task's
                            // higher-ranked loan. `ProcessBifCtx` is invariant
                            // over this lifetime because it holds mutable
                            // capabilities, so constructing it outside this
                            // callback would let the lexical workspace borrow
                            // escape its one scheduler slot.
                            let mut resident_backend =
                                active_kernel.resident_callback_backend();
                            let term_context =
                                dreamvm_process::ProcessTermContext::new(&mut heap_scope);
                            let resident_ops = ResidentOps::bind_callbacks_with_current_heap(
                                &mut resident_backend,
                                CurrentResident::new(&erl_pid, &current_pid_key),
                                &term_context,
                            );
                            let mut proc_ctx = ProcessBifCtx {
                                resident_ops,
                                term_context: Some(&term_context),
                                lexical_semantics: None,
                                services: (&process_services).into(),
                                vm_registries: Some(slot.env.vm_registries.as_ref()),
                                current_process: Some(CurrentProcessSlot {
                                    pid: &erl_pid,
                                    key: &current_pid_key,
                                }),
                                process_bif_table: &slot.env.bifs.process_bif_table,
                                native_entry_lookup: Some(slot.env.as_ref()),
                                atom_table: &slot.env.atom_table,
                                prepared_code: Arc::clone(
                                    &slot.env.vm_registries.prepared_code,
                                ),
                                code_load_epoch: Arc::clone(&slot.env.code_load_epoch),
                                resident_ets_registry: Some(Arc::clone(
                                    &slot.env.resident_ets_registry,
                                )),
                                module_table: Some(module_table),
                                code_server: Some(Arc::clone(&slot.env.code_server)),
                                code_path: Some(Arc::clone(&slot.env.code_path)),
                                code_service: Some(Arc::clone(slot.code_service)),
                                #[cfg(feature = "test-observability")]
                                code_service_observation: Some(Arc::clone(
                                    &slot.env.code_service_observation,
                                )),
                                #[cfg(not(feature = "test-observability"))]
                                code_service_observation: None,
                                deleted_modules: std::mem::take(slot.deleted_modules_scratch),
                                init_args: Some(init_args_arc),
                                init_started_gate: Arc::clone(&slot.env.init_started_gate),
                                port_table: Some(&mut slot.io.port_table),
                                halt_request: Some(&mut slot.io.pending_halt),
                                halt_caller: false,
                                persistent_term_table: Some(Arc::clone(
                                    &slot.env.persistent_term_table,
                                )),
                                native_imports: Some(Arc::clone(&slot.env.native_imports)),
                                running_slot: Some(running_slot),
                                scheduler_info: Some(SchedulerInfo {
                                    scheduler_count,
                                    online_count: slot
                                        .env
                                        .vm_registries
                                        .online_schedulers
                                        .load(std::sync::atomic::Ordering::Relaxed)
                                        .min(scheduler_count as usize)
                                        as u32,
                                    scheduler_id: slot.id.get(),
                                    smp_support: true,
                                    dist_buf_busy_limit: slot
                                        .env
                                        .dist_buf_busy_limit
                                        .load(std::sync::atomic::Ordering::Relaxed),
                                }),
                            };
                            let slot_start = slot_timing_on.then(std::time::Instant::now);
                            let current_pid = erl_pid.clone();
                            async_bif::set_slot_pid_only(
                                slot.async_bif_vm_state,
                                current_pid.clone(),
                            );
                            resource_registry::set_current_process(current_pid);
                            interp.seed_activated_dispatch_module(Arc::clone(home_module));
                            if interp.bif_table.is_none() {
                                interp.bif_table =
                                    Some(Arc::clone(&slot.env.bifs.bif_table));
                            }
                            let outcome = match workspace {
                                Some(workspace) => proc_ctx.with_lexical_semantics(
                                    workspace,
                                    &mut lexical_semantic_read_used,
                                    |proc_ctx| {
                                        Dispatcher::new(
                                            interp,
                                            home_module.as_ref(),
                                            &slot.env.bifs.bif_table,
                                            Some(proc_ctx),
                                        )
                                        .run()
                                    },
                                ),
                                None => Dispatcher::new(
                                    interp,
                                    home_module.as_ref(),
                                    &slot.env.bifs.bif_table,
                                    Some(&mut proc_ctx),
                                )
                                .run(),
                            };
                            resource_registry::clear_current_process();
                            async_bif::clear_slot_pid_only(slot.async_bif_vm_state);
                            let slot_elapsed = slot_start.map(|start| start.elapsed());
                            let wakeups = Vec::new();
                            let signal_wakeups = Vec::new();
                            let deleted_modules =
                                std::mem::take(&mut proc_ctx.deleted_modules);
                            (
                                outcome,
                                wakeups,
                                signal_wakeups,
                                deleted_modules,
                                slot_elapsed,
                            )
                        },
                    )
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                let mut resident_backend = active_kernel.resident_callback_backend();
                #[cfg(feature = "term-heap-kernel-migration")]
                let term_context = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let resident_ops = ResidentOps::bind_callbacks(
                    &mut resident_backend,
                    Some(CurrentResident::new(&erl_pid, &current_pid_key)),
                );
                #[cfg(feature = "term-heap-kernel-migration")]
                let resident_ops = ResidentOps::bind_callbacks_with_current_heap(
                    &mut resident_backend,
                    CurrentResident::new(&erl_pid, &current_pid_key),
                    &term_context,
                );
                let mut proc_ctx = ProcessBifCtx {
                    resident_ops,
                    #[cfg(feature = "term-heap-kernel-migration")]
                    term_context: Some(&term_context),
                    #[cfg(feature = "term-heap-kernel-migration")]
                    lexical_semantics: None,
                    services: (&process_services).into(),
                    #[cfg(feature = "term-heap-kernel-migration")]
                    vm_registries: Some(slot.env.vm_registries.as_ref()),
                    // Install the running process's stable identity (OTP `c_p`
                    // analog) once per slot: the pid (borrowed -- the scheduler
                    // owns it for the slot) plus its packed local key, which the
                    // hot receive/send ops read through short table-mediated
                    // borrows instead of re-deriving. A scheduled process is
                    // always local, so its key is always present.
                    current_process: Some(CurrentProcessSlot {
                        pid: &erl_pid,
                        key: &current_pid_key,
                    }),
                    process_bif_table: &slot.env.bifs.process_bif_table,
                    native_entry_lookup: Some(slot.env.as_ref()),
                    atom_table: &slot.env.atom_table,
                    prepared_code: Arc::clone(&slot.env.vm_registries.prepared_code),
                    code_load_epoch: Arc::clone(&slot.env.code_load_epoch),
                    // Seed from the per-scheduler scratch (mem::take leaves an empty
                    // Vec in its place) so the slot reuses the prior slot's capacity
                    // instead of reallocating from zero. The drained buffer is handed
                    // back at the post-dispatch wakeup loops below.
                    wakeups: slot.take_default_message_wakes(),
                    signal_wakeups: slot.take_default_signal_wakes(),
                    #[cfg(feature = "term-heap-kernel-migration")]
                    resident_ets_registry: Some(Arc::clone(&slot.env.resident_ets_registry)),
                    // Dispatch snapshot for this slot. Refreshed from the module
                    // registry only when code loading/purge bumped the generation.
                    module_table: Some(module_table),
                    code_server: Some(Arc::clone(&slot.env.code_server)),
                    code_path: Some(Arc::clone(&slot.env.code_path)),
                    code_service: Some(Arc::clone(slot.code_service)),
                    // Both arms are spelled out. The field is unconditional in
                    // `dreamvm-interp` precisely because this literal cannot
                    // `cfg` on that crate's `test-observability`; leaving the
                    // `not(...)` arm off would reintroduce the missing-field
                    // build break whenever a dependent enables the interpreter's
                    // observability without the scheduler's.
                    #[cfg(feature = "test-observability")]
                    code_service_observation: Some(Arc::clone(&slot.env.code_service_observation)),
                    #[cfg(not(feature = "test-observability"))]
                    code_service_observation: None,
                    deleted_modules: std::mem::take(slot.deleted_modules_scratch),
                    init_args: Some(init_args_arc),
                    init_started_gate: Arc::clone(&slot.env.init_started_gate),
                    // Port BIF dispatch: wire the port table so open_port/2,
                    // port_command/2, port_close/1, port_connect/2, and
                    // port_info/1,2 reach the scheduler's PortTable.
                    port_table: Some(&mut slot.io.port_table),
                    halt_request: Some(&mut slot.io.pending_halt),
                    // Fresh each slot. `maybe_arm_halt_drain` sets this when
                    // an `erlang:halt` flush-drain call must stop its caller at the
                    // halt site; the interp intercept consumes it within the slot.
                    halt_caller: false,
                    persistent_term_table: Some(Arc::clone(&slot.env.persistent_term_table)),
                    native_imports: Some(Arc::clone(&slot.env.native_imports)),
                    running_slot: Some(running_slot),
                    scheduler_info: Some(SchedulerInfo {
                        // The scheduler count comes from the shared environment,
                        // so every worker reports the same configured total. The
                        // id comes from this scheduler's one-based identity.
                        scheduler_count,
                        // The mutable online count `erlang:system_flag(
                        // schedulers_online, N)` stores on `VmRegistries`.
                        // Snapshotted per slot so a change on an earlier slot is
                        // visible to `system_info(schedulers_online)` on this one.
                        // Equals `scheduler_count` on a fully-online VM (boot
                        // default). Clamped to the total defensively.
                        online_count: slot
                            .env
                            .vm_registries
                            .online_schedulers
                            .load(std::sync::atomic::Ordering::Relaxed)
                            .min(scheduler_count as usize)
                            as u32,
                        scheduler_id: slot.id.get(),
                        // OTP reports `smp_support` at every scheduler count,
                        // including `+S 1`, because SMP has been mandatory since
                        // OTP 21
                        // (`erl_bif_info.c:3249`, `BIF_RET(am_true)` with no count
                        // guard). `multi_scheduling` likewise reports OTP's enabled
                        // default.
                        smp_support: true,
                        dist_buf_busy_limit: slot
                            .env
                            .dist_buf_busy_limit
                            .load(std::sync::atomic::Ordering::Relaxed),
                    }),
                };
                // Wall-clock the dispatch slot only when an enabled observability
                // feature consumes the span.
                let slot_start = slot_timing_on.then(std::time::Instant::now);
                // Publish the running pid so blocking-I/O and resource BIFs
                // can attribute newly created socket/TLS/resource handles to
                // their owner process. The VM-global Arc<AsyncBifVmState> is
                // installed once by install_vm_globals; this lightweight call
                // only updates the per-slot PID thread-local + executing bit,
                // avoiding the per-slot Arc::clone + drop cycle.
                let current_pid = erl_pid.clone();
                async_bif::set_slot_pid_only(slot.async_bif_vm_state, current_pid.clone());
                resource_registry::set_current_process(current_pid);
                // Pre-seed `dispatch_module` with the task's Arc on the first slot
                // so `Dispatcher::new` takes the `Some(saved)` path and reuses the
                // shared Arc instead of creating a new one via `Arc::new(module.clone())`.
                // On resume slots the dispatcher already saved its Arc into
                // `dispatch_module` on park, so this is a no-op.
                task.interp
                    .seed_activated_dispatch_module(Arc::clone(&task.module));
                // Pre-seed the process's BIF-table handle with a clone of the
                // scheduler's single shared `Arc<BifTable>` (an O(1) refcount bump).
                // Without this, `Dispatcher::new` would deep-clone the whole
                // `(String, String, u32)`-keyed dispatch map into a per-process
                // `Arc` on the first slot -- ~126 kB of heap PER PROCESS, the
                // dominant per-process RSS component in the retired
                // predecessor to scripts/perf-process-density.py.
                // OTP's BIF surface is global code, not per-process state; sharing
                // one Arc is the faithful analog.
                if task.interp.bif_table.is_none() {
                    task.interp.bif_table = Some(Arc::clone(&slot.env.bifs.bif_table));
                }
                let outcome = Dispatcher::new(
                    &mut task.interp,
                    task.module.as_ref(),
                    &slot.env.bifs.bif_table,
                    Some(&mut proc_ctx),
                )
                .run();
                resource_registry::clear_current_process();
                async_bif::clear_slot_pid_only(slot.async_bif_vm_state);
                // Store elapsed as Duration for sub-ms precision comparison.
                let slot_elapsed = slot_start.map(|start| start.elapsed());
                let wakeups = proc_ctx.wakeups;
                let signal_wakeups = proc_ctx.signal_wakeups;
                // Code publication commits directly through the VM-owned
                // ModuleRegistry. Only delete requests remain process-local
                // until this slot boundary.
                let deleted_modules = std::mem::take(&mut proc_ctx.deleted_modules);
                (
                    outcome,
                    wakeups,
                    signal_wakeups,
                    deleted_modules,
                    slot_elapsed,
                )
                }
                };
                #[cfg(feature = "term-heap-kernel-migration")]
                if !matches!(
                    &iteration_result,
                    Err(InterpError::LexicalSemanticWorkspaceRequested { .. })
                        | Err(InterpError::LexicalSemanticService { .. })
                        | Err(InterpError::LexicalSemanticRootRequested { .. })
                        | Err(InterpError::MapUpdateSettlementRequested { .. })
                        | Err(InterpError::SelectedTraceSemanticService { .. })
                ) && !task.has_active_lexical_semantic_workspace()
                {
                    let _ = active_kernel.complete_lexical_semantic_service();
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                if task.interp.has_active_resident_receive_candidate()
                    && !matches!(
                        &iteration_result,
                        Err(InterpError::ResidentReceiveRemovalRequested { .. })
                            | Err(InterpError::ResidentReceiveFailed(_))
                            | Err(InterpError::LexicalSemanticWorkspaceRequested { .. })
                            | Err(InterpError::LexicalSemanticService { .. })
                            | Err(InterpError::LexicalSemanticRootRequested { .. })
                            | Err(InterpError::MapUpdateSettlementRequested { .. })
                            | Err(InterpError::SelectedTraceSemanticService { .. })
                    )
                {
                    selected_receive_removal_retry.replace(Some((erl_pid.clone(), 0)));
                } else if !task.interp.has_active_resident_receive_candidate() {
                    let _ = active_kernel.complete_receive_removal_service();
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                match iteration_result {
                    Err(InterpError::LexicalSemanticWorkspaceRequested { resume_ip }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let attempt = match task.try_prepare_lexical_semantic_workspace() {
                            Ok(()) => 0,
                            Err(dreamvm_term::PreparedLexicalSemanticWorkspaceRejection::Allocation) => {
                                active_kernel
                                    .lexical_semantic_service_attempt()
                                    .unwrap_or(0)
                                    .saturating_add(1)
                                    .max(1)
                            }
                            Err(rejection) => {
                                task.finish_lexical_semantic_instruction();
                                let _ = active_kernel.complete_lexical_semantic_service();
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                let _ = rejection;
                                continue;
                            }
                        };
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_lexical_semantic_retry
                            .replace(Some((erl_pid.clone(), attempt)));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Err(InterpError::LexicalSemanticRootRequested {
                        resume_ip: _,
                        mut admission,
                    }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                        let root_plan = RootCountPlan::running(
                            active_kernel.process(),
                            &task.interp,
                            x_extent,
                            y_extent,
                        );
                        let fulfilled = active_kernel.with_running_root_inventory(
                            task,
                            x_extent,
                            y_extent,
                            root_plan,
                            |term_lease, inventory| {
                                inventory.fulfill_lexical_semantic_root(
                                    &mut heap_scope,
                                    term_lease,
                                    &mut admission,
                                )
                            },
                        );
                        let allocation_retry = match fulfilled {
                            Ok(Ok(())) => match task
                                .interp
                                .finish_resident_lexical_semantic_root(admission)
                            {
                                Ok(()) => false,
                                Err(_) => {
                                    task.interp.finish_resident_lexical_semantic();
                                    task.finish_lexical_semantic_instruction();
                                    let _ = active_kernel.complete_lexical_semantic_service();
                                    active_kernel.install_running_resident_transaction_failure(
                                        task,
                                        &mut heap_scope,
                                    );
                                    continue;
                                }
                            },
                            Ok(Err(
                                dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                    dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                                ),
                            )) => {
                                let _ = task
                                    .interp
                                    .cancel_resident_lexical_semantic_root(admission);
                                true
                            }
                            Ok(Err(_)) | Err(_) => {
                                let _ = task
                                    .interp
                                    .cancel_resident_lexical_semantic_root(admission);
                                task.interp.finish_resident_lexical_semantic();
                                task.finish_lexical_semantic_instruction();
                                let _ = active_kernel.complete_lexical_semantic_service();
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                        };
                        let attempt = if allocation_retry {
                            active_kernel
                                .lexical_semantic_service_attempt()
                                .unwrap_or(0)
                                .saturating_add(1)
                                .max(1)
                        } else {
                            0
                        };
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_lexical_semantic_retry
                            .replace(Some((erl_pid.clone(), attempt)));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Err(InterpError::LexicalSemanticService { resume_ip: _, allocation_retry }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let attempt = if allocation_retry {
                            active_kernel
                                .lexical_semantic_service_attempt()
                                .unwrap_or(0)
                                .saturating_add(1)
                                .max(1)
                        } else {
                            0
                        };
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_lexical_semantic_retry.replace(Some((
                            erl_pid.clone(),
                            attempt,
                        )));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Err(InterpError::SelectedTraceSemanticService { resume_ip: _, allocation_retry }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let allocation_retry = if let Some(request) = task.interp.selected_call_trace_source_request() {
                            match active_kernel.settle_running_selected_call_trace_source(task, &mut heap_scope, &request) {
                                Ok(None) => continue,
                                Ok(Some(allocation_retry)) => allocation_retry,
                                Err(failure) => {
                                    break (
                                        Err(InterpError::SelectedCallTraceEmissionFailed(failure)),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        std::mem::take(slot.deleted_modules_scratch),
                                        iteration_elapsed.map(|_| operand_materialization_elapsed),
                                    );
                                }
                            }
                        } else { allocation_retry };
                        let attempt = if allocation_retry {
                            active_kernel
                                .lexical_semantic_service_attempt()
                                .unwrap_or(0)
                                .saturating_add(1)
                                .max(1)
                        } else {
                            0
                        };
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_lexical_semantic_retry.replace(Some((
                            erl_pid.clone(),
                            attempt,
                        )));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Err(InterpError::LexicalSemanticFailure(_)) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let _ = task.interp.abort_active_map_update_semantic_failure();
                        task.interp.finish_resident_lexical_semantic();
                        task.finish_lexical_semantic_instruction();
                        let _ = active_kernel.complete_lexical_semantic_service();
                        active_kernel.install_running_resident_transaction_failure(
                            task,
                            &mut heap_scope,
                        );
                        continue;
                    }
                    Err(InterpError::ResidentReceiveService {
                        resume_ip: _,
                        allocation_retry,
                    }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let attempt = if allocation_retry {
                            active_kernel
                                .receive_removal_service_attempt()
                                .unwrap_or(0)
                                .saturating_add(1)
                                .max(1)
                        } else {
                            0
                        };
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_receive_removal_retry
                            .replace(Some((erl_pid.clone(), attempt)));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Ok(return_value) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.detach_running_owned_term(
                            task,
                            &mut heap_scope,
                            return_value,
                        ) {
                            Ok(detached) => {
                                owned_return_value = Some(detached);
                                break (
                                    Ok(return_value),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Err(_) => {
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                        }
                    }
                    Err(InterpError::OperandMaterializationRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_operand_materialization(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::Operand(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::OperandMaterializationFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::GetMapElementsSettlementRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_get_map_elements_settlement(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            crate::process_kernel::RunningGetMapElementsSettlement::Installed => {
                                continue;
                            }
                            crate::process_kernel::RunningGetMapElementsSettlement::Retry => {
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningGetMapElementsSettlement::Fatal(
                                failure,
                            ) => {
                                break (
                                    Err(InterpError::GetMapElementsSettlementFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::MapUpdateSettlementRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.settle_running_map_update(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            crate::process_kernel::RunningMapUpdateSettlement::Continue => {
                                continue;
                            }
                            crate::process_kernel::RunningMapUpdateSettlement::Completed => {
                                task.finish_lexical_semantic_instruction();
                                let _ = active_kernel.complete_lexical_semantic_service();
                                continue;
                            }
                            crate::process_kernel::RunningMapUpdateSettlement::Retry {
                                allocation_retry,
                            } => {
                                let attempt = if allocation_retry {
                                    active_kernel
                                        .lexical_semantic_service_attempt()
                                        .unwrap_or(0)
                                        .saturating_add(1)
                                        .max(1)
                                } else {
                                    0
                                };
                                active_kernel.process_mut().status = ProcessStatus::Waiting;
                                selected_lexical_semantic_retry
                                    .replace(Some((erl_pid.clone(), attempt)));
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            crate::process_kernel::RunningMapUpdateSettlement::ExceptionFatal(
                                _failure,
                            ) => {
                                task.finish_lexical_semantic_instruction();
                                let _ = active_kernel.complete_lexical_semantic_service();
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                            crate::process_kernel::RunningMapUpdateSettlement::Fatal(failure) => {
                                task.finish_lexical_semantic_instruction();
                                let _ = active_kernel.complete_lexical_semantic_service();
                                break (
                                    Err(InterpError::MapUpdateSettlementFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::WritableConstructionSettlementRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.settle_running_writable_construction(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            crate::process_kernel::RunningWritableConstructionSettlement::Installed => {
                                continue;
                            }
                            crate::process_kernel::RunningWritableConstructionSettlement::RetryPhaseOne(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::WritableConstruction(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningWritableConstructionSettlement::RetryException(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::WritableConstructionException(
                                        request,
                                    ),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningWritableConstructionSettlement::Fatal(failure) => {
                                break (
                                    Err(failure),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::WritableInitializationRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_writable_initialization(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            crate::process_kernel::RunningWritableInitialization::Installed => continue,
                            crate::process_kernel::RunningWritableInitialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::WritableInitialization(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningWritableInitialization::Fatal(failure) => {
                                break (
                                    Err(failure),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::ListDeconstructionRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_list_deconstruction(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::ListDeconstruction(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::ListDeconstructionFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::TupleElementProjectionRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_tuple_element_projection(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::TupleElement(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::TupleElementProjectionFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::UpdateRecordMaterializationRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_update_record_materialization(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::UpdateRecord(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::UpdateRecordMaterializationFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::PersistentTermSettlementRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_persistent_term_settlement(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::PersistentTerm(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::PersistentTermSettlementFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::EtsSettlementRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_ets_settlement(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization =
                                    Some(PendingResidentMaterialization::Ets(request));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::EtsSettlementFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::ResidentNifInitSettlementRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.settle_running_resident_nif_init(
                            task,
                            &mut heap_scope,
                            &slot.env.code_server,
                            request,
                        ) {
                            crate::process_kernel::RunningResidentNifInitSettlement::ResultReady(request) => {
                                match active_kernel.install_running_resident_stateless_bif(
                                    task,
                                    &mut heap_scope,
                                    &slot.env.bifs.bif_table,
                                    request,
                                ) {
                                    RunningResidentMaterialization::Installed => continue,
                                    RunningResidentMaterialization::Retry(request) => {
                                        task.pending_resident_materialization = Some(
                                            PendingResidentMaterialization::StatelessBif(request),
                                        );
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            std::mem::take(slot.deleted_modules_scratch),
                                            iteration_elapsed.map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    RunningResidentMaterialization::Fatal(failure) => {
                                        break (
                                            Err(InterpError::StatelessBifDispatchFailed(failure)),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            std::mem::take(slot.deleted_modules_scratch),
                                            iteration_elapsed.map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                }
                            }
                            crate::process_kernel::RunningResidentNifInitSettlement::Retry {
                                request,
                                allocation_retry: _,
                            } => {
                                task.pending_resident_materialization =
                                    Some(PendingResidentMaterialization::NifInit(request));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningResidentNifInitSettlement::Send(
                                pending,
                            ) => {
                                task.pending_resident_materialization =
                                    Some(PendingResidentMaterialization::Send(pending));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningResidentNifInitSettlement::Fatal(
                                failure,
                            ) => {
                                break (
                                    Err(InterpError::ResidentNifInitSettlementFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::SelectValMaterializationRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_select_val_materialization(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::SelectVal(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::SelectValMaterializationFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::PutRecordMaterializationRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_put_record_materialization(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::PutRecord(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::PutRecordMaterializationFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::ModuleInfoMaterializationRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_module_info_materialization(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::ModuleInfo(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::ModuleInfoMaterializationFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::SelectedTracePatternSourceRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_selected_trace_pattern_source(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::TracePatternSource(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::SelectedTracePatternSourceFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::SelectedCallTraceEmissionRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.publish_running_selected_call_trace(
                            task,
                            &mut slot.io.port_table,
                            crate::task::PendingResidentCallTrace::new(request),
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization =
                                    Some(PendingResidentMaterialization::CallTrace(request));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::SelectedCallTraceEmissionFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::SelectedSendRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let pending = crate::task::PendingResidentSend::BeamUnprepared { request };
                        match active_kernel.settle_running_selected_send(
                            task,
                            &mut heap_scope,
                            &mut slot.io.port_table,
                            pending,
                        ) {
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamContinue,
                            ) => continue,
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamYield,
                            ) => {
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::RuntimeDebuggerContinue,
                            ) => unreachable!(
                                "a BEAM send request cannot settle a runtime debugger send"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::MailboxAwaitStarted,
                            ) => unreachable!(
                                "a BEAM send request cannot settle a mailbox-await start"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::NativeFiber(_),
                            ) => unreachable!("a BEAM send request cannot settle a native fiber"),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::RustHostComplete,
                            ) => unreachable!("a BEAM send request cannot settle a RustHost reply"),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::RustlerNifComplete,
                            ) => unreachable!("a BEAM send request cannot settle a Rustler NIF"),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::NifInitContinue(_),
                            ) => unreachable!("a BEAM send request cannot settle NIF init"),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::InetControl(_),
                            ) => unreachable!(
                                "a BEAM send request cannot settle an inet owner transfer"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Retry(
                                pending,
                            ) => {
                                task.pending_resident_materialization =
                                    Some(PendingResidentMaterialization::Send(pending));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningResidentSendSettlement::Fatal(
                                failure,
                            ) => {
                                break (
                                    Err(InterpError::SelectedSendFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::RuntimeDebuggerSendRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let pending =
                            crate::task::PendingResidentSend::RuntimeDebuggerUnprepared { request };
                        match active_kernel.settle_running_selected_send(
                            task,
                            &mut heap_scope,
                            &mut slot.io.port_table,
                            pending,
                        ) {
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::RuntimeDebuggerContinue,
                            ) => continue,
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamContinue,
                            ) => unreachable!(
                                "a runtime debugger send cannot settle a BEAM send"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamYield,
                            ) => unreachable!(
                                "a runtime debugger send cannot settle a BEAM send"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::MailboxAwaitStarted,
                            ) => unreachable!(
                                "a runtime debugger send cannot settle a mailbox-await start"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::NativeFiber(_),
                            ) => unreachable!(
                                "a runtime debugger send cannot settle a native fiber"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::RustHostComplete,
                            ) => unreachable!(
                                "a runtime debugger send cannot settle a RustHost reply"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::RustlerNifComplete,
                            ) => unreachable!(
                                "a runtime debugger send cannot settle a Rustler NIF"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::NifInitContinue(_),
                            ) => unreachable!(
                                "a runtime debugger send cannot settle NIF init"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::InetControl(_),
                            ) => unreachable!(
                                "a runtime debugger send cannot settle an inet owner transfer"
                            ),
                            crate::process_kernel::RunningResidentSendSettlement::Retry(pending) => {
                                task.pending_resident_materialization =
                                    Some(PendingResidentMaterialization::Send(pending));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningResidentSendSettlement::Fatal(failure) => {
                                break (
                                    Err(InterpError::SelectedSendFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::ResidentReceiveRemovalRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let pending = crate::task::PendingResidentReceiveRemoval::Unprepared {
                            request,
                        };
                        match active_kernel.settle_running_resident_receive_removal(
                            task,
                            &mut heap_scope,
                            pending,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(pending) => {
                                let attempt = active_kernel
                                    .receive_removal_service_attempt()
                                    .unwrap_or(0)
                                    .saturating_add(1)
                                    .max(1);
                                selected_receive_removal_retry
                                    .replace(Some((erl_pid.clone(), attempt)));
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::ReceiveRemoval(pending),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                task.interp.abort_resident_receive_candidate();
                                let _ = active_kernel.complete_receive_removal_service();
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                let _ = failure;
                                continue;
                            }
                        }
                    }
                    Err(InterpError::ResidentReceiveFailed(_)) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        task.interp.abort_resident_receive_candidate();
                        let _ = active_kernel.complete_receive_removal_service();
                        active_kernel.install_running_resident_transaction_failure(
                            task,
                            &mut heap_scope,
                        );
                        continue;
                    }
                    Err(InterpError::ResidentExceptionMaterializationRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_resident_exception_materialization(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            crate::process_kernel::RunningResidentExceptionMaterialization::Installed => {
                                continue;
                            }
                            crate::process_kernel::RunningResidentExceptionMaterialization::Retry => {
                                unreachable!(
                                    "writable exception retries stay inside their settlement token"
                                );
                            }
                            crate::process_kernel::RunningResidentExceptionMaterialization::Fatal(_) => {
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                        }
                    }
                    Err(InterpError::StatelessBifDispatchRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_resident_stateless_bif(
                            task,
                            &mut heap_scope,
                            &slot.env.bifs.bif_table,
                            request,
                        ) {
                            RunningResidentMaterialization::Installed => continue,
                            RunningResidentMaterialization::Retry(request) => {
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::StatelessBif(request),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            RunningResidentMaterialization::Fatal(failure) => {
                                break (
                                    Err(InterpError::StatelessBifDispatchFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                    }
                    Err(InterpError::ProcessBifSettlementReady { completion }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let (call, invocation, effect) = completion.into_parts();
                        match active_kernel.settle_running_process_bif_with_services(
                            task,
                            &mut heap_scope,
                            &slot.env.bifs.process_bif_table,
                            &mut slot.io.port_table,
                            call,
                            invocation,
                            effect,
                            Arc::clone(slot.code_service),
                        ) {
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::Continue) => continue,
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::TraceDelivered(start)) => {
                                slot.io.commit_trace_delivered_start(start);
                                continue;
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::PostpublicationIncident(
                                containment,
                            )) => {
                                let result = OwnedTerm::portable_nil();
                                let completion = PendingActiveBeamCompletion::new(
                                    erl_pid.clone(),
                                    result,
                                    PostBeamSlotEffect::None,
                                );
                                active_kernel.contain_running_process_bif_postpublication(
                                    task,
                                    &mut heap_scope,
                                    containment,
                                    completion,
                                );
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::Trap {
                                call,
                                future,
                                publication,
                            }) => {
                                slot.finish_pending_fiber_bootstrap(&active_kernel, &erl_pid);
                                if let Err((_failure, call)) =
                                    task.interp.arm_direct_process_bif_trap(call)
                                {
                                    drop(call);
                                    if let Err(incident) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(future)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                    active_kernel.install_running_resident_transaction_failure(
                                        task,
                                        &mut heap_scope,
                                    );
                                    continue;
                                }
                                if let Err(future) = active_kernel
                                    .install_pending_direct_process_bif_trap(&erl_pid, future)
                                {
                                    assert!(
                                        task.interp.abort_parked_direct_process_bif_trap(),
                                        "a refused direct process-BIF future retains its armed continuation"
                                    );
                                    if let Err(incident) = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| drop(future)),
                                    ) {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                    active_kernel.install_running_resident_transaction_failure(
                                        task,
                                        &mut heap_scope,
                                    );
                                    continue;
                                }
                                match active_kernel
                                    .commit_running_selected_process_bif_effect(publication)
                                {
                                    crate::process_kernel::RunningSelectedProcessBifEffectCommit::Committed => {
                                        finish_slot!(RunResult::Waiting(erl_pid));
                                    }
                                    crate::process_kernel::RunningSelectedProcessBifEffectCommit::TraceDelivered(start) => {
                                        slot.io.commit_trace_delivered_start(start);
                                        finish_slot!(RunResult::Waiting(erl_pid));
                                    }
                                    crate::process_kernel::RunningSelectedProcessBifEffectCommit::PostpublicationIncident(
                                        containment,
                                    ) => {
                                        let result = OwnedTerm::portable_nil();
                                        let completion = PendingActiveBeamCompletion::new(
                                            erl_pid.clone(),
                                            result,
                                            PostBeamSlotEffect::None,
                                        );
                                        active_kernel.contain_running_process_bif_postpublication(
                                            task,
                                            &mut heap_scope,
                                            containment,
                                            completion,
                                        );
                                        finish_slot!(RunResult::Waiting(erl_pid));
                                    }
                                }
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::MailboxAwait {
                                call,
                                start,
                            }) => {
                                let pending = active_kernel
                                    .seed_running_selected_mailbox_await_start(call, start);
                                task.pending_resident_materialization = Some(
                                    PendingResidentMaterialization::MailboxAwaitStart(pending),
                                );
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::Yield {
                                resume_ip: _,
                            }) => {
                                finish_slot!(RunResult::Yielded(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                                resume_ip,
                            }) => {
                                break (
                                    Err(InterpError::Yielded { resume_ip }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::SelfGcYield {
                                resume_ip,
                            }) => {
                                break (
                                    Err(InterpError::Yielded { resume_ip }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Err(_) => {
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                        }
                    }
                    Err(InterpError::ResidentPortSettlementRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let Ok(handle) = tokio::runtime::Handle::try_current() else {
                            if let Err(payload) = request.retire() {
                                crate::host_attachment::retire_panic_contained(payload);
                            }
                            active_kernel.install_running_resident_transaction_failure(
                                task,
                                &mut heap_scope,
                            );
                            continue;
                        };
                        // A selected port trap may now be installed and its
                        // dormant lower effect committed inside the borrowed
                        // settlement frame. Retire any bootstrap marker before
                        // entering that frame so no later fallible scheduler
                        // preparation follows trap publication.
                        slot.finish_pending_fiber_bootstrap(&active_kernel, &erl_pid);
                        let module = task
                            .interp
                            .current_dispatch_activated_module()
                            .unwrap_or(task.module.as_ref());
                        let profile_mfa = selected_profile_mfa_at_ip(module, task.interp.ip);
                        match active_kernel.settle_running_direct_port_call(
                            task,
                            &mut heap_scope,
                            &mut slot.io.port_table,
                            &handle,
                            &slot.env.vm_registries,
                            &mut *slot.pending_profile_events,
                            profile_mfa,
                            request,
                        ) {
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::Continue) => {
                                continue;
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::ProfiledContinue {
                                resume_ip,
                            }) => {
                                break (
                                    Err(InterpError::Yielded { resume_ip }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::PostpublicationIncident(
                                containment,
                            )) => {
                                let result = OwnedTerm::portable_nil();
                                let completion = PendingActiveBeamCompletion::new(
                                    erl_pid.clone(),
                                    result,
                                    PostBeamSlotEffect::None,
                                );
                                active_kernel.contain_running_process_bif_postpublication(
                                    task,
                                    &mut heap_scope,
                                    containment,
                                    completion,
                                );
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::Trap {
                                request,
                                future,
                            }) => {
                                if !active_kernel.install_pending_trap(&erl_pid, future) {
                                    let retired = task.interp.abort_direct_port_call(request);
                                    if let Err(payload) = retired {
                                        crate::host_attachment::retire_panic_contained(payload);
                                    }
                                    active_kernel.install_running_resident_transaction_failure(
                                        task,
                                        &mut heap_scope,
                                    );
                                    continue;
                                }
                                task.interp.finish_direct_port_trap(request);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::TrapInstalled) => {
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(_) => {
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                        }
                    }
                    Err(InterpError::ProcessBifPrepublicationFailed { failure: _ }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        active_kernel.install_running_resident_transaction_failure(
                            task,
                            &mut heap_scope,
                        );
                        continue;
                    }
                    Err(InterpError::ResidentPortPrepublicationFailed { failure: _ }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        active_kernel.install_running_resident_transaction_failure(
                            task,
                            &mut heap_scope,
                        );
                        continue;
                    }
                    Err(InterpError::ResidentIntrospectServiceBoundary) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        let resume_target = active_kernel
                            .process()
                            .pending_selected_introspect_requires_resume();
                        let observed_status = active_kernel
                            .process()
                            .pending_selected_introspect_observed_status()
                            .expect("accepted introspection retains its pre-service holder");
                        match active_kernel
                            .complete_running_selected_introspect(task, &mut heap_scope)
                        {
                            Ok(Some(completion)) => {
                                selected_introspect_retirement
                                    .replace(Some((erl_pid.clone(), completion)));
                                if resume_target {
                                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                                    active_kernel.with_resident_ops(
                                        &mut heap_scope,
                                        |residents| {
                                            let _ = residents.publish_pending_trap(&erl_pid);
                                        },
                                    );
                                } else {
                                    active_kernel.process_mut().status = observed_status;
                                }
                                if !active_kernel.process().pending_introspect_is_empty() {
                                    selected_system_task_retry.replace(Some(erl_pid.clone()));
                                }
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(None) => {
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                            Err(
                                crate::process_kernel::SelectedIntrospectTargetBuildFailure::Retry,
                            ) => {
                                active_kernel.process_mut().status = if resume_target {
                                    ProcessStatus::Waiting
                                } else {
                                    observed_status
                                };
                                selected_system_task_retry.replace(Some(erl_pid.clone()));
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(
                                crate::process_kernel::SelectedIntrospectTargetBuildFailure::Fatal,
                            ) => {
                                let result = OwnedTerm::portable_small(0)
                                    .expect("zero belongs to the portable small domain");
                                let completion = PendingActiveBeamCompletion::new(
                                    erl_pid.clone(),
                                    result,
                                    PostBeamSlotEffect::None,
                                );
                                if active_kernel
                                    .exit(
                                        task,
                                        &mut heap_scope,
                                        crate::process_kernel::ActiveSelectedExitReason::from_owned(
                                            OwnedTerm::portable_atom(erly_symbols::Atom::known(
                                                "system_limit",
                                            )),
                                        ),
                                        completion,
                                    )
                                    .is_err()
                                {
                                    // Keep the accepted request as the service
                                    // barrier until owner-exit preparation can
                                    // conserve its reply and source carrier.
                                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                                    selected_system_task_retry.replace(Some(erl_pid.clone()));
                                }
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(
                                crate::process_kernel::SelectedIntrospectTargetBuildFailure::Contained(
                                    _,
                                ),
                            ) => unreachable!(
                                "running introspection settles incidents after the active lease"
                            ),
                        }
                    }
                    Err(InterpError::ResidentIntrospectAdmissionFailed) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        // The boxed request remains at the exact Inbox front.
                        // Park this user slice while the purpose-bound Service
                        // nomination retries both holder reservations.
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_system_task_retry.replace(Some(erl_pid.clone()));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Err(InterpError::ResidentInternalSystemTaskAdmissionFailed) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        // The boxed task remains at the exact Inbox front.
                        // Park the user slice while the purpose-bound Service
                        // nomination retries holder reservation.
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_system_task_retry.replace(Some(erl_pid.clone()));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Err(InterpError::ResidentInternalSystemTaskServiceBoundary) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        // The accepted internal CPC is the exact signal-stream
                        // cutoff. Park before user code and service it before a
                        // later public system-task suffix can be admitted.
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_system_task_retry.replace(Some(erl_pid.clone()));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Err(InterpError::ResidentSignalServiceBoundary) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        // The interpreter only observed that the resident
                        // signal prefix is nonempty. Restore the resident and
                        // nominate its owner Service before the same IP may be
                        // dispatched again; no signal payload or mailbox token
                        // crosses this boundary.
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        selected_signal_service.replace(Some(erl_pid.clone()));
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    Err(InterpError::ResidentExceptionUnwindRequested { request }) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        match active_kernel.install_running_resident_exception_unwind(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            Ok(dreamvm_interp::ResidentExceptionUnwindDisposition::Caught(
                                exception_from,
                            )) => match exception_from {
                                None => continue,
                                Some(terminal) => {
                                    task.pending_resident_materialization = Some(
                                        PendingResidentMaterialization::ExceptionFrom(
                                            crate::task::PendingResidentExceptionFromSequence::caught(
                                                erl_pid.clone(),
                                                terminal,
                                            ),
                                        ),
                                    );
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        std::mem::take(slot.deleted_modules_scratch),
                                        iteration_elapsed
                                            .map(|_| operand_materialization_elapsed),
                                    );
                                }
                            },
                            Ok(dreamvm_interp::ResidentExceptionUnwindDisposition::Uncaught(
                                terminal,
                            )) => {
                                if terminal.has_exception_from_marks() {
                                    task.pending_resident_materialization = Some(
                                        PendingResidentMaterialization::ExceptionFrom(
                                            crate::task::PendingResidentExceptionFromSequence::uncaught(
                                                erl_pid.clone(),
                                                terminal,
                                            ),
                                        ),
                                    );
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        std::mem::take(slot.deleted_modules_scratch),
                                        iteration_elapsed
                                            .map(|_| operand_materialization_elapsed),
                                    );
                                }
                                break (
                                    Err(InterpError::ResidentExceptionUncaughtReady { terminal }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    std::mem::take(slot.deleted_modules_scratch),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Err(_) => {
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                        }
                    }
                    Err(InterpError::ResidentExceptionReady) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        continue;
                    }
                    Err(InterpError::ResidentYieldingBifReady) => {
                        slot.restore_default_message_wakes(iteration_wakeups);
                        slot.restore_default_signal_wakes(iteration_signal_wakeups);
                        *slot.deleted_modules_scratch = iteration_deleted_modules;
                        if let Some(elapsed) = iteration_elapsed {
                            operand_materialization_elapsed += elapsed;
                        }
                        // The holder has transferred every argument root to the
                        // continuation. Resume it under this withdrawn slot;
                        // only its own Yielded step surrenders the scheduler.
                        continue;
                    }
                    other => {
                        break (
                            other,
                            iteration_wakeups,
                            iteration_signal_wakeups,
                            iteration_deleted_modules,
                            iteration_elapsed
                                .map(|elapsed| operand_materialization_elapsed + elapsed),
                        );
                    }
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                break (
                    iteration_result,
                    iteration_wakeups,
                    iteration_signal_wakeups,
                    iteration_deleted_modules,
                    iteration_elapsed,
                );
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            let result = match result {
                Err(InterpError::SelectedSendOptionsPending { resume_ip }) => {
                    Err(InterpError::Yielded { resume_ip })
                }
                result => result,
            };
            #[cfg(feature = "test-observability")]
            {
                let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                slot.authority_observation
                    .record_schedule_boundary(x_extent, y_extent);
            }
            let post_slot_trace_flags = task.interp.trace_flags;
            let post_slot_ip = task.interp.ip;
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let post_sched_trace_module =
                (post_slot_trace_flags & SCHED_TRACE_FLAGS != 0).then(|| Arc::clone(&task.module));
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let post_long_schedule_mfa = long_schedule_timing_on.then(|| {
                task.interp
                    .current_dispatch_activated_module()
                    .map(|module| {
                        mfa_term_at_ip(module, post_slot_ip, &slot.env.atom_table)
                    })
                    .unwrap_or_else(|| atom_undefined_from_table(&slot.env.atom_table))
            });
            #[cfg(feature = "term-heap-kernel-migration")]
            let mut post_long_schedule_mfa = long_schedule_timing_on.then(|| {
                task.interp
                    .current_dispatch_activated_module()
                    .and_then(|module| selected_system_monitor_mfa_at_ip(module, post_slot_ip))
            });
            // Module loads publish their exact activated owner through the
            // composite registry immediately. The interpreter removes a
            // same-slot reload from this deletion list, so every remaining
            // entry is an exact current-generation removal.
            for name in deleted_modules.drain(..) {
                slot.unregister_module(&name);
            }
            *slot.deleted_modules_scratch = deleted_modules;

            // msacc: the dispatch span (`slot_elapsed`, the `Dispatcher::run` call
            // bracketed by `slot_start`/`slot_start.elapsed()` above) is time
            // running BEAM code -- the `emulator` state.
            if msacc_on && let Some(slot_elapsed) = slot_elapsed {
                slot.msacc_acc.record(
                    dreamvm_bif_erlang::msacc::MsaccState::Emulator,
                    slot_elapsed.as_nanos() as u64,
                );
            }

            // Accumulate the per-process reduction counter, including budget
            // overshoot by the boundary operation.
            //
            // `fcalls` starts at `SLOT_BUDGET` (4000) and counts down by each
            // instruction's / BIF's cost. Reductions consumed this slot =
            // `SLOT_BUDGET - fcalls`. The final instruction or BIF of a slot can
            // overshoot the budget (a BIF charging more than the remaining `fcalls`
            // drives `fcalls` negative via `saturating_sub`), so `fcalls` may be < 0
            // at slot end. Do not clamp it: counting only `SLOT_BUDGET -
            // max(0, fcalls)` would silently drop the overshoot of the boundary op.
            //
            // OTP carries that overshoot into the reduction count: at schedule-out
            // `actual_reds = context_reds - reds` where `reds` (the leftover budget)
            // may be negative, so `actual_reds > context_reds` for an overshooting
            // boundary op (`erl_process.c:10437`; the same in the `calls = REDS_IN -
            // fcalls` normal-scheduler path, `erts_current_reductions`). DREAM
            // mirrors it by subtracting the raw (possibly negative) `fcalls`.
            //
            // Note this is *overshoot* carry-forward into the per-process reduction
            // tally, not per-slot budget carry: OTP refreshes the per-process budget
            // to a full `context_reds` on every schedule-in (`erl_process.c:10183`,
            // `reds = context_reds`), exactly as DREAM resets `fcalls = SLOT_BUDGET`
            // at slot entry. The reset is OTP-correct and stays; the clamp was the
            // sole divergence.
            // `i64` so a negative `fcalls` (overshoot) widens the spend past
            // `SLOT_BUDGET` rather than wrapping; the result is always >= 0
            // because `fcalls` only reaches < 0 after consuming the full budget.
            fold_slot_reductions!();

            // Emit the matching scheduler `running` trace at schedule-out.
            // Paired with the schedule-IN emit above: `{trace, Pid, out, MFA}` at
            // the schedule-OUT boundary (or `out_exiting` under the `exiting`
            // flag). The process's PCB is still live here -- `exit_process` runs
            // later in the result match below, so reading the trace flags + MFA
            // is valid even for a process that finished this slot. The MFA is the
            // function the process is suspended at (or `0` if unknown).
            // OTP: `trace_sched(p, ..., am_out, ...)` at context-out
            // (`erl_trace.c:703`). Keep this at the true schedule-out edge if
            // the loop changes.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if let Some(module) = post_sched_trace_module.as_ref()
                && let Some((tracer, exiting, mfa)) =
                    active_kernel.with_resident_ops(|residents| {
                        sched_trace_hook(residents, &erl_pid, module, post_slot_ip)
                    })
            {
                let what = if exiting { "out_exiting" } else { "out" };
                active_kernel.with_resident_ops(|residents| {
                    dreamvm_bif_erlang::trace::emit_sched_event(
                        residents, &erl_pid, &tracer, what, mfa,
                    );
                });
            }

            // system_profile(runnable_procs / scheduler) schedule-OUT hook.
            //
            // Paired with the schedule-IN emit above: `{profile, Pid, inactive,
            // {M,F,A}|0, Ts}` when the process *leaves the run queue* for a
            // non-runnable state (`profile_runnable_proc(p, am_inactive)`,
            // `erl_process.c:6817`/`7294`). OTP fires this only on the true
            // runnable->non-runnable transition; a process that merely exhausted its
            // reduction budget stays runnable and emits nothing.
            //
            // DREAM's non-runnable outcomes are everything EXCEPT a reduction-
            // exhaustion `Yielded` (which re-enqueues the process Runnable): parked
            // on receive (`WaitingForMessage` / `WaitingForTimeout`), trapped
            // (`Trapped` / `ApplyFunRequested` -> `TrapWaiting`), or terminating
            // (`Ok` return / uncaught `Exception`). So emit `inactive` -- and clear
            // the `profile_runnable` edge flag -- exactly when the slot did NOT end
            // on a `Yielded`, and only if the process was counted active (the flag
            // is set, paired with the schedule-IN `active`). The PCB / task is still
            // live here (exit_process and remove_task run later in the result
            // match), so reading the resume IP for the `where` MFA is valid even for
            // a process that finished its work this slot.
            // Self-drop (OTP `from == receiver`): the registered profiler never
            // receives an `inactive` about itslot. The flag is still cleared so a
            // later re-activation edge is detected cleanly, but no message is built.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if dreamvm_bif_erlang::system_profile::runnable_procs_active(
                &slot.env.vm_registries,
            )
                && !Self::is_system_profiler(&erl_pid, &slot.env.vm_registries)
            {
                #[cfg(feature = "term-heap-kernel-migration")]
                let stays_runnable = matches!(
                    result,
                    Err(InterpError::Yielded { .. })
                        | Err(InterpError::OperandMaterializationFailed(_))
                        | Err(InterpError::SelectValMaterializationFailed(_))
                );
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let stays_runnable = matches!(result, Err(InterpError::Yielded { .. }));
                if !stays_runnable && task.profile_runnable {
                    task.profile_runnable = false;
                    let module = task
                        .interp
                        .current_dispatch_activated_module()
                        .unwrap_or(task.module.as_ref());
                    let where_term = mfa_term_at_ip(module, task.interp.ip, &slot.env.atom_table);
                    let vm_registries = &slot.env.vm_registries;
                    active_kernel.with_resident_ops(|residents| {
                        dreamvm_bif_erlang::system_profile::emit_runnable_proc(
                            vm_registries,
                            residents,
                            &erl_pid,
                            "inactive",
                            where_term,
                        );
                    });
                }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let stays_runnable = matches!(
                    result,
                    Err(InterpError::Yielded { .. })
                        | Err(InterpError::OperandMaterializationFailed(_))
                        | Err(InterpError::SelectValMaterializationFailed(_))
                );
                if !stays_runnable && task.profile_runnable {
                    task.profile_runnable = false;
                    let module = task
                        .interp
                        .current_dispatch_activated_module()
                        .unwrap_or(task.module.as_ref());
                    let mfa = selected_profile_mfa_at_ip(module, task.interp.ip);
                    if let Some(event) =
                        dreamvm_bif_erlang::system_profile::selected_runnable_process_event(
                            &slot.env.vm_registries,
                            erl_pid.clone(),
                            false,
                            mfa,
                        )
                    {
                        slot.pending_profile_events.push(event);
                    }
                }
            }
            // The scheduler `inactive` edge is NOT emitted here (per process slot):
            // it fires only when the run queue drains and this scheduler thread parks
            // (the Drained arm above, OTP `sched_waiting`). A process scheduled out
            // that leaves other runnable work does not idle the scheduler, so no
            // `inactive` is due -- the scheduler stays active for the next slot.

            // Scheduler wall-time accumulation (`scheduler_wall_time`).
            //
            // When measurement is enabled, the dispatch slot span (`slot_elapsed`,
            // the `Dispatcher::run` call) is the scheduler's *active* (busy) time
            // for this slot -- the per-scheduler `ActiveTime` of
            // `statistics(scheduler_wall_time)`. We charge it both to this
            // scheduler's per-id active accumulator (the real multi-scheduler
            // `[{Id, Active, Total}]` shape) and to the global `active_us` mirror
            // that the single-scheduler `statistics(scheduler_wall_time)` interp
            // handler reads. `TotalTime` is wall-clock-since-enable, computed at
            // gather time from the shared epoch (NOT summed here), so utilisation =
            // Active/Total reflects the scheduler's busy fraction of wall time
            // rather than the always-1.0 active==total of summed slot spans.
            //
            // Disabled is one `Relaxed` bool load with no further work (OTP's
            // zero-cost-when-disabled contract). This mirrors OTP's
            // `sched_wall_time_change(esdp, 1 /* working */)` bracket around each
            // process context-switch.
            //
            // OTP source: `erts/emulator/beam/erl_process.c` (`sched_wall_time`).
            if sched_wall_time_on && let Some(slot_elapsed) = slot_elapsed {
                use std::sync::atomic::Ordering;
                let elapsed_us = slot_elapsed.as_micros() as u64;
                dreamvm_bif_erlang::scheduler_wall_time::record_active(
                    &slot.env.vm_registries,
                    slot.id.get(),
                    elapsed_us,
                );
                // Global mirrors for the single-scheduler `statistics(scheduler_
                // wall_time)` interp handler: `active_us` is the summed busy time,
                // `total_us` is refreshed to wall-since-enable so the handler reads
                // an honest `Active <= Total` pair (the handler cannot compute the
                // epoch delta itself -- it lives in `dreamvm-interp`, which does not
                // own the scheduler clock). Updated at slot end so `total_us` is at
                // most one slot stale.
                //
                // The summed `active_us` is the right value at the shipped N=1
                // default (one scheduler, active <= wall). At N>1 the summed busy
                // time across concurrently-running schedulers could exceed wall, so
                // we clamp to `total_us` to keep the single-line handler's
                // `Active <= Total` invariant; the faithful per-scheduler triples
                // come from `scheduler_wall_time::statistics_result` (the
                // multi-scheduler accessor) instead.
                let total_us = dreamvm_bif_erlang::scheduler_wall_time::total_us_since_enable(
                    &slot.env.vm_registries,
                );
                let prev_active = slot.env.vm_registries.active_us.load(Ordering::Relaxed);
                let new_active = prev_active.saturating_add(elapsed_us).min(total_us);
                slot.env
                    .vm_registries
                    .active_us
                    .store(new_active, Ordering::Relaxed);
                slot.env
                    .vm_registries
                    .total_us
                    .store(total_us, Ordering::Relaxed);
            }

            // system_monitor({long_schedule, N}) hook.
            //
            // Emit `{monitor, Pid, long_schedule, [{timeout,T},{in,{M,F,A}},{out,undefined}]}`
            // when the wall-clock slot time exceeds the configured threshold.
            //
            // OTP: `check_monitor_long_schedule` in `beam_common.c:347` checks
            // `erts_system_monitor_long_schedule` after each process context-out.
            // The `in_fp` / `out_fp` MFA pointers are used for `{in,...}/{out,...}`;
            // DREAM approximates with the module/function at the current IP.
            if long_schedule_timing_on && let Some(slot_elapsed) = slot_elapsed {
                // Check long_schedule threshold.
                // Uses sub-ms precision: `slot_elapsed` is a `Duration`; threshold
                // is stored in ms. OTP fires when `diff > threshold`; with
                // zero means the selected option is disabled.
                #[cfg(feature = "term-heap-kernel-migration")]
                match dreamvm_bif_erlang::trace::system_monitor_sessions_on(
                    &slot.env.vm_registries,
                ) {
                    Ok(sessions) => {
                        for (_, snap) in sessions {
                            let Some(mon_pid) = snap.pid else {
                                continue;
                            };
                            if snap.long_schedule_ms == 0
                                || slot_elapsed
                                    <= std::time::Duration::from_millis(snap.long_schedule_ms)
                            {
                                continue;
                            }
                            mon_pid
                                .local_parts(active_kernel.identity_domain())
                                .expect("system monitor target must belong to this VM");
                            let event = SelectedSystemMonitorEvent::LongSchedule {
                                process: erl_pid.clone(),
                                elapsed_ms: slot_elapsed.as_millis() as u64,
                                in_mfa: post_long_schedule_mfa
                                    .as_ref()
                                    .expect("an armed long-schedule hook retains its MFA snapshot")
                                    .clone(),
                            };
                            let _ = queue_selected_system_monitor_event(
                                &selected_system_monitor_sender,
                                &mon_pid,
                                event,
                            );
                        }
                    }
                    Err(_) => tracing::error!(
                        target: "dreamvm_sched::system_monitor",
                        "system-monitor long-schedule session snapshot capacity refused"
                    ),
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                    &slot.env.vm_registries,
                );
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                if let Some(mon_pid) = snap.pid.as_ref() {
                    let threshold = std::time::Duration::from_millis(snap.long_schedule_ms);
                    if snap.long_schedule_ms == 0 && !slot_elapsed.is_zero()
                        || snap.long_schedule_ms > 0 && slot_elapsed > threshold
                    {
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        let in_mfa_term = post_long_schedule_mfa
                            .as_ref()
                            .cloned()
                            .unwrap_or_else(|| atom_undefined_from_table(&slot.env.atom_table));
                        let elapsed_ms = slot_elapsed.as_millis() as u64;
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        let pid_term = Term::pid(erl_pid.clone());
                        // OTP emits {in, InMfa} for the entry mfa and {out,
                        // undefined} until the long_schedule end-fire (which
                        // DREAM doesn't track separately yet). v7 F4: previously
                        // we passed in_mfa twice, so tools diffing in vs out to
                        // detect stuck functions saw duplicate data.
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        let out_mfa_term = atom_undefined_from_table(&slot.env.atom_table);
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        let msg = build_long_schedule_msg(
                            &pid_term,
                            elapsed_ms,
                            &in_mfa_term,
                            &out_mfa_term,
                            &slot.env.atom_table,
                        );
                        let mon_pid_clone = mon_pid.clone();
                        mon_pid_clone
                            .local_parts(active_kernel.identity_domain())
                            .expect("system monitor target must belong to this VM");
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        active_kernel
                            .with_resident_ops(|residents| residents.send(&mon_pid_clone, msg));
                        // Wake the monitor process if it was parked on receive.
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        if active_kernel
                            .with_process(&mon_pid_clone, |p| p.wake_eligible())
                            .unwrap_or(false)
                        {
                            active_kernel.with_rescheduled_process_mut(&mon_pid_clone, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                        }
                    }
                }
            }

            // system_monitor({long_message_queue, {Off, On}}) hook (observability O3).
            //
            // Edge-triggered mailbox-length watermark check on the process that just
            // ran. A process whose mailbox grew past `On` fires `{monitor, Pid,
            // long_message_queue, true}`; one that drained to `Off` fires `false`.
            // The armed HIGH/LOW edge state lives on the process flags so each edge
            // fires exactly once per crossing (see `check_long_msgq`).
            //
            // Why post-slot (vs OTP's per-enqueue/per-dequeue check): DREAM keeps
            // the watermark check out of the interp's core send/receive opcodes.
            // Every mailbox-length change for a given process happens while that
            // process is the running one (its own receives) or wakes it (an external
            // send flips Waiting -> Runnable + enqueues a wakeup, so it runs at its
            // next slot). Checking at the slot boundary of the affected process
            // therefore catches every crossing -- the same edge OTP catches, just
            // observed at the next reduction slot rather than the exact signal.
            //
            // OTP: `erts_chk_sys_mon_long_msgq_on` / `_off`
            // (`erl_proc_sig_queue.h:1979-1993`).
            if dreamvm_bif_erlang::trace::system_monitor_long_msgq_on(&slot.env.vm_registries) {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                    &slot.env.vm_registries,
                );
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let atom_table = Arc::clone(&slot.env.atom_table);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                if let Some(mon_pid) = snap.pid.as_ref()
                    && let Some(Some((_, msg))) =
                        active_kernel.with_process_mut(&erl_pid, |proc| {
                            check_long_msgq(
                                proc,
                                &erl_pid,
                                snap.long_msgq_on,
                                snap.long_msgq_off,
                                &atom_table,
                            )
                        })
                {
                    let mon_pid_clone = mon_pid.clone();
                    active_kernel.with_resident_ops(|residents| residents.send(&mon_pid_clone, msg));
                    // Wake the monitor process if it was parked on receive.
                    if active_kernel
                        .with_process(&mon_pid_clone, |p| p.wake_eligible())
                        .unwrap_or(false)
                    {
                        active_kernel.with_rescheduled_process_mut(&mon_pid_clone, |proc| {
                            proc.status = ProcessStatus::Runnable;
                        });
                    }
                }
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            if dreamvm_bif_erlang::trace::system_monitor_msgq_edges_on(&slot.env.vm_registries)
                || active_kernel
                    .with_process(&erl_pid, |process| {
                        !process.flags.system_monitor_msgq_low.is_empty()
                    })
                    .unwrap_or(false)
            {
                let sessions = dreamvm_bif_erlang::trace::system_monitor_sessions_on(
                    &slot.env.vm_registries,
                );
                if let Ok(sessions) = sessions {
                    let mut events = Vec::new();
                    let prepared = active_kernel.with_process_mut(&erl_pid, |process| {
                        check_long_msgq_edges(process, &sessions, &mut events)
                    });
                    if matches!(prepared, Some(Ok(()))) {
                        for (monitor, high) in events {
                            monitor
                                .local_parts(active_kernel.identity_domain())
                                .expect("system monitor target must belong to this VM");
                            let event = SelectedSystemMonitorEvent::LongMessageQueue {
                                process: erl_pid.clone(),
                                high,
                            };
                            let _ = queue_selected_system_monitor_event(
                                &selected_system_monitor_sender,
                                &monitor,
                                event,
                            );
                        }
                    }
                } else {
                    tracing::error!(target: "dreamvm_sched::system_monitor", "system-monitor session snapshot capacity refused");
                }
            }

            // `system_monitor([busy_port])` hook. A `port_command/2` sender
            // that suspended on a busy port this slot (recorded by `PortTable::write`)
            // gets a `{monitor, SusPid, busy_port, Port}` delivered to the monitor
            // process, exactly at OTP's suspend point
            // (`erts_suspend` -> `monitor_busy_port`, `erl_process.c:9396`). The
            // drain is unconditional (a single `mem::take`), but the message is only
            // built when `system_monitor` actually has the `busy_port` flag set --
            // otherwise the events are discarded, matching OTP's
            // `erts_system_monitor_busy_port_cnt` guard.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let suspends = slot.io.port_table.take_busy_suspends();
                if !suspends.is_empty()
                    && dreamvm_bif_erlang::trace::system_monitor_busy_port_on(
                        &slot.env.vm_registries,
                    )
                {
                    let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                        &slot.env.vm_registries,
                    );
                    if snap.busy_port
                        && let Some(mon_pid) = snap.pid.as_ref()
                    {
                        let mon_pid = mon_pid.clone();
                        mon_pid
                            .local_parts(active_kernel.identity_domain())
                            .expect("system monitor target must belong to this VM");
                        for (sus_pid, port) in suspends {
                            if sus_pid
                                .local_parts(active_kernel.identity_domain())
                                .is_none()
                            {
                                continue;
                            }
                            let port_term = dreamvm_term::Term::port(port);
                            let msg = build_busy_port_monitor_msg(
                                &sus_pid,
                                port_term,
                                false,
                                &slot.env.atom_table,
                            );
                            active_kernel.with_resident_ops(|residents| residents.send(&mon_pid, msg));
                        }
                        // Wake the monitor process if it was parked on receive.
                        if active_kernel
                            .with_process(&mon_pid, |p| p.wake_eligible())
                            .unwrap_or(false)
                        {
                            active_kernel.with_rescheduled_process_mut(&mon_pid, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                        }
                    }
                }
            }

            // `port` monitor DOWNs from ports that terminated during this slot
            // via `port_close/1` or child EOF -- the two death modes that leave
            // the slot's process still running. Flushing them here rather than
            // waiting for the next run-loop entry keeps a process that closes
            // its own monitored port and then blocks on `receive` from parking
            // without its DOWN. Owner exit is queued after this point and is
            // picked up by the entry flush.
            slot.flush_port_monitor_downs(&mut active_kernel);

            // Enforce the optional mailbox cap at the same boundary as the
            // `long_message_queue` monitor check above. Zero disables the cap.
            // A breach terminates the owner through the normal exit cascade;
            // no message is selectively dropped.
            let limit = active_kernel.effective_pending_work_limit(
                dreamvm_process::PendingWorkKind::PendingMessages,
            );
            let cap = limit
                .map(dreamvm_process::PendingWorkLimit::get)
                .unwrap_or(0);
            let mailbox_over_cap = cap > 0
                && active_kernel.with_process(&erl_pid, |proc| {
                    (proc.pending_message_len() as u64) >= cap
                        && !matches!(proc.status, ProcessStatus::Exiting(_))
                }).unwrap_or(false);
            if mailbox_over_cap {
                let mq_len = active_kernel
                    .with_process(&erl_pid, |p| p.pending_message_len())
                    .unwrap_or(0);
                tracing::warn!(
                    pid = %erl_pid,
                    mailbox_len = mq_len,
                    cap = cap,
                    "mailbox hard cap (max_message_queue_len) breached; terminating \
                     process with {{message_queue_overflow, N}}"
                );
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let reason = {
                    let overflow_atom = slot
                        .env
                        .atom_table
                        .intern("message_queue_overflow")
                        .expect("atom table cap");
                    Some(Term::tuple(vec![
                        Term::atom_indexed(overflow_atom),
                        Term::int(i64::from(limit.expect("positive cap has a checked limit"))),
                    ]))
                };
                #[cfg(feature = "term-heap-kernel-migration")]
                let reason = slot.build_pending_work_overflow_reason(
                    &mut active_kernel,
                    task,
                    &mut heap_scope,
                    erly_symbols::Atom::from_utf8(b"message_queue_overflow")
                        .expect("static atom is valid UTF-8"),
                    i64::from(limit.expect("positive cap has a checked limit")),
                );
                if let Some(reason) = reason {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let result = OwnedTerm::portable_small(0)
                            .expect("zero belongs to the portable small domain");
                        let completion = PendingActiveBeamCompletion::new(
                            erl_pid.clone(),
                            result,
                            PostBeamSlotEffect::None,
                        );
                        active_kernel
                            .exit(
                                task,
                                &mut heap_scope,
                                crate::process_kernel::ActiveSelectedExitReason::from_owned(reason),
                                completion,
                            )
                            .expect(
                                "active BEAM terminal prevalidation must match its exact lease",
                            );
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                    let node_down = {
                        slot.close_owned_ports_with_reason(&mut active_kernel, &erl_pid, &reason);
                        slot.cleanup_owned_ets_tables(&mut active_kernel, &erl_pid);
                        slot.cleanup_owned_resources(&erl_pid);
                        let node_down = slot.apply_application_controller_exit_policy(
                            &active_kernel,
                            &erl_pid,
                            &reason,
                        );
                        slot.emit_exit_trace(&mut active_kernel, &erl_pid, reason.clone());
                        node_down
                    };
                    if select_active_exit!(ExitReason::Abnormal(reason.clone()))
                        .expect("active BEAM terminal prevalidation must match its exact lease")
                        == crate::process_kernel::ResidentTerminalSelection::Deferred
                    {
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    if let Some(node_reason) = node_down {
                        finish_slot!(RunResult::NodeTerminated(node_reason));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let result = Term::from(0i64);
                    finish_slot!(RunResult::Exited(
                        erl_pid,
                        crate::SchedulerExitReason::Abnormal(reason),
                        result,
                    ));
                    }
                }
            }

            // Halt intercept: the slot may have set a halt request through
            // either shutdown entry point, and they want opposite things.
            //
            // `init:stop/{0,1}` and `init:reboot/0` ARM a drain rather than
            // surfacing the halt immediately. OTP's `init:stop/0` is
            // asynchronous; the halt sits behind init's orderly shutdown walk,
            // so every already-runnable process gets its slots first -- in
            // particular the shell's synchronous io round-trip after `q().`
            // (the `ok` echo + next prompt). The armed halt surfaces in the
            // Drained branch above once the run queue empties, or via the
            // slot-budget backstop below. First stop wins (OTP's init consumes
            // one `{stop, stop}`; later ones land in a dead mailbox).
            //
            // `erlang:halt/0,1,2` must NOT drain. OTP's `erts_halt` flags every
            // run queue ERTS_RUNQ_FLG_HALTING and from that point "no processes
            // will be scheduled, only ports" (erl_process.c, the erts_halt
            // header comment). A drain here let a busy process run on for the
            // whole backstop after its own VM was told to stop.
            //
            // The two are told apart by this slot's dispatch outcome, with no
            // extra state: `InterpError::HaltCalled` is reached only by
            // `erlang:halt` (via `ProcessBifCtx::halt_caller` ->
            // `DispatchStep::HaltCaller`). `init:stop`'s caller returns `ok` and
            // runs on, exactly as OTP's `init.erl` does, so it never lands here.
            // The drain is still armed for the immediate case: the arm that
            // handles `HaltCalled` below takes it after the halting process has
            // released its ports, ETS tables, and other owned resources.
            //
            // The runtime owner applies kernel hooks and begins the application
            // drain after this loop reports the halt request.
            if let Some(code) = slot.io.pending_halt.take() {
                let kind = if matches!(result, Err(InterpError::HaltCalled)) {
                    crate::environment::HaltKind::Immediate
                } else {
                    crate::environment::HaltKind::Drain
                };
                // Publish to the VM-wide halt cell so sibling workers wind down
                // via the slot-entry poll -- draining or stopping to match this
                // kind. First-writer-wins (OTP's first-`init:stop` wins); a
                // later request finds the cell already set and the earlier code
                // and kind stand. At N=1 this is the same scheduler that acts on
                // the request locally, so the cell is published and (next slot)
                // re-read by self -- a no-op given it has already acted.
                slot.request_global_halt(code, kind);
                if slot.io.halt_drain.is_none() {
                    slot.io.halt_drain = Some(crate::io::HaltDrain {
                        code,
                        slots_left: HALT_DRAIN_SLOT_BUDGET,
                    });
                }
            }
            // Backstop: a busy-looping process must not postpone the halt
            // forever (OTP guarantees the halt via force-kill in
            // `init.erl::shutdown_pids`). Decrement per completed slot; on
            // exhaustion surface the halt unconditionally.
            if let Some(drain) = slot.io.halt_drain.as_mut() {
                drain.slots_left = drain.slots_left.saturating_sub(1);
                if drain.slots_left == 0 {
                    let code = drain.code;
                    slot.io.halt_drain = None;
                    finish_slot!(RunResult::HaltRequested(code));
                }
            }

            // Drain in production order. The buffers return to per-scheduler
            // scratch fields so steady-state slots retain their allocation. The
            // message count feeds wake classification; typed-signal wakes use the
            // same Store-owned membership authority.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            slot.drain_slot_local_message_wakeups(&mut active_kernel, &mut wakeups);
            // Hand the drained (empty, capacity-preserved) buffer back to the
            // per-scheduler scratch so the next slot's `ProcessBifCtx` reuses it.
            slot.restore_default_message_wakes(wakeups);
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            slot.drain_slot_local_signal_wakeups(&mut active_kernel, &mut signal_wakeups);
            slot.restore_default_signal_wakes(signal_wakeups);

            // GC trigger: slot-boundary collection between wakeup drain and spawn drain.
            //
            // Collect the interpreter's live register contents as GC roots, push them
            // into the process heap's young generation, then run `gc_minor`. The
            // `ProcessHeap::gc_minor` implementation handles escalation to a full major
            // sweep when the minor-GC counter saturates or the old generation is full,
            // matching OTP's `garbage_collect` decision at `erl_gc.c:800`:
            //
            //   if (GEN_GCS(p) < MAX_GEN_GCS(p) && !(FLAGS(p) & F_NEED_FULLSWEEP))
            //       ... minor_collection ...
            //   else
            //       ... major_collection ...
            //
            // Collection receives a `ForceCloseResourceDropHook` so resources in
            // reclaimed terms release their native ownership at this boundary.
            // A BEAM heap-check instruction can also end the slot before the
            // following allocation. Its requested words travel in the arena's
            // thread-local context and are consumed exactly once by this owner.
            let heap_capacity_request = dreamvm_gc::take_young_capacity_request();
            // Ordinary in-slot allocation can cross the combined heap/stack
            // boundary without carrying a future instruction reservation. In
            // particular, the physical young heap may still be below its limit
            // while the current Y stack and OTP guard consume the remaining
            // words. Preserve that pressure edge after consuming any explicit
            // request so the boundary collector cannot mistake it for a plain
            // reduction-budget yield and immediately re-run the same process.
            let allocation_pressure = dreamvm_gc::young_alloc_pressure();
            //
            // Set by max_heap_size_do_kill inside the GC block below. Declared here
            // (outside the block) so the max_heap_size kill intercept after the block
            // can read it and drive the exit cascade with reason `killed`.
            let mut max_heap_killed = false;

            // Detach a terminating slot's escaping value off-heap before the slot-boundary
            // collection runs. A normal return (`Ok(value)`) or an uncaught
            // exception (`Err(Exception)`) has already word-copied its term out of
            // `x_regs[0]` into `result` (with arena terms, cons `Clone` is a word copy
            // that SHARES the arena cells). The GC below relocates / bulk-reclaims
            // those young cells -- `x_regs[0]` is a root and gets rewritten, but the
            // separate `result` word-copy is NOT a root, so its shared pointers
            // would dangle into freed from-space (the exact UAF the differential
            // surfaced: the exit arm's off-heap copy then reads a forwarded /
            // reclaimed cell and aborts). Copying `result`'s term into the
            // heap-independent off-heap form here -- ahead of the GC, while the
            // cells are still live -- makes it survivable; the GC may then run as
            // usual (preserving `max_heap_size` enforcement + GC accounting in
            // lockstep). The exit arms below re-detach idempotently (off-heap copy
            // of an already-off-heap term is a no-op-shaped deep copy).
            #[cfg(feature = "unsafe-arena")]
            let result = detach_slot_escape_from_arena(result);

            {
                // Collect live register values as roots. x_regs and y_stack are the
                // interpreter's register file and frame stack. C BEAM passes only the
                // `live`-tagged subset (the `live` operand from the next bytecode op;
                // `objv = reg, nobj = live` at `beam_common.c:1325`, `:1386`, `:1654`).
                // DREAM's GC-bearing opcodes (gc_bif{1,2,3}, allocate,
                // allocate_heap, test_heap)
                // record `live` into `ProcessImpl::gc_live_hint` via
                // `record_gc_live`; the GC drain here consumes that hint via
                // `take_gc_live_hint` and slices `x_regs[..x_end]` via
                // `crate::gc_x_root_extent`. When the hint is None (fresh process,
                // slot of non-GC-bearing ops, post-exception unwind), the helper
                // falls back to the conservative full 1024-slot scan.
                // Did this slot end on a reduction-exhaustion yield? Only then is
                // `task.interp.ip` the resume op whose live-X bound is sound (the
                // OTP context-switch invariant -- see `resume_live_x_extent`). A
                // terminal return / park / trap leaves the register file in a state
                // the resume-op bound does not describe, so those take the
                // conservative full scan. Flip-OFF ignores this entirely.
                #[cfg(feature = "unsafe-arena")]
                let slot_yielded = matches!(result, Err(InterpError::Yielded { .. }));

                let (x_root_extent, y_gc_extent): (usize, usize) = {
                        let live_hint = task.interp.take_gc_live_hint();
                        // The copying collectors root the full allocated X register
                        // file. An earlier narrowed-root experiment was unsound.
                        //
                        // That experiment narrowed the X rootset to
                        // `resume_live_x_extent(resume_op)` on a reduction-exhaustion
                        // yield, on the premise that OTP's `p->arity`-at-context-switch
                        // invariant holds at DREAM's yield point: the resume op's
                        // arity/`live` operand bounds every live X register, and the
                        // BEAM calling convention makes the rest dead. The dialyzer
                        // `--build_plt --apps erts` boot fan-out DISPROVED that premise
                        // for DREAM: the `DREAMVM_GC_LEAK_POISON` tripwire and
                        // missed-root finder named live cons values in
                        // `x_regs[12..16]` (owner == the collecting process itself) that
                        // a `resume_live_x_extent` bound below 12 dropped from the
                        // rootset. Their young cells were never promoted, were
                        // bulk-reclaimed with the from-space, and the next slot's GC
                        // re-encountered the now-dangling X register and dereferenced a
                        // freed slab, causing a heap use-after-free.
                        //
                        // The exact live X extent at an arbitrary slot-boundary GC point
                        // is NOT reliably recoverable from the resume op in DREAM -- the
                        // same conclusion reached for the Y stack (a deep
                        // proc_lib/gen_server/supervisor call chain, the inets/dialyzer
                        // boot shape, leaves live values the watermark / op-operand does
                        // not describe). Root the whole
                        // allocated X bank. Over-tracing a dead slot is a minor memory
                        // over-approximation; dropping a live root is a silent UAF. The
                        // narrowed model is a perf lever (~19% on sieve N=5000), not a
                        // correctness primitive; it returns only behind a sound,
                        // independently verified live-X source. `live_hint` is still
                        // drained for state hygiene but
                        // not used as the bound with either copying collector.
                        //
                        // The snapshot collector keeps the recorded-hint model below.
                        #[cfg(any(
                            feature = "unsafe-arena",
                            feature = "term-heap-kernel-migration"
                        ))]
                        let effective_hint: Option<u16> = {
                            let _ = live_hint;
                            #[cfg(feature = "unsafe-arena")]
                            let _ = slot_yielded;
                            // None => `gc_x_root_extent` falls back to the full bank.
                            None::<u16>
                        };
                        #[cfg(all(
                            not(feature = "unsafe-arena"),
                            not(feature = "term-heap-kernel-migration")
                        ))]
                        let effective_hint = live_hint;
                        let (x_capacity, y_capacity) =
                            task.interp.suspended_execution_root_extents();
                        let x_root_extent = crate::gc_x_root_extent(effective_hint, x_capacity);

                        // Compute the live extent of y_stack: up to max(y_top,
                        // deepest-catch depth). Slots in y_stack[..extent] are live
                        // (either currently addressed by y_top or latent, preserved
                        // across an inner-catch shrink so a future raise_exception can
                        // lift y_top back over them). Slots above extent can never be
                        // reached by any active catch frame, so they are safe to
                        // truncate once GC is done.
                        let catch_depth = task
                            .interp
                            .catch_stack
                            .iter()
                            .map(|f| f.y_stack_depth as usize)
                            .max()
                            .unwrap_or(0);
                        #[cfg_attr(
                            any(
                                feature = "unsafe-arena",
                                feature = "term-heap-kernel-migration"
                            ),
                            allow(unused_variables)
                        )]
                        let extent = task.interp.y_top.max(catch_depth);
                        // The copying collectors root the entire allocated y_stack,
                        // not just `[..max(y_top, catch_depth)]`. The `y_top`
                        // watermark tracks the CURRENT frame, but a deep call chain
                        // (proc_lib / gen_server / supervisor -- the inets boot)
                        // leaves live values in LATENT slots ABOVE `y_top`: a `Return`
                        // restores the caller's saved `caller_y_top` (which can exceed
                        // the callee's `y_top` -- the partial-deallocation /
                        // trim-before-call_last pattern, see `ReturnFrame`), and a
                        // catch unwind can lift `y_top` back over latent slots. The
                        // exact live extent at an arbitrary slot-boundary GC point is
                        // not recoverable from `y_top` + catch alone. Under the
                        // structural-`=:=` snapshot model an un-rooted-but-live Y slot
                        // was harmless (RAII owned the cell); under the copying trace
                        // it is a use-after-free -- the cell is bulk-reclaimed and the
                        // post-return / post-unwind read dereferences a freed slot.
                        // OTP roots the whole stack region `[p->stop, STACK_START)`;
                        // DREAM does the same here.
                        // Source-lowered `call_last` and `call_ext_last` are a
                        // narrower case: their exact lowering provenance lets
                        // the interpreter nil the retired physical range before
                        // the split pair can yield. Full-stack scanning then sees
                        // immediate nils rather than retaining dead cold owners.
                        // Conservatively keeping a latent-but-dead cell alive (a minor
                        // memory over-approximation, like the X-register full-file
                        // scan) is correct against a silent UAF. This pairs with not
                        // truncating y_stack under the copying collectors below. The
                        // snapshot collector keeps the original extent.
                        #[cfg(any(
                            feature = "unsafe-arena",
                            feature = "term-heap-kernel-migration"
                        ))]
                        let extent = y_capacity;
                        let y_gc_extent = extent.min(y_capacity);

                    (x_root_extent, y_gc_extent)
                };

                #[cfg(feature = "term-heap-kernel-migration")]
                let selected_heap_observation = heap_scope.observation();
                let gc_snapshot: RunningGcSnapshot = active_kernel
                    .with_process(&erl_pid, |p| RunningGcSnapshot {
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        heap_before_gc: p.heap.young_len(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        heap_before_gc: selected_heap_observation.young_len,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        young_limit: p.heap.young_limit(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        young_limit: selected_heap_observation.young_limit,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        binary_vheap_full: p.heap.binary_vheap_full(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        binary_vheap_full: selected_heap_observation.bin_vheap
                            > selected_heap_observation.bin_vheap_size,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        old_before_gc: p.heap.old_len(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        old_before_gc: selected_heap_observation.old_len,
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        minor_escalates: p.heap.minor_escalates_to_major(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        minor_escalates: selected_heap_observation.minor_gcs
                            >= selected_heap_observation.max_minor_gcs
                            || (selected_heap_observation.old_limit != 0
                                && selected_heap_observation.old_len
                                    >= selected_heap_observation.old_limit)
                            || selected_heap_observation.bin_old_vheap
                                >= selected_heap_observation.bin_old_vheap_size,
                        gc_request: p.flags.gc_request,
                        // Masked by `sensitive` so the `gc_minor/major` trace
                        // events are suppressed for a sensitive process, matching
                        // OTP's collapsed `all_trace_flags`.
                        trace_flags: p.flags.effective_trace_flags(),
                        tracer: p.flags.tracer.clone(),
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        gc_info: p.gc_info_snapshot(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        gc_info: dreamvm_process::ProcessHeapObservation::from_gc(
                            selected_heap_observation,
                        )
                        .gc_info,
                        #[cfg(feature = "term-heap-kernel-migration")]
                        max_heap_size: p.flags.max_heap_size,
                        #[cfg(feature = "term-heap-kernel-migration")]
                        max_heap_size_kill: p.flags.max_heap_size_kill,
                        #[cfg(feature = "term-heap-kernel-migration")]
                        max_heap_size_error_logger: p.flags.max_heap_size_error_logger,
                        #[cfg(feature = "term-heap-kernel-migration")]
                        max_heap_size_include_shared_binaries: p
                            .flags
                            .max_heap_size_include_shared_binaries,
                        #[cfg(feature = "term-heap-kernel-migration")]
                        min_heap_size: p.flags.min_heap_size,
                        #[cfg(feature = "term-heap-kernel-migration")]
                        mailbox_root_words: p.selected_mailbox_root_words(),
                        #[cfg(feature = "term-heap-kernel-migration")]
                        message_queue_data_off_heap: p.flags.message_queue_data_off_heap,
                    })
                    .unwrap_or_default();

                // Only the safe compatibility collector needs a prediction
                // plan. It snapshots every root into its young Vec before
                // deciding whether that push crossed the limit. The production
                // arena collector decides from physical occupancy and does not
                // count or enumerate a non-collecting slot's roots.
                #[cfg(not(feature = "unsafe-arena"))]
                let predicted_root_plan = plan_running_gc_roots(
                    active_kernel.process(),
                    task,
                    x_root_extent,
                    y_gc_extent,
                );
                #[cfg(not(feature = "unsafe-arena"))]
                let predicted_roots_len = predicted_root_plan.capacity();

                // Chain B trace + system_monitor hooks both need state from inside
                // the `proc` borrow but consumed OUTSIDE it (since `emit_gc_event`
                // needs the outer slot driver, conflicting with `&mut Process`).
                // Read trace state before, and use a Cell + plain mutables to
                // surface GC results after the block.
                let (gc_tracer, heap_before_gc) = {
                    use dreamvm_trace::flags::TRACE_GC;
                    let tracer = if gc_snapshot.trace_flags & TRACE_GC != 0 {
                        gc_snapshot.tracer.clone()
                    } else {
                        None
                    };
                    (tracer, gc_snapshot.heap_before_gc)
                };

                // OTP: `trace_gc(p, am_gc_*_start, ...)` fires BEFORE the GC
                // sweep (erl_trace.c:1439).  DREAM emits the start event here,
                // before the proc borrow block that runs the collection, so
                // tracer processes observe the correct causal ordering: start
                // arrives before the GC pause, end arrives after.
                //
                // `will_gc` exactly mirrors the later boundary decision so the
                // start/end trace pair stays balanced. The arena reads physical
                // young occupancy directly. The safe model includes the root
                // snapshots it is about to push into its compatibility Vec.
                #[cfg(feature = "unsafe-arena")]
                let will_gc = should_collect_at_boundary(
                    gc_snapshot.heap_before_gc > gc_snapshot.young_limit
                        || (cfg!(feature = "term-heap-kernel-migration")
                            && gc_snapshot.minor_escalates),
                    allocation_pressure,
                    gc_snapshot.gc_request.is_some(),
                    heap_capacity_request.is_some(),
                    gc_snapshot.binary_vheap_full,
                );
                #[cfg(not(feature = "unsafe-arena"))]
                let predicted_heap_full = gc_snapshot
                    .heap_before_gc
                    .checked_add(predicted_roots_len)
                    .is_none_or(|occupancy| occupancy > gc_snapshot.young_limit);
                #[cfg(not(feature = "unsafe-arena"))]
                let will_gc = allocation_pressure
                    || heap_capacity_request.is_some()
                    || gc_snapshot.gc_request.is_some()
                    || predicted_heap_full
                    || gc_snapshot.binary_vheap_full
                    || (cfg!(feature = "term-heap-kernel-migration")
                        && gc_snapshot.minor_escalates);
                // A fresh OTP process has no old generation or mature young
                // data. A heap reservation that does not fit takes the full-
                // sweep resize path, leaving `minor_gcs` at zero and avoiding
                // an empty old generation. Settled from the snapshot rather
                // than re-read inside the `proc` borrow so the trace tag and
                // the collection cannot be decided from two different states
                // (the start event itself can allocate into a self-tracing
                // process's heap).
                let reservation_on_empty_heap = heap_capacity_request.is_some()
                    && gc_snapshot.heap_before_gc == 0
                    && gc_snapshot.old_before_gc == 0;
                // OTP tests which kind of collection to run BEFORE it emits the
                // start event -- `GEN_GCS(p) < MAX_GEN_GCS(p) && !(FLAGS(p) &
                // F_NEED_FULLSWEEP)` selects the branch, and `am_gc_minor_start`
                // / `am_gc_major_start` are emitted inside it (`erl_gc.c:800`,
                // `:827`). DREAM mirrors that: every input to the branch is
                // heap state the sweep has not touched yet, so the kind is
                // known here. `minor_escalates` is `ProcessHeap`'s own
                // escalation predicate, the same call `gc_minor_roots` makes as
                // its first act, which is what keeps the tag and the sweep from
                // disagreeing.
                let explicit_major = matches!(
                    gc_snapshot.gc_request,
                    Some(dreamvm_process::GcRequest::Major)
                );
                let major_sweep =
                    explicit_major || reservation_on_empty_heap || gc_snapshot.minor_escalates;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                if will_gc && let Some(tracer_pid) = &gc_tracer {
                    use dreamvm_bif_erlang::trace::emit_gc_event;
                    // OTP's `wordsize` on a `gc_*_start` event is `need` -- the
                    // words the allocation that triggered this collection asked
                    // for (`erl_gc.c:802`, `:827`), NOT a heap size. DREAM's
                    // `need` is the young-heap capacity request the allocator
                    // recorded; an explicit `erlang:garbage_collect/0,1` or a
                    // pure allocation-pressure trigger has none, so 0 -- the same
                    // value OTP reports for `erts_garbage_collect(p, 0, ...)`.
                    active_kernel.with_resident_ops(|residents| {
                        emit_gc_event(
                            residents,
                            &erl_pid,
                            tracer_pid,
                            if major_sweep {
                                "gc_major_start"
                            } else {
                                "gc_minor_start"
                            },
                            heap_capacity_request.unwrap_or(0),
                            &gc_snapshot.gc_info,
                        );
                    });
                }
                // The trace delivery above is a runtime mutation. In
                // particular, a process tracing itself can gain an on-heap
                // inbox message and sequence-token root. Refresh the safe
                // plan after that mutation so collection capacity and the
                // enumeration contract describe the same root-stable interval
                // as the actual traversal. The initial plan remains
                // only the pre-trace collection-trigger prediction.
                #[cfg(not(feature = "unsafe-arena"))]
                let collection_root_plan = if will_gc && gc_tracer.is_some() {
                    plan_running_gc_roots(
                        active_kernel.process(),
                        task,
                        x_root_extent,
                        y_gc_extent,
                    )
                } else {
                    predicted_root_plan
                };
                let gc_timing_on = will_gc
                    && (msacc_on
                        || dreamvm_bif_erlang::trace::system_monitor_gc_on(
                            &slot.env.vm_registries,
                        ));
                let gc_start = gc_timing_on.then(std::time::Instant::now);

                // Updated inside the `proc` borrow via a Cell so the `emit_gc_event`
                // path can read it after the borrow releases.
                let did_gc_cell = std::cell::Cell::new(false);
                // Charge the reduction cost of this slot's collection,
                // carried out of the GC closure (which borrows `proc.heap`) so
                // it can be charged to `proc.reductions` once that borrow
                // releases.
                let gc_reds_cell = std::cell::Cell::new(0usize);
                // Record peak heap occupancy (young + old physical words) just
                // before the slot's collection. `max_heap_size` is checked against
                // this peak, not the post-GC occupancy: a real copying collector
                // reclaims dead intermediates (e.g. an unused `_Big = build_list(N)`)
                // at the slot-boundary GC, so the post-GC size can be ~0 even when a
                // transient term blew past the limit. C BEAM kills when the heap
                // *needs* to exceed the limit (`reached_max_heap_size` is consulted
                // at the collection that the over-limit allocation forces), i.e. at
                // the pre-collection high-water -- so the peak is the faithful figure.
                let gc_peak_cell = std::cell::Cell::new(0usize);
                let _ = &gc_peak_cell; // (read only under `unsafe-arena`)
                #[cfg(feature = "term-heap-kernel-migration")]
                let gc_excluded_cell = std::cell::Cell::new(
                    dreamvm_term::RegionSetCollectionExcludedReachability::default(),
                );
                // system_monitor hook state, populated inside the proc borrow and
                // consumed after. `gc_elapsed` is nanosecond-precision so the
                // long_gc threshold comparison works for sub-ms GCs.
                let mut gc_did_run = false;
                let mut gc_elapsed = std::time::Duration::ZERO;
                let mut gc_heap_young: usize = 0;
                let mut gc_heap_old: usize = 0;
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let mut completed_system_gcs: Vec<dreamvm_process::PendingSystemGc> = Vec::new();

                // The exact Store lease projects the interpreter Task and Process
                // together while the slot driver holds only disjoint non-kernel I/O.
                // This is what lets the
                // GC reach the complete root set -- interpreter registers/stack/
                // dictionary/exception state (in `task.interp`) AND the on-heap
                // mailbox (in `proc.mailbox`) -- as `&mut Term` slots in one place,
                // with no value snapshot.
                // The arena's physical occupancy decision precedes this split.
                // A non-collecting slot therefore performs no Rust-host scan,
                // fiber lookup, or other native-owner absence proof. The safe
                // collector already declared immutable root counts for its
                // prediction and always enters this owner scope to perform its
                // one mutable enumeration and materialize snapshots.
                // Drain an explicit self-GC request before entering the exact
                // Task+Process root projection. A second request can be armed only
                // after this slot releases its lease.
                let explicit_gc = active_kernel.process_mut().take_gc_request();
                #[cfg(feature = "unsafe-arena")]
                let enter_gc_inventory = {
                    let process = active_kernel.process();
                    should_collect_at_boundary(
                        process.heap.young_full(),
                        allocation_pressure,
                        explicit_gc.is_some(),
                        heap_capacity_request.is_some(),
                        process.heap.binary_vheap_full(),
                    )
                };
                #[cfg(not(feature = "unsafe-arena"))]
                let enter_gc_inventory = true;

                if enter_gc_inventory {
                    let current_stack_words = task.interp.stack_words;
                    #[cfg(feature = "unsafe-arena")]
                    let root_plan = RootCountPlan::running(
                        active_kernel.process(),
                        &task.interp,
                        x_root_extent,
                        y_gc_extent,
                    );
                    #[cfg(not(feature = "unsafe-arena"))]
                    let root_plan = collection_root_plan;
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let should_gc = active_kernel
                        .with_running_root_inventory(
                            task,
                            x_root_extent,
                            y_gc_extent,
                            root_plan,
                            |proc_heap, inventory| {
                            #[cfg(feature = "test-observability")]
                            let root_report = inventory.report();

                            // Read the binary virtual heap BEFORE the safe model's
                            // root push, for two reasons. It is the value the
                            // `will_gc` prediction above mirrors, keeping the
                            // start/end trace pair balanced. And the push is a
                            // modelling artifact: deep clones of terms whose
                            // payload was already charged when it was allocated,
                            // so charging it again would inflate the budget the
                            // collection is about to reset. The arena does no push,
                            // so the two points coincide there.
                            let binary_vheap_full = proc_heap.binary_vheap_full();

                            // Push the root terms into the young generation. This is
                            // equivalent to BEAM's `test_heap` instruction pre-allocating
                            // space: BEAM stores its terms on the heap before executing;
                            // DREAM holds them in `ProcessImpl::x_regs` (Rust Vecs) etc.
                            // Explicitly copying them in here gives the GC meaningful
                            // young-gen content to evaluate.
                            //
                            // Under the copying collector this deep-clone snapshot push
                            // is unnecessary: the per-process young `Region` is the
                            // young generation (`cons_alloc` bumped it all
                            // slot), and the GC's Cheney scan rewrites the rootset slots
                            // directly. `young_full()` reads the region's physical-word count.
                            #[cfg(not(feature = "unsafe-arena"))]
                            for slot in inventory.rootset().iter() {
                                proc_heap.alloc(slot.clone());
                            }

                            // `young_full()` is measured after the root push (the post-
                            // push occupancy the `will_gc` prediction above mirrors).
                            let should_gc = should_collect_at_boundary(
                                proc_heap.young_full(),
                                allocation_pressure,
                                explicit_gc.is_some(),
                                heap_capacity_request.is_some(),
                                binary_vheap_full,
                            );
                            if should_gc {
                                #[cfg(feature = "test-observability")]
                                {
                                    let counts = root_report.counts();
                                    let x_presented_roots = counts.get(RootCategory::XRegister);
                                    let y_presented_roots = counts.get(RootCategory::YStack);
                                    let classified_roots = x_presented_roots
                                        .checked_add(y_presented_roots)
                                        .expect("running-process X and Y root count overflow");
                                    let other_roots = counts
                                        .total()
                                        .checked_sub(classified_roots)
                                        .expect("running-process root count underflow");
                                    let seal = root_report.seal();
                                    slot.gc_root_observation.record_collection(
                                        x_presented_roots,
                                        y_presented_roots,
                                        other_roots,
                                        root_report.x_extent(),
                                        root_report.y_extent(),
                                        seal.enumerations(),
                                        seal.placed_slots(),
                                        seal.retained_zero_categories(),
                                        seal.inbox_front_slots(),
                                        seal.inbox_back_slots(),
                                    );
                                }
                                // Capture the pre-collection high-water occupancy for the
                                // `max_heap_size` check below; see `gc_peak_cell`.
                                gc_peak_cell.set(proc_heap.young_len() + proc_heap.old_len());
                                let hook = ForceCloseResourceDropHook;
                                // Tag freed ranges with this process's id so the
                                // so a per-op scan can attribute a dangling pointer into
                                // the reclaimed region to its freeing owner.
                                #[cfg(feature = "unsafe-arena")]
                                let _restore_owner = {
                                    if dreamvm_term::leak_poison_enabled() {
                                        let owner =
                                            ((erl_pid.id() as u64) << 32) | erl_pid.serial() as u64;
                                        dreamvm_term::set_freeing_owner(owner);
                                    }
                                    struct Restore;
                                    impl Drop for Restore {
                                        fn drop(&mut self) {
                                            dreamvm_term::clear_freeing_owner();
                                        }
                                    }
                                    Restore
                                };
                                // The kind was settled before the start trace event
                                // (see `major_sweep`). Route the two legs that
                                // sweep unconditionally here; the remaining leg is
                                // `minor_escalates`, which `gc_minor_roots` applies
                                // itself so its escalation stays counted as one.
                                let stats = if explicit_major || reservation_on_empty_heap {
                                    proc_heap.gc_major_roots(inventory.rootset_mut(), Some(&hook))
                                } else {
                                    proc_heap.gc_minor_roots(inventory.rootset_mut(), Some(&hook))
                                };
                                let current_stack_need = current_stack_words
                                    .saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
                                let non_heap_need =
                                    heap_capacity_request.unwrap_or(0).max(current_stack_need);
                                let required = proc_heap.young_len().saturating_add(non_heap_need);
                                proc_heap.ensure_young_capacity(required);
                                // Fold this pass into the node-wide aggregate read by
                                // `erlang:statistics(garbage_collection)` -> `{NumGcs,
                                // WordsReclaimed, 0}`. `gc_minor_roots` may escalate to a
                                // major sweep internally; either way it is one observable
                                // pass.
                                slot.env.vm_registries.gc_accounting.record(&stats);
                                // C BEAM charges the
                                // running process reductions proportional to the
                                // live data the collection moved (`erl_gc.c:962`
                                // `BUMP_REDS(p, reds)` after `garbage_collect`,
                                // where `reds = gc_cost(...)`), so a GC-heavy
                                // process yields the scheduler sooner instead of
                                // out-competing allocation-light processes.
                                // `GcStats::reduction_cost` is OTP's `gc_cost` over
                                // the live words this pass kept; charged to
                                // `proc.reductions` below, once the `proc.heap`
                                // borrow releases.
                                gc_reds_cell.set(stats.reduction_cost());
                                did_gc_cell.set(true);
                            }
                            #[cfg(feature = "unsafe-arena")]
                            if should_gc && dreamvm_term::leak_poison_enabled() {
                                let self_id =
                                    ((erl_pid.id() as u64) << 32) | erl_pid.serial() as u64;
                                inventory.diagnose_retained(|category, ordinal, term| {
                                    if let Some((owner, freed, addr)) =
                                        term.first_foreign_cons(self_id)
                                    {
                                        eprintln!(
                                            "C9 MISSED-ROOT: pid {erl_pid:?} field `{}[{ordinal}]` holds \
                                             cons {addr:#x} owner={owner:#x} freed={freed} AFTER its own \
                                             GC; this field was omitted from the GC rootset",
                                            category.name(),
                                        );
                                    }
                                });
                                if let Some((owner, freed, addr)) =
                                    proc_heap.scan_old_for_foreign(self_id)
                                {
                                    eprintln!(
                                        "C9 MISSED-ROOT: pid {erl_pid:?} OLD-region survivor cell has interior \
                                         cons {addr:#x} owner={owner:#x} freed={freed} AFTER its own GC; a \
                                         boxed interior rewrite was missed"
                                    );
                                }
                            }
                            should_gc
                        },
                    )
                    .expect("an active BEAM resident cannot have a native execution owner");
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let lexical_authority = task
                        .interp
                        .current_dispatch_literal_semantic_authority()
                        .expect("a running selected dispatch retains lexical authority");
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let should_gc = lexical_authority
                        .consume(|capability| active_kernel.with_running_root_inventory(
                            task,
                            x_root_extent,
                            y_gc_extent,
                            root_plan,
                            |term_lease, inventory| {
                                let observation = heap_scope.observation();
                                let should_gc = should_collect_at_boundary(
                                    observation.young_len >= observation.young_limit
                                        || gc_snapshot.minor_escalates,
                                    allocation_pressure,
                                    explicit_gc.is_some(),
                                    heap_capacity_request.is_some(),
                                    observation.bin_vheap > observation.bin_vheap_size,
                                );
                                if !should_gc {
                                    drop(inventory);
                                    return false;
                                }
                                gc_peak_cell.set(
                                    observation.young_len.saturating_add(observation.old_len),
                                );
                                let kind = if explicit_major
                                    || reservation_on_empty_heap
                                    || gc_snapshot.minor_escalates
                                {
                                    dreamvm_term::RegionSetCollectionKind::Full
                                } else {
                                    dreamvm_term::RegionSetCollectionKind::Minor
                                };
                                let reserved_young_words = heap_capacity_request
                                    .unwrap_or(0)
                                    .max(
                                        current_stack_words.saturating_add(
                                            dreamvm_gc::STACK_HEAP_RESERVED_WORDS,
                                        ),
                                );
                                let mut retained_zero_roots = None;
                                let commit = heap_scope
                                    .collect_with_region_root_inventory_and_max_heap_semantics_lexical(
                                        term_lease,
                                        &capability,
                                        kind,
                                        gc_snapshot.min_heap_size,
                                        reserved_young_words,
                                        |admission| {
                                            let inventory = inventory.admit(admission)?;
                                            let excluded_roots = gc_snapshot
                                                .message_queue_data_off_heap
                                                .then(|| {
                                                    inventory.selected_mailbox_root_range()
                                                });
                                            let (roots, zero_roots, post_collection) =
                                                inventory.into_process_region_collection_parts();
                                            retained_zero_roots = Some(zero_roots);
                                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                                (roots, post_collection, excluded_roots),
                                            )
                                        },
                                    )
                                    .expect("the admitted running inventory must collect");
                                drop(retained_zero_roots);
                                if commit.retirement_incident {
                                    panic!("running collection retired a contained destructor panic");
                                }
                                slot.env.vm_registries.gc_accounting.record(&commit.stats);
                                gc_excluded_cell.set(commit.excluded);
                                gc_reds_cell.set(commit.stats.reduction_cost());
                                did_gc_cell.set(true);
                                true
                            },
                        ))
                        .expect("an active BEAM resident cannot have a native execution owner");
                        if let Some(start) = gc_start {
                            gc_elapsed = start.elapsed();
                        }
                        gc_did_run = should_gc;

                        let proc = active_kernel.process_mut();

                        // Charge the collection's reduction cost to the
                        // process now that the GC closure's `proc.heap` borrow has
                        // released. DREAM runs the GC at the slot boundary, after
                        // the slot's per-instruction `spent` has already folded into
                        // `proc.reductions` (the overshoot-carry block above) and
                        // before the next slot resets `task.interp.fcalls` to
                        // `SLOT_BUDGET`. So the faithful charge is added directly to
                        // the process reduction tally rather than to `fcalls` (which
                        // the reset would discard). The effect matches OTP's
                        // `BUMP_REDS(p, gc_cost(...))`: the GC-heavy process's
                        // reduction count reflects the collection work, pacing it
                        // against allocation-light processes and matching the
                        // proportionality `process_info(reductions)` observers
                        // expect. Scaled by the policy cost multiplier (1:1 under
                        // `LatencyPolicy`) to stay consistent with every other
                        // charge.
                        let gc_reds = gc_reds_cell.get();
                        if gc_reds > 0 {
                            let scaled = (gc_reds as u64)
                                .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR as u64)
                                / LatencyPolicy::COST_MULTIPLIER_DENOMINATOR as u64;
                            proc.reductions = proc.reductions.saturating_add(scaled);
                            slot.env
                                .vm_registries
                                .runtime_metrics
                                .add_reductions(scaled);
                        }

                        // The boundary collection just reset the young region
                        // (and may have grown `young_limit`). Re-arm the soft cap against
                        // the fresh region so the next slot's in-slot cons allocations
                        // count from zero against the current limit. The arena guard
                        // remains installed across collection; only the independent
                        // cap needs re-arming. Inert under the snapshot build.
                        #[cfg(feature = "unsafe-arena")]
                        if did_gc_cell.get() {
                            dreamvm_gc::arm_alloc_pressure_cap(
                                proc.heap.young_limit(),
                                proc.heap.young_len(),
                            );
                            dreamvm_gc::set_stack_words(task.interp.stack_words);
                        }

                        // max_heap_size enforcement: after GC, check if the total
                        // live heap (young + old) or a heap check's prospective
                        // allocation exceeds the process's limit.
                        //
                        // OTP: `erl_gc.c::has_reached_max_heap_size` (line 3699) checks
                        // `used > MAX_HEAP_SIZE_GET(p)`; if true, `reached_max_heap_size`
                        // (line 3710) runs the logger and/or kill path depending on flags.
                        // `reached_max_heap_size` returns non-zero iff MAX_HEAP_SIZE_KILL
                        // is set; OTP callers kill the process on a non-zero return.
                        //
                        // The check runs after every GC, not just full sweeps, and
                        // OTP's charge has TWO parts. Young usage counts each queued
                        // `on_heap` message's words exactly once -- attached-fragment
                        // size or, for a passive receiver whose sender allocated
                        // directly on its heap
                        // (`erl_message.c::erts_try_alloc_message_on_heap`), plain
                        // heap residency (`erl_gc.c::young_gen_usage`). The
                        // minor/major max-heap blocks then add the PROSPECTIVE new
                        // heap block on top of that usage (`erl_gc.c` around lines
                        // 1404-1425 and 1860-1875), so C BEAM kills a mailbox-flooded
                        // process once roughly TWICE its queued words exceed the
                        // limit. DREAM's structural inbox walk below is the surrogate
                        // for that prospective-block term: under `unsafe-arena` the
                        // mailbox already sits in the receiver's young region (the
                        // direct-on-heap shape), so usage + walk lands within one
                        // message of C BEAM's kill point in the mailbox-dominant
                        // regime (differential-locked by
                        // `dream_max_heap_size_mailbox_diff`). Removing the walk as a
                        // "double charge" would silently move the kill point to
                        // roughly twice C BEAM's. `off_heap` messages live in their
                        // own fragments, outside young usage
                        // (`young_gen_usage`'s attached-on-heap-only guard;
                        // `erl_message.c:667-686`), so they contribute zero: an
                        // `off_heap` mailbox has no `max_heap_size` backstop at all.
                        // The register documents the residual gap: with an EMPTY
                        // mailbox DREAM has no prospective-block surrogate and
                        // under-kills live-data-heavy processes relative to C BEAM.
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        if let Some(limit) = proc.flags.max_heap_size {
                            let post_gc = proc.heap.young_len() + proc.heap.old_len();
                            // Check against the pre-collection high-water
                            // (`gc_peak_cell`), not the post-GC occupancy. The copying
                            // collector reclaims dead transients, so the post-GC figure
                            // understates the peak the over-limit allocation forced.
                            // Without arena collection the peak cell stays zero and this
                            // remains the post-GC count.
                            // A heap-check GC sizes the young generation before the
                            // following construction. OTP includes that prospective
                            // heap block in `has_reached_max_heap_size` before
                            // allocating it (`erl_gc.c::minor_collection`), so an
                            // otherwise-empty process cannot reserve past its cap and
                            // escape enforcement until after construction. DREAM's
                            // old generation is not resized by this reservation; use
                            // its live occupancy alongside the new young limit.
                            let reservation_words = heap_capacity_request
                                .map(|_| {
                                    proc.heap.young_limit().saturating_add(proc.heap.old_len())
                                })
                                .unwrap_or(0);
                            // DREAM's physical heap counters omit the separately
                            // stored Y stack. OTP's max-heap calculation includes
                            // it through the allocated young block (`erl_gc.c`
                            // minor_collection: `stack_size = HEAP_END - HEAP_TOP`,
                            // then `next_heap_size(stack_size + ...)`). Keep that
                            // logical lower bound for every collection, including
                            // an explicit GC with no allocation pressure. The
                            // reservation candidate already represents an allocated
                            // combined block, so taking the max avoids double-counting.
                            let logical_used_words = post_gc
                                .max(gc_peak_cell.get())
                                .saturating_add(task.interp.stack_words)
                                .saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
                            let heap_words = post_gc
                                .max(gc_peak_cell.get())
                                .max(reservation_words)
                                .max(logical_used_words);
                            // Charge on-heap mailbox messages by structural
                            // word-size (off-heap msgq is uncounted). Under
                            // `unsafe-arena` this is deliberately IN ADDITION to their
                            // young-region residency inside `heap_words`: the second
                            // charge stands in for OTP's prospective-new-block term
                            // (see the block comment above).
                            let mailbox_words: usize = if proc.flags.message_queue_data_off_heap {
                                0
                            } else {
                                proc.inbox
                                    .message_iter()
                                    .map(|m| m.heap_word_size() as usize)
                                    .sum()
                            };
                            let total = heap_words + mailbox_words;
                            if total > limit {
                                let should_kill = proc.flags.max_heap_size_kill;
                                let should_log = proc.flags.max_heap_size_error_logger;
                                if should_log {
                                    // OTP source: `erl_gc.c::reached_max_heap_size` line 3728:
                                    // `erts_send_error_term_to_logger` when `MAX_HEAP_SIZE_LOG`.
                                    // DREAM emits a `tracing::error!` to the runtime log since
                                    // the OTP error_logger subsystem is the Erlang-side
                                    // `logger` application is unavailable.
                                    // The log fires unconditionally of `kill`; OTP also logs
                                    // when kill=false (the "warn but don't kill" config).
                                    tracing::error!(
                                        total_heap_words = total,
                                        limit_words = limit,
                                        kill = should_kill,
                                        "max_heap_size limit reached"
                                    );
                                }
                                if should_kill {
                                    // Kill the process. Sets ProcessStatus::Exiting so
                                    // that the post-GC intercept below drives the full
                                    // exit cascade before normal result handling. The
                                    // returned `true` arms `max_heap_killed` so we know
                                    // to intercept even if the interpreter returned Ok.
                                    //
                                    // OTP: `erl_gc.c::reached_max_heap_size` returns
                                    // `MAX_HEAP_SIZE_KILL`; the caller at line 1175
                                    // invokes `erts_set_self_exiting(c_p, am_killed)`.
                                    max_heap_killed =
                                        max_heap_size_do_kill(proc, limit, &slot.env.atom_table);
                                }
                            }
                        }

                        #[cfg(feature = "term-heap-kernel-migration")]
                        if let Some(limit) = gc_snapshot.max_heap_size {
                            // OTP keeps an `off_heap` mailbox in message
                            // fragments, outside the process heap and binary
                            // virtual heap. RegionSet keeps the same graphs in
                            // one physical owner, so use the collection's exact
                            // exclusive attribution only after a collection has
                            // established the current root graph. On-heap mode
                            // retains the existing physical accounting.
                            if !gc_snapshot.message_queue_data_off_heap
                                || did_gc_cell.get()
                            {
                                let post_gc_observation = heap_scope.observation();
                                let excluded = gc_excluded_cell.get();
                                let excluded_before = excluded
                                    .young_direct_words_before
                                    .saturating_add(excluded.old_direct_words_before);
                                let excluded_after = excluded
                                    .young_direct_words_after
                                    .saturating_add(excluded.old_direct_words_after);
                                let physical_post_gc = post_gc_observation
                                    .young_len
                                    .saturating_add(post_gc_observation.old_len);
                                let (post_gc, peak, reservation_words, mailbox_words) = if gc_snapshot
                                    .message_queue_data_off_heap
                                {
                                    (
                                        physical_post_gc.saturating_sub(excluded_after),
                                        gc_peak_cell.get().saturating_sub(excluded_before),
                                        post_gc_observation
                                            .max_heap_young_limit
                                            .saturating_add(
                                                post_gc_observation
                                                    .old_len
                                                    .saturating_sub(
                                                        excluded.old_direct_words_after,
                                                    ),
                                            ),
                                        0,
                                    )
                                } else {
                                    (
                                        physical_post_gc,
                                        gc_peak_cell.get(),
                                        heap_capacity_request
                                            .map(|_| {
                                                post_gc_observation
                                                    .young_limit
                                                    .saturating_add(post_gc_observation.old_len)
                                            })
                                            .unwrap_or(0),
                                        gc_snapshot.mailbox_root_words,
                                    )
                                };
                                let logical_used_words = post_gc
                                    .max(peak)
                                    .saturating_add(task.interp.stack_words)
                                    .saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
                                let heap_words = post_gc
                                    .max(peak)
                                    .max(reservation_words)
                                    .max(logical_used_words);
                                let shared_binary_words = if gc_snapshot
                                    .max_heap_size_include_shared_binaries
                                {
                                    let physical = post_gc_observation
                                        .bin_vheap
                                        .saturating_add(post_gc_observation.bin_old_vheap);
                                    if gc_snapshot.message_queue_data_off_heap {
                                        physical.saturating_sub(
                                            excluded
                                                .young_binary_words_after
                                                .saturating_add(
                                                    excluded.old_binary_words_after,
                                                ),
                                        )
                                    } else {
                                        physical
                                    }
                                } else {
                                    0
                                };
                                let total = heap_words
                                    .saturating_add(mailbox_words)
                                    .saturating_add(shared_binary_words);
                                if total > limit {
                                    if gc_snapshot.max_heap_size_error_logger {
                                        tracing::error!(
                                            total_heap_words = total,
                                            limit_words = limit,
                                            kill = gc_snapshot.max_heap_size_kill,
                                            "max_heap_size limit reached"
                                        );
                                    }
                                    if gc_snapshot.max_heap_size_kill {
                                        max_heap_killed = max_heap_size_do_kill(
                                            proc,
                                            limit,
                                            &slot.env.atom_table,
                                        );
                                    }
                                }
                            }
                        }

                        // Capture heap sizes for the system_monitor GC hooks below.
                        // Must happen inside this `proc` borrow before the borrow ends.
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        {
                            gc_heap_young = proc.heap.young_len();
                            gc_heap_old = proc.heap.old_len();
                        }
                        #[cfg(feature = "term-heap-kernel-migration")]
                        {
                            let observation = heap_scope.observation();
                            gc_heap_young = observation.young_len;
                            gc_heap_old = observation.old_len;
                        }
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        if did_gc_cell.get() {
                            completed_system_gcs = proc.drain_pending_system_gc();
                        }
                }

                #[cfg(feature = "term-heap-kernel-migration")]
                if did_gc_cell.get() {
                    if active_kernel
                        .complete_running_selected_system_gc(task, &mut heap_scope)
                        .is_err()
                    {
                        selected_system_task_retry.replace(Some(erl_pid.clone()));
                    }
                }

                // A successful system-GC notification is causally after the
                // collection and its accounting update. `deliver_send` handles
                // both resident and sibling-owned requesters.
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                for request in completed_system_gcs {
                    let reply = Term::tuple(vec![
                        Term::atom(
                            erly_symbols::Atom::from_utf8(b"garbage_collect").expect("static atom"),
                        ),
                        request.request_id.into_term(),
                        Term::atom(erly_symbols::Atom::from_utf8(b"true").expect("static atom")),
                    ]);
                    let _ = active_kernel.with_resident_ops(|residents| residents.deliver_send(
                        &erl_pid,
                        &Term::pid(request.requester),
                        &reply,
                        true,
                    ));
                }

                // system_monitor GC hooks (sm-1: large_heap, sm-2: long_gc).
                //
                // Executed outside the Process borrow so the resident backend is available
                // for message delivery.  The heap sizes were captured above.
                //
                // Read the parsed snapshot once after the GC so both threshold
                // checks share the same consistent read.  This is always a fast
                // path (no lock contention under single-scheduler) and the
                // `large_heap == 0 && long_gc_ms == 0` fast-exit avoids the
                // Term allocation entirely when no monitor is configured.
                //
                // OTP: `erl_gc.c:873-888` -- checked unconditionally after every
                // GC sweep: `erts_system_monitor_long_gc` + `erts_system_monitor_large_heap`.
                if gc_did_run
                    && dreamvm_bif_erlang::trace::system_monitor_gc_on(&slot.env.vm_registries)
                {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    match dreamvm_bif_erlang::trace::system_monitor_sessions_on(
                        &slot.env.vm_registries,
                    ) {
                        Ok(sessions) => {
                            for (_, snap) in sessions {
                                let Some(mon_pid) = snap.pid else {
                                    continue;
                                };
                                mon_pid
                                    .local_parts(active_kernel.identity_domain())
                                    .expect("system monitor target must belong to this VM");
                                if snap.large_heap > 0
                                    && gc_heap_young.saturating_add(gc_heap_old) >= snap.large_heap
                                {
                                    let event = SelectedSystemMonitorEvent::LargeHeap {
                                        process: erl_pid.clone(),
                                        young_words: gc_heap_young,
                                        old_words: gc_heap_old,
                                    };
                                    let _ = queue_selected_system_monitor_event(
                                        &selected_system_monitor_sender,
                                        &mon_pid,
                                        event,
                                    );
                                }
                                if snap.long_gc_ms > 0
                                    && gc_elapsed
                                        > std::time::Duration::from_millis(snap.long_gc_ms)
                                {
                                    let event = SelectedSystemMonitorEvent::LongGc {
                                        process: erl_pid.clone(),
                                        young_words: gc_heap_young,
                                        old_words: gc_heap_old,
                                        elapsed_ms: gc_elapsed.as_millis() as u64,
                                    };
                                    let _ = queue_selected_system_monitor_event(
                                        &selected_system_monitor_sender,
                                        &mon_pid,
                                        event,
                                    );
                                }
                            }
                        }
                        Err(_) => tracing::error!(
                            target: "dreamvm_sched::system_monitor",
                            "system-monitor GC session snapshot capacity refused"
                        ),
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                        &slot.env.vm_registries,
                    );
                    // Call emit if a monitor pid is configured, regardless of
                    // threshold values: the threshold checks inside determine
                    // whether each individual message fires.  A threshold of 0
                    // means "fire on any measurable event", so we always call in
                    // and let the inner checks decide.
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    if let Some(ref mon_pid) = snap.pid {
                        let mon_pid_clone = mon_pid.clone();
                        mon_pid_clone
                            .local_parts(active_kernel.identity_domain())
                            .expect("system monitor target must belong to this VM");
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        active_kernel.with_resident_ops(|residents| {
                            emit_gc_monitor_messages(
                                residents,
                                &erl_pid,
                                &slot.env.atom_table,
                                &snap,
                                gc_heap_young,
                                gc_heap_old,
                                gc_elapsed,
                            );
                        });
                        // Default delivery needs an explicit wake. Selected
                        // host ingress couples the wake to resident publication.
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        if active_kernel
                            .with_process(&mon_pid_clone, |p| p.wake_eligible())
                            .unwrap_or(false)
                        {
                            active_kernel.with_rescheduled_process_mut(&mon_pid_clone, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                        }
                    }
                }

                // Chain B: emit the gc end event now that the proc borrow is
                // released and we can call `table.send()`.
                //
                // OTP: `trace_gc(p, gc_trace_end_tag, ...)` fires AFTER the GC
                // sweep (erl_trace.c:1439).  The matching start event was already
                // emitted BEFORE the proc borrow block above, so tracer processes
                // see the correct causal ordering: start before the pause, end
                // after. `gc_trace_end_tag` is set on the branch that actually
                // ran (`erl_gc.c:822`, `:835`); `major_sweep` is that same branch
                // decision, so the pair is always minor/minor or major/major.
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                if did_gc_cell.get()
                    && let Some(tracer_pid) = &gc_tracer
                {
                    use dreamvm_bif_erlang::trace::emit_gc_event;
                    let after = active_kernel
                        .with_process(&erl_pid, |p| p.gc_info_snapshot())
                        .unwrap_or_default();
                    // OTP's `wordsize` on a `gc_*_end` event is `reclaimed_now`
                    // (`erl_gc.c:810`, `:870`) -- `size_before - size_after`.
                    // The two collection kinds account for it differently:
                    // a minor pass takes `size_before` as the young usage and
                    // charges promotions into `size_after` (`erl_gc.c:1374`,
                    // `:1476`), while a full sweep adds the old heap to
                    // `size_before` and ends with no old heap at all
                    // (`erl_gc.c:1844`, `:1922`). Total live words before minus
                    // total live words after is exactly both: for a minor pass
                    // the old-heap terms cancel down to OTP's promotion charge,
                    // and for a full sweep the after-term is zero. Saturating
                    // because a pass cannot reclaim a negative amount.
                    let live_before =
                        heap_before_gc.saturating_add(gc_snapshot.gc_info.old_heap_size);
                    let live_after = after.heap_size.saturating_add(after.old_heap_size);
                    let reclaimed = live_before.saturating_sub(live_after);
                    active_kernel.with_resident_ops(|residents| {
                        emit_gc_event(
                            residents,
                            &erl_pid,
                            tracer_pid,
                            if major_sweep {
                                "gc_major_end"
                            } else {
                                "gc_minor_end"
                            },
                            reclaimed,
                            &after,
                        );
                    });
                }

                // Truncate y_stack latent slots: anything above y_gc_extent is
                // now unreachable (no active catch frame can restore y_top above
                // it) and was not a GC root, so dropping it here is safe.
                // This converts the "max-seen" memory characteristic to
                // "current" for processes that grow the Y-stack once then
                // shrink.  The y_stack.len() >= y_top invariant is preserved
                // because y_gc_extent >= y_top by construction.
                //
                // Do not truncate under the arena collector.
                // `y_gc_extent == y_stack.len()` (the full stack is rooted, since a
                // latent slot above `y_top` can hold a live cell a later return /
                // catch brings back), so the latent slots are
                // GC roots and must not be dropped. Truncating a rooted slot would
                // discard a live cell the trace just relocated. The "max-seen ->
                // current" shrink optimisation is unavailable with arena collection (a minor
                // memory over-approximation, paired with the full-stack rooting).
                #[cfg(not(feature = "unsafe-arena"))]
                {
                    task.interp.truncate_suspended_y_roots(y_gc_extent);
                }

                // msacc: the GC sweep span (`gc_elapsed`, the `gc_minor`/`gc_major`
                // pass bracketed by `gc_start`/`gc_start.elapsed()` above) is the
                // `gc` state. Only charged when a collection actually ran this slot.
                // Recorded inside this block while `gc_did_run` / `gc_elapsed` are
                // in scope.
                if msacc_on && gc_did_run {
                    slot.msacc_acc.record(
                        dreamvm_bif_erlang::msacc::MsaccState::Gc,
                        gc_elapsed.as_nanos() as u64,
                    );
                }
            }

            // End the arena scope before any result arm may exit the process.
            // Region replacement during GC keeps the young field's
            // address stable, so the original guard remains authoritative; no
            // collection path re-installs thread-local state behind its back.
            #[cfg(feature = "unsafe-arena")]
            drop(arena_guard);

            // max_heap_size kill intercept.
            //
            // When the post-slot GC detected a heap-limit breach and set
            // `max_heap_killed = true`, the `proc.status` is already
            // `ProcessStatus::Exiting`. The `result` below is whatever the
            // interpreter returned THIS slot (e.g. `Err(Yielded)`, `Ok(value)`,
            // `Err(WaitingForMessage)`). If we let `match result` proceed normally
            // the wrong handler fires: a `Yielded` arm would set status back to
            // `Runnable` and re-enqueue the process, silently undoing the kill.
            //
            // Intercept here: drive the exit cascade immediately with reason
            // `killed` (OTP: `erts_set_self_exiting(c_p, am_killed)` at
            // erl_gc.c:1177; gc_SUITE.erl:202 confirms the DOWN reason is `killed`).
            // The common resident-owner exit cascade pushes DOWN signals to
            // monitors and EXIT signals to linked processes, so observers receive
            // the correct reason rather than never receiving anything.
            if max_heap_killed {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let killed_atom = Term::atom_indexed(
                    slot.env
                        .atom_table
                        .intern("killed")
                        .expect("atom table cap"),
                );
                #[cfg(feature = "term-heap-kernel-migration")]
                let killed_atom =
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("killed"));
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let result = OwnedTerm::portable_small(0)
                        .expect("zero belongs to the portable small domain");
                    let completion = PendingActiveBeamCompletion::new(
                        erl_pid.clone(),
                        result,
                        PostBeamSlotEffect::None,
                    );
                    active_kernel
                        .exit(
                            task,
                            &mut heap_scope,
                            crate::process_kernel::ActiveSelectedExitReason::from_owned(killed_atom),
                            completion,
                        )
                        .expect("active BEAM terminal prevalidation must match its exact lease");
                    finish_slot!(RunResult::Waiting(erl_pid));
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                {
                let node_down = {
                    slot.close_owned_ports_with_reason(&mut active_kernel, &erl_pid, &killed_atom);
                    slot.cleanup_owned_ets_tables(&mut active_kernel, &erl_pid);
                    slot.cleanup_owned_resources(&erl_pid);
                    let node_down = slot.apply_application_controller_exit_policy(
                        &active_kernel,
                        &erl_pid,
                        &killed_atom,
                    );
                    slot.emit_exit_trace(&mut active_kernel, &erl_pid, killed_atom.clone());
                    node_down
                };
                if select_active_exit!(ExitReason::Abnormal(killed_atom.clone()))
                    .expect("active BEAM terminal prevalidation must match its exact lease")
                    == crate::process_kernel::ResidentTerminalSelection::Deferred
                {
                    finish_slot!(RunResult::Waiting(erl_pid));
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                if let Some(reason) = node_down {
                    finish_slot!(RunResult::NodeTerminated(reason));
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let result = Term::from(0i64);
                finish_slot!(RunResult::Exited(
                    erl_pid,
                    crate::SchedulerExitReason::Abnormal(killed_atom),
                    result,
                ));
                }
            }

            let slot_result = match result {
                Ok(return_value) => {
                    on_load_returned = true;
                    // Process returned normally. Capture X[0] before removing the
                    // task so callers (e.g. `Vm::run_scheduled`) can read the result.
                    // The return value escapes the dying process, but its
                    // cons cells are arena-resident in the heap `exit_process` drops
                    // below, so detach it into the off-heap form first.
                    #[cfg(all(
                        feature = "unsafe-arena",
                        not(feature = "term-heap-kernel-migration")
                    ))]
                    let return_value = return_value.copy_into(&mut dreamvm_term::Arena::off_heap());
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let return_value = owned_return_value
                        .take()
                        .expect("a selected terminal detaches X0 before publication");
                    // KA-3 get_until trampoline: if this is a transient file-device
                    // applier, its return value IS the apply result (`{stop, R, Buf}`
                    // or a continuation). Deliver it to the device before the heap
                    // dies. A no-op for every other process.
                    post_effect = PostBeamSlotEffect::ApplyResult {
                        pid: erl_pid.clone(),
                        result: return_value.clone(),
                    };
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let completion = PendingActiveBeamCompletion::new(
                            erl_pid.clone(),
                            return_value,
                            std::mem::replace(&mut post_effect, PostBeamSlotEffect::None),
                        );
                        active_kernel
                            .exit(
                                task,
                                &mut heap_scope,
                                crate::process_kernel::ActiveSelectedExitReason::Normal,
                                completion,
                            )
                            .expect(
                                "active BEAM terminal prevalidation must match its exact lease",
                            );
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    // Post-mortem #4: close ports owned by this process.
                    // OTP: `erts_do_exit_process` -> `erts_port_release` for each
                    // owned port. We close before `exit_process` so the port resources
                    // are freed before monitors/links see the death signal.
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        slot.close_owned_ports(&mut active_kernel, &erl_pid);
                        slot.cleanup_owned_ets_tables(&mut active_kernel, &erl_pid);
                        slot.cleanup_owned_resources(&erl_pid);
                    }
                    // A master exiting `normal` only takes the node down for a
                    // `permanent` app; check before exit_process consumes the pid.
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let normal_atom = Term::atom_indexed(
                        slot.env
                            .atom_table
                            .intern("normal")
                            .expect("atom table cap"),
                    );
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                    let node_down = {
                        let node_down = slot.apply_application_controller_exit_policy(
                            &active_kernel,
                            &erl_pid,
                            &normal_atom,
                        );
                        slot.emit_exit_trace(&mut active_kernel, &erl_pid, normal_atom.clone());
                        node_down
                    };
                    if select_active_exit!(ExitReason::Normal)
                        .expect("active BEAM terminal prevalidation must match its exact lease")
                        == crate::process_kernel::ResidentTerminalSelection::Deferred
                    {
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    if let Some(reason) = node_down {
                        finish_slot!(RunResult::NodeTerminated(reason));
                    }
                    RunResult::Exited(
                        erl_pid,
                        crate::SchedulerExitReason::Normal,
                        return_value,
                    )
                    }
                }
                Err(InterpError::WaitingForMessage { resume_ip }) => {
                    // Process blocked on receive. Park it in the Store without
                    // re-enqueuing it. The process will be woken when a
                    // message arrives (via a future send that generates a wakeup).
                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                    // Store the resume IP so the process resumes at the correct point.
                    task.interp.ip = resume_ip;
                    // Delivery-arrived-while-running race (OTP
                    // `erts_proc_notify_new_sig`): a message or signal can land
                    // after this process's last receive scan but before the slot
                    // commits its park. Re-check after parking so the process
                    // cannot sleep over inbox work that is already present.
                    if slot.unpark_if_pending_inbox(&mut active_kernel, &erl_pid) {
                        finish_slot!(RunResult::Yielded(erl_pid));
                    }
                    RunResult::Waiting(erl_pid)
                }
                Err(InterpError::WaitingForTimeout {
                    resume_ip,
                    timeout_ip,
                    timeout_ms,
                }) => {
                    // Process blocked on `receive ... after T` with a finite T. Park
                    // it like `WaitingForMessage`, AND arm a receive-after timer so
                    // the scheduler wakes it when the deadline passes even if no
                    // message ever arrives.
                    //
                    // Two resume paths:
                    //   - a message arrives first -> the message-wakeup drain
                    //     re-enqueues the process at `resume_ip` (the LoopRec) and
                    //     `RemoveMessage` cancels this timer on a successful match;
                    //   - the timer fires first -> `expire_timers` records
                    //     `timeout_ip` as the resume point and flips the process
                    //     Runnable; `resume_after_timeout` sets `task.interp.ip =
                    //     timeout_ip` before re-enqueueing.
                    //
                    // OTP: `wait.execute` parks at the LoopRec label and the proc
                    // timer (set by `wait.src`/`wait.int`) overrides `c_p->i` to the
                    // post-`wait_timeout` instruction on expiry (`emu/msg_instrs.tab`).
                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                    task.interp.ip = resume_ip;
                    let deadline = dreamvm_timer::now_ms().saturating_add(timeout_ms);
                    active_kernel.arm_receive_timer(&erl_pid, deadline, timeout_ip);
                    // Wake the daemon's idle select at the timer deadline. The
                    // daemon parks an idle scheduler on a flat backstop timeout that
                    // does NOT consult `next_timer_deadline`; without this, a parked
                    // `receive ... after T` (the only runnable-blocker) is not
                    // re-driven until the multi-second backstop fires. That stalled
                    // OTP `global`'s locker, whose `select_node` runs off a ~200ms
                    // `after` timeout -- the whole resolver exchange crawled at the
                    // backstop cadence. Firing the existing idle-wake `Notify` at the
                    // deadline lets the daemon re-run `run_one` (and `expire_timers`)
                    // on time. Only when a tokio runtime is active (daemon /
                    // acceptance); bare-unit schedulers have no idle select to wake.
                    slot.schedule_timer_wake(timeout_ms);
                    // Same delivery-arrived-while-running race as the
                    // `WaitingForMessage` arm. The armed receive timer stays live:
                    // `RemoveMessage` cancels it on a match, or it fires normally
                    // when the pending inbox entry does not satisfy the receive.
                    if slot.unpark_if_pending_inbox(&mut active_kernel, &erl_pid) {
                        finish_slot!(RunResult::Yielded(erl_pid));
                    }
                    RunResult::Waiting(erl_pid)
                }
                Err(InterpError::Yielded { resume_ip }) => {
                    // A.3: the process exhausted its reduction budget, or selected
                    // `erlang:yield/0` explicitly surrendered through its direct
                    // ProcessBIF disposition. Unlike a receive, it stays `Runnable`:
                    // re-enqueue it at the tail of its priority class, after processes
                    // already runnable at that priority. This is what prevents a tight
                    // loop in one process from starving another runnable process.
                    //
                    // `fcalls` is reset to `SLOT_BUDGET` at the top of the next
                    // `run_one` slot that dequeues this PID, so the budget is fresh
                    // on resume.
                    //
                    // OTP reduction exhaustion reaches `erts_schedule` when `fcalls`
                    // goes non-positive. Loader-selected `i_yield` instead publishes
                    // `true`, saves the next continuation, and returns to
                    // `do_schedule` (`emu/ops.tab`, `emu/trace_instrs.tab`). Both
                    // dispositions place the caller at its priority queue tail.
                    task.interp.ip = resume_ip;
                    if selected_native_fiber_wait {
                        RunResult::Waiting(erl_pid)
                    } else {
                        active_kernel.process_mut().status = ProcessStatus::Runnable;
                        RunResult::Yielded(erl_pid)
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                Err(error @ InterpError::OperandMaterializationFailed(_)) => {
                    // The exact unpublished request was retired before this
                    // result reached the scheduling boundary. Keep the process
                    // resident and surface the typed VM failure without
                    // disguising it as reduction fairness.
                    RunResult::Exception(erl_pid, error)
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                Err(error @ InterpError::SelectValMaterializationFailed(_)) => {
                    RunResult::Exception(erl_pid, error)
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                Err(InterpError::SelectedInetControlRequested { request }) => {
                    let dreamvm_interp::SelectedInetControlRequest {
                        caller,
                        new_owner,
                        source,
                        ack,
                        final_trap,
                        resume_ip,
                    } = request;

                    // The exact Ack waiter becomes the resident's final trap
                    // before reader quiescence can publish any effect. Every
                    // later cutoff and mailbox-forwarding retry retains this
                    // same future; there is no post-retarget trap admission.
                    slot.finish_pending_fiber_bootstrap(&active_kernel, &erl_pid);
                    if !active_kernel.install_pending_trap(&erl_pid, final_trap) {
                        // Trap-seat refusal precedes every provider effect.
                        // Retiring the untouched source preserves the old
                        // owner and reader mode; Ack fail-closes after the sole
                        // Wait has already been rejected.
                        drop(source);
                        drop(ack);
                        active_kernel.install_running_resident_transaction_failure(
                            task,
                            &mut heap_scope,
                        );
                        active_kernel.process_mut().status = ProcessStatus::Runnable;
                        RunResult::Yielded(erl_pid)
                    } else {
                    task.interp.ip = resume_ip;

                    let sender = slot.io.inet_control_tx.clone();
                    let notify = Arc::clone(&slot.io.socket_delivery_notify);
                    match tokio::runtime::Handle::try_current() {
                        Ok(handle) => {
                            handle.spawn(async move {
                                match source.begin_quiesce().await {
                                    Ok(source) => sender.send(crate::io::SelectedInetControlQuiesced {
                                        caller,
                                        new_owner,
                                        source,
                                        ack,
                                    }),
                                    Err(result) => ack.complete(result),
                                }
                                notify.notify_one();
                            });
                        }
                        Err(_) => {
                            // No provider work started. Dropping the source
                            // preserves the old owner and Ack publishes the
                            // fail-closed result into the installed waiter.
                            drop(source);
                            ack.complete(
                                dreamvm_resources::inet_control::SelectedInetControlResult::Error(
                                    dreamvm_resources::inet_control::SelectedInetControlError::Einval,
                                ),
                            );
                            notify.notify_one();
                        }
                    }
                    RunResult::Waiting(erl_pid)
                    }
                }
                Err(InterpError::Trapped { resume_ip, future }) => {
                    // The process called a blocking I/O BIF that trapped.
                    //
                    // The BIF returned `NativeOutcome::Trap(future)` directly. Install
                    // the future on the process's `pending_trap` slot;
                    // `resume_completed_traps` polls it.
                    //
                    // Park the process in the DISTINCT `TrapWaiting` state (NOT
                    // `Waiting`): its IP is already advanced past the call and X[0]
                    // holds a placeholder, so a message/signal/monitor-DOWN
                    // arriving mid-trap must NOT wake it prematurely. The SOLE
                    // exit from trap-park is `resume_completed_traps`.
                    slot.finish_pending_fiber_bootstrap(&active_kernel, &erl_pid);
                    active_kernel.install_pending_trap(&erl_pid, future.0);
                    task.interp.ip = resume_ip;
                    RunResult::Waiting(erl_pid)
                }
                Err(InterpError::ModuleActivationPending { resume_ip }) => {
                    let future = task
                        .interp
                        .take_module_activation_retry_future()
                        .expect("module activation retry retains one exact waiter");
                    slot.finish_pending_fiber_bootstrap(&active_kernel, &erl_pid);
                    if !active_kernel.install_pending_trap(&erl_pid, future) {
                        task.interp.cancel_module_activation_retry();
                        RunResult::Exception(
                            erl_pid,
                            InterpError::ModuleActivationRetryInstallFailed,
                        )
                    } else {
                        task.interp.ip = resume_ip;
                        RunResult::Waiting(erl_pid)
                    }
                }
                Err(InterpError::CallablePurgePending { resume_ip }) => {
                    // Callable admission is closed while an exact old-generation
                    // purge attempt is pending. Park on that attempt's wakeable
                    // resolution and re-run the original call after slot entry
                    // restores its saved terms.
                    let future = task
                        .interp
                        .take_callable_admission_future()
                        .expect("callable admission park retains one retry receiver");
                    slot.finish_pending_fiber_bootstrap(&active_kernel, &erl_pid);
                    active_kernel.install_pending_trap(&erl_pid, future);
                    task.interp.ip = resume_ip;
                    RunResult::Waiting(erl_pid)
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Err(InterpError::AwaitingMailbox { resume_ip, spec }) => {
                    // A native body returned `NativeOutcome::AwaitMailbox`.
                    // Install the await STATE on the process (watermark 0 -- the
                    // first slot-entry scan reads the whole inbox -- with the
                    // current removals snapshot), arm an `AwaitTimeout` wheel entry
                    // when the spec carries a deadline, set `trap_wants_mailbox`,
                    // advance the interp ip past the awaiting call, and re-enqueue
                    // the process Runnable. The re-enqueue (rather than a park)
                    // gives it an IMMEDIATE resolution slot so an already-queued
                    // match resolves without waiting for a fresh arrival; a miss
                    // re-parks `TrapWaiting` via `MailboxAwaitContinue`. Subsequent
                    // arrivals wake it through the shipped `wake_eligible` sites
                    // (`trap_wants_mailbox` is in the predicate).
                    let deadline = absolute_deadline(dreamvm_timer::now_ms(), spec.deadline_ms);
                    let timeout_ref =
                        deadline.and_then(|d| active_kernel.arm_await_timeout(&erl_pid, d));
                    active_kernel.with_rescheduled_process_mut(&erl_pid, |proc| {
                        let removals_snapshot = proc.inbox.removals();
                        proc.mailbox_await = Some(Box::new(dreamvm_process::MailboxAwaitState {
                            spec: *spec,
                            watermark: 0,
                            removals_snapshot,
                            timed_out: false,
                            timeout_ref,
                        }));
                        proc.trap_wants_mailbox = true;
                        proc.status = ProcessStatus::Runnable;
                    });
                    task.interp.ip = resume_ip;
                    RunResult::Yielded(erl_pid)
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Err(InterpError::MailboxAwaitContinue) => {
                    // Slot-entry resolution found no match and no timeout
                    // (a spurious arrival wake). The `mailbox_await` state stays
                    // installed; re-park `TrapWaiting` WITHOUT re-arming the timer.
                    // The shipped `wake_eligible` sites (mailbox / signal / monitor
                    // / link / `AwaitTimeout` fire) wake it again on the next event.
                    active_kernel.with_rescheduled_process_mut(&erl_pid, |proc| {
                        proc.status = ProcessStatus::TrapWaiting;
                    });
                    RunResult::Waiting(erl_pid)
                }
                Err(InterpError::Hibernate { continuation }) => {
                    // Both hibernate forms use one scheduler operation. The typed
                    // continuation makes the lifecycle difference executable:
                    // hibernate/0 retains the caller and implies one live `ok` X
                    // register; hibernate/3 has already discarded the complete
                    // caller and carries the target MFA arity.
                    slot.hibernate_park(
                        &mut active_kernel,
                        task,
                        #[cfg(feature = "term-heap-kernel-migration")]
                        &mut heap_scope,
                        continuation,
                    )
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                Err(InterpError::ResidentExceptionUncaughtReady { terminal }) => {
                    let (
                        class,
                        flags,
                        value,
                        stacktrace,
                        caught_reason,
                        exception_from,
                    ) = terminal.into_parts();
                    debug_assert!(exception_from.is_empty());
                    slot.select_active_uncaught_exception(
                        &mut active_kernel,
                        task,
                        &mut heap_scope,
                        &erl_pid,
                        class,
                        flags,
                        value,
                        stacktrace,
                        caught_reason,
                        None,
                        &mut post_effect,
                    );
                    RunResult::Waiting(erl_pid)
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Err(InterpError::Exception(exc)) => {
                    // Uncaught-exception trace: surfaces class + reason + first
                    // stack frame. Enable with
                    // `DREAM_LOG=dreamvm_sched::exceptions=trace`.
                    if tracing::enabled!(
                        target: "dreamvm_sched::exceptions",
                        tracing::Level::TRACE
                    ) {
                        let frame0 = exc.captured_stack.as_deref().and_then(|s| {
                            if let ReprView::Cons(pair_h, _pair_t) = s.view() {
                                Some(format!("{:?}", pair_h))
                            } else {
                                None
                            }
                        });
                        tracing::trace!(
                            target: "dreamvm_sched::exceptions",
                            pid = slot.fmt_pid(&active_kernel, &erl_pid).as_str(),
                            class = ?exc.class,
                            reason = ?exc.value,
                            frame0 = frame0.as_deref().unwrap_or("none"),
                            "uncaught_exception",
                        );
                    }
                    // Uncaught exception: extract the reason term and determine exit kind.
                    //
                    // BEAM semantics: `erlang:exit(normal)` is a normal exit -- no
                    // signal propagation to linked processes, DOWN reason = `normal`.
                    // Only `Class::Exit` with reason atom `normal` qualifies; all
                    // other exception classes (error, throw) and non-normal exit
                    // reasons are treated as abnormal exits.
                    //
                    // OTP `beam_common.c::handle_error` -> `terminate_proc` shapes
                    // the exit reason as `{Value, Stack}` for the error class so a
                    // linked process / supervisor sees the failure site in
                    // `{'EXIT', From, Reason}`. DREAM mirrors: when
                    // `exc.captured_stack` is present (set by `raise_exception`
                    // at the uncaught-raise site for `Class::Error`), the
                    // propagated reason is `{value, stack}`; otherwise the bare
                    // value (Exit class, or no stack captured).
                    //
                    // An uncaught `throw` is promoted HERE, at the termination
                    // boundary, to `error:{nocatch, V}` -- exactly C BEAM's
                    // `terminate_proc` (`beam_common.c:512-515`): the propagated
                    // reason is `{{nocatch, V}, Stack}`, and the process now
                    // reports + propagates as an error class (so linked /
                    // monitoring processes see `{{nocatch, V}, Stack}`, not the
                    // bare thrown value). The class stayed `throw` up to this
                    // point (the oracle / re-raise layers observe the unpromoted
                    // throw); from here it is error-class for the report gate
                    // below.
                    let promoted_to_error = exc.class == ExceptionClass::Throw;
                    let reason_term = match (&exc.class, exc.captured_stack.as_deref()) {
                        (ExceptionClass::Error, Some(stack)) => {
                            dreamvm_term::Term::tuple(vec![exc.value.clone(), stack.clone()])
                        }
                        (ExceptionClass::Throw, stack) => {
                            let nocatch = dreamvm_term::Term::atom_indexed(
                                slot.env
                                    .atom_table
                                    .intern("nocatch")
                                    .expect("atom table cap exceeded for 'nocatch'"),
                            );
                            let value = dreamvm_term::Term::tuple(vec![nocatch, exc.value.clone()]);
                            match stack {
                                Some(stack) => {
                                    dreamvm_term::Term::tuple(vec![value, stack.clone()])
                                }
                                None => value,
                            }
                        }
                        _ => exc.value.clone(),
                    };
                    // The exit reason and returned exception escape the
                    // dying process, but their cons cells are arena-resident in the
                    // process's young/old `Region` -- which `exit_process` below
                    // drops (bulk-reclaiming the cells). Copy them into the
                    // heap-independent off-heap `Box`-RAII form BEFORE the heap dies,
                    // or the escaped term dangles (a cross-boundary escape the same
                    // way as message sends and ETS. With the snapshot collector this
                    // is a clone because the terms already have independent RAII spines.
                    #[cfg(feature = "unsafe-arena")]
                    let mut exc = exc;
                    #[cfg(feature = "unsafe-arena")]
                    let reason_term = reason_term.copy_into(&mut dreamvm_term::Arena::off_heap());
                    #[cfg(feature = "unsafe-arena")]
                    exc.detach_from_arena();
                    let is_normal_exit = exc.class == ExceptionClass::Exit
                        && matches!(reason_term.view(), ReprView::Atom(a)
                        if a.atom().as_str() == "normal");
                    // Eval preserves the exception class/reason/stacktrace split.
                    // The file-device and native-callback routes still receive
                    // OTP `catch`'s `{'EXIT', Reason}` shape.
                    let stacktrace = exc
                        .captured_stack
                        .as_deref()
                        .cloned()
                        .unwrap_or_else(Term::nil);
                    let emulator_report = PendingEmulatorErrorReport::capture(
                        active_kernel.process(),
                        slot.env.vm_registries.system_flags.system_logger(),
                    );
                    post_effect = PostBeamSlotEffect::ApplyException {
                        pid: erl_pid.clone(),
                        class: exc.class,
                        reason: exc.value.clone(),
                        stacktrace,
                        caught_reason: reason_term.clone(),
                        log_if_undelivered: exc.class == ExceptionClass::Error || promoted_to_error,
                        emulator_report,
                    };
                    // Post-mortem #4: close ports owned by this process.
                    slot.close_owned_ports_with_reason(&mut active_kernel, &erl_pid, &reason_term);
                    slot.cleanup_owned_ets_tables(&mut active_kernel, &erl_pid);
                    slot.cleanup_owned_resources(&erl_pid);
                    if is_normal_exit {
                        // `exit(normal)` is a clean process termination, not an
                        // exception: C BEAM's `op_normal_exit` calls
                        // `erts_do_exit_process(c_p, am_normal)` and the scheduler
                        // returns normally (`beam_emu.c:505-514`). Report it as
                        // `Exited` so callers (e.g. `run_entry`) see a successful
                        // exit rather than `Err`.
                        // `exit(normal)` from a master only takes a permanent
                        // app's node down.
                        let node_down =
                            slot.apply_application_controller_exit_policy(&active_kernel, &erl_pid, &reason_term);
                        slot.emit_exit_trace(&mut active_kernel, &erl_pid, reason_term.clone());
                        if select_active_exit!(ExitReason::Normal)
                            .expect("active BEAM terminal prevalidation must match its exact lease")
                            == crate::process_kernel::ResidentTerminalSelection::Deferred
                        {
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        if let Some(reason) = node_down {
                            finish_slot!(RunResult::NodeTerminated(reason));
                        }
                        RunResult::Exited(erl_pid, ExitReason::Normal, reason_term)
                    } else {
                        // Emulator crash report. C BEAM's `beam_common.c::
                        // terminate_proc` emits an `=ERROR REPORT====` to the dying
                        // process's group leader when the primary exception flag
                        // `EXF_LOG` is set -- i.e. the *error* class only (a `throw`
                        // that escaped all catch frames is promoted to
                        // `error:{nocatch, V}`, so it carries `EXF_LOG` too). The
                        // `exit`-class family (`exit(Reason)`) does NOT carry
                        // `EXF_LOG` and stays quiet. proc_lib processes (gen_server,
                        // supervisor) never reach here with `EXF_LOG`: they trap
                        // their own crash, log the SASL report, and re-exit with an
                        // `exit`-class `{Reason, Stack}`. So gating on the error
                        // class matches OTP exactly -- one report for an uncaught
                        // plain-`spawn` error, none for the OTP-process path.
                        // `promoted_to_error` covers the uncaught throw promoted to
                        // `error:{nocatch, V}` just above.
                        //
                        // `caller_took_the_exception` is the same exemption OTP
                        // gets for free: a transient applier with a waiting
                        // caller is DREAM's `erpc:execute_call`, and an
                        // exception a `try ... catch` consumes never sets
                        // `EXF_LOG`. Measured on the pinned OTP 29.0.5,
                        // `erpc:call(node(), erlang, error, [boom])` returns the
                        // exception to its caller and prints nothing.
                        // An abnormal master exit takes the node down for
                        // permanent/transient apps (the start-type policy).
                        let node_down =
                            slot.apply_application_controller_exit_policy(&active_kernel, &erl_pid, &reason_term);
                        slot.emit_exit_trace(&mut active_kernel, &erl_pid, reason_term.clone());
                        if select_active_exit!(ExitReason::Abnormal(reason_term))
                            .expect("active BEAM terminal prevalidation must match its exact lease")
                            == crate::process_kernel::ResidentTerminalSelection::Deferred
                        {
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        if let Some(reason) = node_down {
                            finish_slot!(RunResult::NodeTerminated(reason));
                        }
                        RunResult::Exception(erl_pid, InterpError::Exception(exc))
                    }
                }
                Err(InterpError::ModuleNotLoaded { module, resume_ip }) => {
                    // A cross-module call or apply targeted a module
                    // not in the dispatch table. Resolve + load it on the code path
                    // (OTP error_handler:undefined_function/3 -> code:ensure_loaded/1),
                    // then RE-RUN the slot at `resume_ip` (the same call instruction).
                    //
                    // Task #109: in Embedded mode the autoload attempt is skipped
                    // entirely. OTP: `code.erl:ensure_loaded/1` returns
                    // `{error, embedded}` without touching the code path.
                    // DREAM mirrors this by arming `failed_autoload` directly so the
                    // re-run raises a catchable `undef` (same path as `nofile`).
                    //
                    // Interactive mode: the two failure modes both arm `failed_autoload`
                    // so the dispatch site re-runs and raises a catchable undef
                    // (degrade-not-crash per resilience.md), but they have
                    // very different debugging stories:
                    //
                    // - **`Ok(false)` (NoFile).** The module name has no
                    //   `<module>.beam` on the code path. This is the OTP-compat
                    //   case (`code:ensure_loaded/1` returns `{error, nofile}`);
                    //   silent is correct.
                    // - **`Err(_)` (Parse / Lower / Io).** The `.beam` was
                    //   resolved on disk but loading failed. This is *almost
                    //   certainly a DREAM gap* (a missing BIF the lower needs,
                    //   a malformed user `.beam` is the only legitimate case),
                    //   and silently armed undef is what made the iter-14
                    //   "autoload-then-undef on an exported function" trace
                    //   misleading -- the dispatch site raised undef on the
                    //   MFA it was *trying* to resolve, never naming the
                    //   load error on the (different) module. Route the
                    //   error to the trace stream so a
                    //   `DREAM_LOG=dreamvm_interp=trace` run surfaces "load
                    //   failed: UnknownBif erlang:band/2" directly.
                    dreamvm_interp::trace_autoload_entry(module.atom().as_str());
                    task.interp.ip = resume_ip;
                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                    post_effect = PostBeamSlotEffect::Autoload {
                        pid: erl_pid.clone(),
                        module,
                    };
                    RunResult::Waiting(erl_pid)
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Err(InterpError::ExternalFunAutoloadResolved { module }) => {
                    // The interpreter has staged either the exact callback or
                    // its catchable terminal, but deliberately yielded before
                    // executing either. Retire only this module's old waiter
                    // membership while this exact active lease still excludes
                    // every sibling scheduler, then publish Runnable through
                    // ordinary lease settlement. A later callback can therefore
                    // never join module B while still indexed on A.
                    slot.env
                        .autoload
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .discard_waiter_exact(&erl_pid, &module);
                    active_kernel.with_rescheduled_process_mut(&erl_pid, |proc| {
                        proc.status = ProcessStatus::Runnable;
                    });
                    RunResult::Yielded(erl_pid)
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Err(InterpError::ApplyFunRequested {
                    execution:
                        execution @ dreamvm_error::ApplyFunExecution::ExternalAutoloadPending {
                            ..
                    },
                    resume_ip,
                    omit_raise_site_frame,
                    cont,
                }) => {
                    // The native higher-order BIF has advanced exactly once,
                    // but its stock-handler external callback has no callee
                    // owner, sentinel, or instruction pointer until autoload
                    // reaches a terminal. The interpreter already retained the
                    // full caller generation and saved its restricted shared
                    // dispatch handle. Install the rooted callback and Waiting
                    // state before exposing the module-load effect.
                    assert!(
                        active_kernel.with_process(&erl_pid, |p| p.pending_trap.is_none())
                            .unwrap_or(true),
                        "pending external-fun autoload cannot overlap a trap"
                    );
                    let target_module = match &execution {
                        dreamvm_error::ApplyFunExecution::ExternalAutoloadPending {
                            target_module,
                            ..
                        } => target_module.clone(),
                        _ => unreachable!("the arm matches external autoload"),
                    };
                    assert!(
                        task.interp.has_saved_dispatch_owner(),
                        "pending external autoload retains a restricted caller dispatch owner"
                    );
                    task.interp.pending_apply_fun.push(PendingApplyFun {
                        continuation: *cont,
                        execution,
                        resume_ip,
                        omit_raise_site_frame,
                    });
                    assert!(
                        task.interp.higher_order_continuations_are_balanced(),
                        "pending external autoload retains one exact caller owner"
                    );
                    active_kernel.with_rescheduled_process_mut(&erl_pid, |proc| {
                        proc.status = ProcessStatus::Waiting;
                    });
                    post_effect = PostBeamSlotEffect::Autoload {
                        pid: erl_pid.clone(),
                        module: target_module,
                    };
                    RunResult::Waiting(erl_pid)
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                Err(InterpError::ApplyFunRequested {
                    execution,
                    resume_ip,
                    omit_raise_site_frame,
                    cont,
                }) => {
                    // #54 chunks 4-5, #135: a higher-order BIF returned
                    // `NativeOutcome::ApplyFunCall { cont, execution }`.
                    //
                    // Default bytecode and static-native entries already
                    // installed their callback state. A default non-static
                    // external MFA instead retains an unentered rooted
                    // callback; the next interpreter slot installs its one
                    // sentinel before shared MFA dispatch. Selected bytecode
                    // callbacks have installed only their argument roots and
                    // exact callee owner; their rootless trace-pending
                    // coordinate delays the sentinel and IP until call-event
                    // publication. Push every continuation onto the
                    // interpreter's LIFO stack so the next slot runs the
                    // callback through normal dispatch. Nested HO BIF calls
                    // push additional entries; each sentinel pop removes the
                    // innermost one.
                    //
                    // `resume_ip` is the instruction following the HO BIF call site (outer);
                    // A bytecode execution carries where the closure runs; a
                    // native execution is consumed by the interpreter's
                    // slot-entry MFA dispatch. `resume_ip` stays on
                    // `PendingApplyFun` for the eventual outer return.
                    //
                    // When a callback traps, `pending_trap` represents the
                    // inner (closer-to-running) operation and the interpreter's
                    // stack retains the outer higher-order BIF iteration.
                    assert!(
                        active_kernel.with_process(&erl_pid, |p| p.pending_trap.is_none())
                            .unwrap_or(true),
                        "ApplyFunRequested with pending_trap already set -- Q5 invariant violated"
                    );
                    // The continuation's held terms were already detached
                    // off-heap at the top of `run_one` (the
                    // `ApplyFunRequested` arm of the pre-GC escape detach), so
                    // no collection can relocate or reclaim them out from
                    // under the parked HO BIF.
                    active_kernel.with_rescheduled_process_mut(&erl_pid, |proc| {
                        // The closure hasn't run yet -- it will run on the next slot.
                        proc.status = ProcessStatus::Runnable;
                    });
                    // Point the interpreter at the closure entry and install the
                    // sole continuation owner in `pending_apply_fun` so that
                    // handle_sentinel_with_pending_apply_fun can find it during the
                    // next slot.
                    match &execution {
                        dreamvm_error::ApplyFunExecution::Bytecode { entry_ip } => {
                            task.interp.ip = *entry_ip;
                        }
                        #[cfg(feature = "term-heap-kernel-migration")]
                        dreamvm_error::ApplyFunExecution::BytecodeTracePending { .. } => {
                            // The exact callee owner is already installed, but
                            // selected call publication must settle before the
                            // callback sentinel or instruction pointer moves.
                        }
                        _ => {}
                    }
                    let admission_pending = matches!(
                        &execution,
                        dreamvm_error::ApplyFunExecution::AdmissionPending { .. }
                    );
                    task.interp.pending_apply_fun.push(PendingApplyFun {
                        continuation: *cont,
                        execution,
                        resume_ip,
                        omit_raise_site_frame,
                    });
                    if admission_pending {
                        let future = task
                            .interp
                            .take_callable_admission_future()
                            .expect("pending higher-order callback retains a retry receiver");
                        slot.finish_pending_fiber_bootstrap(&active_kernel, &erl_pid);
                        active_kernel.install_pending_trap(&erl_pid, future);
                        RunResult::Waiting(erl_pid)
                    } else {
                        RunResult::Yielded(erl_pid)
                    }
                }
                Err(InterpError::HaltCalled) => {
                    // The halt-caller process
                    // terminates WITHOUT signal propagation.
                    //
                    // OTP semantics: `erts_halt` / `erts_exit` bypass
                    // `erts_do_exit_process` entirely -- the VM is exiting, so no
                    // per-process signal teardown runs for the halting process. No DOWN
                    // message is delivered to monitors; no EXIT signal is delivered to
                    // linked processes. We still clean up owned OS resources (ports,
                    // sockets, ETS tables) because those are external and must be
                    // released, but resident removal is done via
                    // `remove_process_halted` which skips signal propagation.
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        slot.close_owned_ports(&mut active_kernel, &erl_pid);
                        slot.cleanup_owned_ets_tables(&mut active_kernel, &erl_pid);
                        slot.cleanup_owned_resources(&erl_pid);
                        active_kernel.remove_halted().expect(
                            "active BEAM halt prevalidation must match its exact lease",
                        );
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        let port_close = std::panic::catch_unwind(
                            std::panic::AssertUnwindSafe(|| {
                                slot.close_owned_ports(&mut active_kernel, &erl_pid)
                            }),
                        );
                        match port_close {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => {
                                slot.shutdown_close_owned_ports(&mut active_kernel, &erl_pid);
                            }
                            Err(incident) => {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                        }
                        if let Some(incident) =
                            slot.io.port_table.shutdown_retire_monitor_downs()
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        slot.shutdown_retire_owned_ets_tables(&erl_pid);
                        slot.cleanup_owned_resources(&erl_pid);
                        active_kernel.remove_halted().expect(
                            "active BEAM halt prevalidation must match its exact lease",
                        );
                    }
                    // The VM stops here rather than draining. OTP's `erts_halt`
                    // flags the run queues ERTS_RUNQ_FLG_HALTING and schedules
                    // only ports from this point, so no other process gets
                    // another slot -- a busy loop cannot outlive the halt that
                    // was called on it. The epilogue armed the drain earlier
                    // this slot; taking it now, after the owned-resource
                    // cleanup just above, is what converts it to an exit.
                    //
                    // Returning here skips the post-match autoload / code-
                    // operation hooks, which is what the run-queue-empty and
                    // slot-budget halt gates upstream already do -- halting is
                    // not a slot outcome those hooks have ever observed.
                    if let Some(drain) = slot.io.halt_drain.take() {
                        finish_slot!(RunResult::HaltRequested(drain.code));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let result = Term::nil();
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let result = OwnedTerm::portable_nil();
                    RunResult::Exited(
                        erl_pid,
                        crate::SchedulerExitReason::Normal,
                        result,
                    )
                }
                Err(other_err) => {
                    // Interpreter fault (framework invariant violation).
                    // Fail fast per docs/stewardship/resilience.md.
                    let dispatch_module = task
                        .interp
                        .current_dispatch_activated_module()
                        .map(|module| module.module().module_name().as_str().to_string());
                    let entry_module = task
                        .interp
                        .module
                        .as_ref()
                        .map(|module| module.module().module_name().as_str().to_string());
                    let active_module = task.interp.current_dispatch_activated_module();
                    let instr_desc = active_module
                        .and_then(|module| module.module().instructions.get(task.interp.ip))
                        .map(|instruction| format!("{instruction:?}"))
                        .unwrap_or_else(|| "<no-instr>".into());
                    let ip = task.interp.ip;
                    let y_stack_len = task.interp.y_top;
                    let call_depth = task.interp.call_stack.len();
                    panic!(
                        "interpreter fault in process {:?} at ip={ip} dispatch_module={:?} entry_module={:?} y_stack_len={y_stack_len} call_depth={call_depth} instr={instr_desc}: {:?}",
                        erl_pid, dispatch_module, entry_module, other_err
                    );
                }
            };
                #[cfg(feature = "term-heap-kernel-migration")]
                if active_kernel.has_selected_terminal() {
                    // Some selected terminal paths finish through the common
                    // slot tail instead of `finish_slot!`. A receive candidate
                    // sampled earlier in this same slot cannot outlive that
                    // terminal selection: post-slot Service nomination would
                    // otherwise try to re-lease the resident after its directory
                    // generation has entered Closing.
                    selected_receive_removal_retry.replace(None);
                }
                if active_kernel.has_selected_terminal()
                    && let Some(effect) = task.take_on_load_terminal_effect(
                        if on_load_returned {
                            crate::task::OnLoadCoordinatorTerminalOutcome::Returned
                        } else {
                            crate::task::OnLoadCoordinatorTerminalOutcome::Terminated
                        },
                    )
                {
                    on_load_terminal_effect.replace(Some(effect));
                }
                (slot_result, post_effect)
            });
            let driven = match driven {
                Ok(Some(result)) => result,
                Ok(None) => {
                    if let Some(result) = self.finish_empty_run_queue(true) {
                        return result;
                    }
                    continue;
                }
                Err(error) => panic!("resident Store dequeue failed: {error:?}"),
            };
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Some(delay) = driven.owner_exit_retry_delay_ms {
                self.schedule_timer_wake(delay);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Some((pid, incident)) = selected_system_task_containment.borrow_mut().take() {
                self.terminate_process_immediately_with_incident(
                    &pid,
                    ExitReason::SystemLimit,
                    incident,
                );
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Some(pid) = selected_system_task_retry.borrow_mut().take() {
                self.nominate_selected_resident_service(&pid, 0);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Some((pid, attempt)) = selected_lexical_semantic_retry.borrow_mut().take() {
                self.nominate_selected_lexical_semantic_service(&pid, attempt);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Some((pid, attempt)) = selected_receive_removal_retry.borrow_mut().take() {
                self.nominate_selected_receive_removal_service(&pid, attempt);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Some(pid) = selected_signal_service.borrow_mut().take() {
                self.nominate_selected_resident_service(&pid, 0);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Some((pid, completion)) = selected_introspect_retirement.borrow_mut().take() {
                let settled = self.kernel.with_resident_owner(|owner| {
                    crate::process_kernel::commit_selected_introspect_completion(owner, completion)
                });
                if let Err(incident) = settled {
                    self.terminate_process_immediately_with_incident(
                        &pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            let active_completion = driven
                .prepared_terminal
                .and_then(|prepared| self.finish_prepared_selected_process_immediately(prepared));
            let (mut slot_result, post_effect) = driven.value;
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Some(completion) = active_completion {
                debug_assert!(matches!(&post_effect, PostBeamSlotEffect::None));
                slot_result = self.settle_active_beam_completion(completion);
            }
            if let Some(effect) = on_load_terminal_effect.borrow_mut().take() {
                self.on_load_terminal_effects.push_back(effect);
                self.drive_runnable_on_load_terminal_effect();
            }
            match post_effect {
                PostBeamSlotEffect::None => {}
                PostBeamSlotEffect::ApplyResult { pid, result } => {
                    self.route_transient_apply_result(&pid, result);
                }
                PostBeamSlotEffect::ApplyException {
                    pid,
                    class,
                    reason,
                    stacktrace,
                    caught_reason,
                    log_if_undelivered,
                    emulator_report,
                } => {
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let delivered = self.route_transient_apply_exception(
                        &pid,
                        class,
                        reason,
                        stacktrace,
                        caught_reason.clone(),
                    );
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let delivered = self.route_transient_apply_exception(
                        &pid,
                        class,
                        reason,
                        stacktrace,
                        caught_reason.clone(),
                    );
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    if !delivered && log_if_undelivered {
                        self.emit_uncaught_error_report(emulator_report, &caught_reason);
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    if !delivered && log_if_undelivered {
                        if let Some(report) = emulator_report {
                            self.emit_selected_uncaught_error_report(report);
                        }
                    }
                }
                PostBeamSlotEffect::Autoload { pid, module } => {
                    let request = if self.env.boot_mode.get() == BootMode::Embedded {
                        AutoloadRequest::Failed(AutoloadFailure::Failed("embedded".to_string()))
                    } else {
                        self.request_module_autoload(&module, &pid)
                    };
                    match request {
                        AutoloadRequest::Parked => {}
                        AutoloadRequest::Ready => {
                            dreamvm_interp::trace_autoload_exit(module.atom().as_str(), "ok");
                            self.kernel
                                .resume_beam_after_autoload(&pid, None)
                                .expect("autoload completion retains Store identity");
                            slot_result = RunResult::Yielded(pid);
                        }
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        AutoloadRequest::CompletionPending => {
                            // The exact terminal stays in the coordinator for
                            // slot-entry consumption. Only ensure this caller
                            // is runnable: an already-queued completion wake
                            // may race this idempotent publication, but neither
                            // path can consume or restamp the terminal here.
                            self.kernel
                                .resume_beam_after_autoload(&pid, None)
                                .expect("autoload completion retains Store identity");
                            slot_result = RunResult::Yielded(pid);
                        }
                        AutoloadRequest::Failed(AutoloadFailure::Failed(detail)) => {
                            if detail == "embedded" {
                                dreamvm_interp::trace_autoload_exit(
                                    module.atom().as_str(),
                                    "embedded",
                                );
                            } else {
                                dreamvm_interp::trace_autoload_exit(
                                    module.atom().as_str(),
                                    "error",
                                );
                                dreamvm_interp::trace_autoload_error(
                                    module.atom().as_str(),
                                    &detail,
                                );
                            }
                            self.kernel
                                .resume_beam_after_autoload(&pid, Some(module))
                                .expect("autoload failure retains Store identity");
                            slot_result = RunResult::Yielded(pid);
                        }
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                PostBeamSlotEffect::FiberEvalStart { fiber, request } => {
                    self.start_selected_fiber_eval(fiber, request);
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                PostBeamSlotEffect::FiberResolverStart { fiber, request } => {
                    self.start_selected_fiber_resolver(fiber, request);
                }
            }
            self.drain_spawn_intents();
            // Slot-local signal producers can nominate a lifecycle-only peer
            // while the running BEAM resident is withdrawn. Service those
            // nominations only after `drive_next_beam` has consumed that lease,
            // so taskless and Rust-host work remains off every BEAM run lane.
            self.drain_resident_signal_wakeups();
            return slot_result;
        }
    }

    /// Whether selected native callback continuation work still owns the host
    /// FIFO cutoff.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_native_continuation_pending(&self) -> bool {
        self.io.pending_selected_native_apply_result_head.is_some()
            || self.io.pending_selected_apply_mfa.is_some()
            || self.io.pending_selected_native_apply_fun.is_some()
            || self.kernel.selected_host_op_cutoff_active()
    }

    /// Arm the bounded retry wake for selected native callback work.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn arm_selected_native_continuation_retry(&self) {
        self.schedule_timer_wake(SELECTED_NATIVE_APPLY_RETRY_DELAY_MS);
    }

    /// Yield an empty process queue to the selected native retry deadline.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn park_for_selected_native_continuation(&mut self) {
        self.park_for_io(SELECTED_NATIVE_APPLY_RETRY_DELAY_MS);
    }

    /// Park this scheduler until its next timer is due.
    ///
    /// Returns `true` if it parked (a timer is pending and the caller should
    /// loop back into `run_one`, which will `expire_timers` and wake whatever
    /// the timer fired); `false` if the system is genuinely idle (no pending
    /// timers) and the caller should return `Drained`.
    ///
    /// When the nearest deadline is in the future, this sleeps the OS thread
    /// for `deadline - now` ms or wakes early for scheduler-owned I/O and
    /// cross-scheduler control work.
    ///
    /// The port-data wakeup is implemented with `tokio::sync::Notify`: each
    /// port reader task fires `notify_one()` after every successful channel
    /// send. When a tokio runtime is active and open ports exist, the park
    /// awaits `select!(notify.notified() | sleep(wait_ms))` so the thread
    /// wakes within one scheduler loop trip of the first byte arriving, rather
    /// than sleeping for the full timer deadline.
    ///
    /// Falls back to `thread::sleep` when no tokio runtime is active (e.g.
    /// synchronous test harnesses without a tokio context).
    ///
    /// OTP: a scheduler with an empty run queue blocks in `erts_sys_schedule`
    /// (`scheduler_wait`, `erl_process.c`) on a timeout bounded by the next
    /// timer-wheel deadline; the timer service wakes it via `erts_bump_timers`
    /// (`time.c` / `erl_time_sup.c`). DREAM uses a bounded sleep or notify-select
    /// on `next_timer_deadline` for each worker.
    pub(crate) fn park_until_next_timer(&mut self) -> bool {
        let Some(deadline) = self.kernel.next_scheduler_deadline() else {
            return false;
        };
        #[cfg(feature = "test-observability")]
        self.work_observation.record_park_attempt();
        // msacc: time the park as `sleep` (the scheduler idle, waiting for the
        // next timer). The actual sleep happens in `do_park_until_next_timer`;
        // its elapsed span is recorded into the open cycle's accumulator, which
        // the next run_one flush attributes. Off when msacc is disabled.
        let msacc_sleep_start = dreamvm_bif_erlang::msacc::is_enabled_on(&self.env.vm_registries)
            .then(std::time::Instant::now);
        let parked = self.do_park_until_next_timer(deadline);
        if let Some(start) = msacc_sleep_start {
            self.msacc_acc.record(
                dreamvm_bif_erlang::msacc::MsaccState::Sleep,
                start.elapsed().as_nanos() as u64,
            );
        }
        parked
    }

    /// Arm a Tokio task that fires the scheduler's idle-wake `Notify` after
    /// `timeout_ms`, so scheduler-owned timer work is re-driven on time.
    ///
    /// Some runtime owners park an idle scheduler on a flat backstop timeout
    /// instead of consulting `next_timer_deadline`. Their idle select also wakes
    /// on `dist_inbox_notify`; firing that at the receive-timer deadline makes
    /// the loop re-enter `run_one` (and `expire_timers`) promptly instead of
    /// waiting the multi-second backstop. This is the OTP `global` locker fix:
    /// its `select_node` runs off a ~200ms `after` timeout, and at the backstop
    /// cadence the whole nodeup resolver exchange crawled.
    ///
    /// No-op without an active Tokio runtime (bare-unit schedulers have no idle
    /// select). Spawning a short sleeper per arm is cheap relative to a parked
    /// process; `Notify` coalesces (a stored permit), so overlapping wakes are
    /// harmless. Cancellation is unnecessary -- a spurious wake just costs one
    /// idle `run_one` trip that finds nothing due and re-parks.
    pub(crate) fn schedule_timer_wake(&self, timeout_ms: u64) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let notify = Arc::clone(&self.io.sched_inbox_notify);
        handle.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(timeout_ms)).await;
            notify.notify_one();
        });
    }

    /// The actual park body for [`park_until_next_timer`]: sleep until
    /// `deadline` (bounded), waking early on port data. Split out so the msacc
    /// `sleep` span can be timed around it without threading a guard through
    /// the early returns.
    fn do_park_until_next_timer(&mut self, deadline: u64) -> bool {
        // Pillar-3 timeout compression: if compression mode is engaged and no
        // real async I/O is pending, jump virtual now straight to this deadline
        // instead of sleeping toward it, so the timer fires on the next loop
        // trip. Inert on a production VM.
        if self.compress_idle_virtual_clock() {
            return true;
        }
        let now = dreamvm_timer::now_ms();
        if deadline > now {
            // Bounded sleep until the nearest deadline. Cap the per-iteration
            // sleep so a pathologically large deadline cannot wedge the thread
            // for an unbounded span; the loop re-checks after each nap.
            let mut wait_ms = (deadline - now).min(60_000);

            // Pillar-3 virtual clock: under a frozen/advanced virtual clock the
            // deadline is virtual time, so never real-sleep toward it. Cap the
            // nap so this scheduler re-checks virtual now within a couple ms of
            // an `advance` and expires the now-due timer promptly instead of
            // waiting out wall-clock seconds for time that is frozen. Inert on a
            // production VM (`virtual_clock_enabled()` is false there).
            if dreamvm_timer::virtual_clock_enabled() {
                wait_ms = wait_ms.min(VIRTUAL_CLOCK_PARK_CAP_MS);
            }

            // Port idle-poll gap fix (#73): if there are open ports and a
            // tokio runtime is active, sleep in an async select so port-data
            // notifications wake us early instead of waiting the full timer
            // interval. This is the core fix: a parked scheduler with a
            // 30-second `receive...after` timer would previously not drain
            // port data until the timer fired.
            //
            // Socket-delivery extension: gen_tcp/ssl sockets are
            // resource-based (`socket_delivery`), not ports, so a pure-socket
            // client leaves `port_table` empty. A process parked WITH a pending
            // receive-timer (e.g. OTP's `ssh_connection_handler` gen_statem in
            // `receive ... after StateTimeout`) must still wake promptly when a
            // socket message lands -- otherwise the kex packet waits out the
            // full timer deadline and the ssh handshake stalls. Mirror the
            // `do_park_for_io` socket-notify arm here so a socket delivery wakes
            // the timer-parked scheduler within one loop trip. The timer
            // deadline stays in the select: whichever fires first wins, so the
            // timer is never delayed past its deadline.
            //
            // Only a multithreaded runtime can advance the Tokio timer while
            // this scheduler thread blocks on the select. `Vm::run_scheduled`
            // enters a current-thread handle without driving that runtime; a
            // `Handle::block_on` timer there never wakes. In that shape we use
            // a short polling sleep below.
            //
            // Trap-completion extension: a process parked `TrapWaiting` on an
            // async-I/O BIF (`ssl:transport_accept`/`recv`, `gen_tcp:connect`)
            // owns no port and may own no active-mode socket registration (a
            // passive acceptor never arms `{active, _}`). `trap_io` pokes
            // `socket_delivery_notify` the instant its future resolves, so the
            // unconditional async select notices the completion -- this is the
            // persistent-TLS-acceptor liveness fix.
            //
            // A sibling that routes a `CrossSchedSignal` to this scheduler
            // (a `Send` to a locally-resident pid or a link/monitor/exit
            // signal) pokes our
            // `sched_inbox_notify` to wake us "within one loop trip" (the design's
            // contract, `multi-scheduler-runtime.md`). `do_park_for_io` already
            // selects on that notify; the timer-park path did NOT, so a scheduler
            // parked here with ANY pending timer ignored cross-scheduler pokes and
            // slept toward the timer deadline -- the run() / run_entry() Drained arm
            // prefers `park_until_next_timer` whenever a timer is pending, so a
            // cross-scheduler send/handoff aimed at a timer-parked scheduler was
            // stranded until the (up to 60 s) deadline fired. Take the
            // async-select path and always listen on the scheduler inbox
            // notify. Keeping that notify armed unconditionally closes the
            // check-then-sleep race for a resource finalizer (or another wake
            // source) published immediately after a momentary "no pending
            // work" observation. The timer deadline stays in the select, so a
            // timer is never delayed past its own deadline.
            if let Ok(handle) = tokio::runtime::Handle::try_current()
                && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
            {
                let port_notify = Arc::clone(self.io.port_table.data_notify());
                let inbox_notify = Arc::clone(&self.io.sched_inbox_notify);
                let socket_notify = Arc::clone(&self.io.socket_delivery_notify);
                tokio::task::block_in_place(|| {
                    handle.block_on(async move {
                        let sleep = tokio::time::sleep(std::time::Duration::from_millis(wait_ms));
                        tokio::pin!(sleep);
                        tokio::select! {
                            _ = port_notify.notified() => {}
                            _ = inbox_notify.notified() => {}
                            _ = socket_notify.notified() => {}
                            _ = &mut sleep => {}
                        }
                    });
                });
                return true;
            }

            // Without a concurrently driven Tokio runtime there is no notify
            // primitive that can interrupt `thread::sleep`. Poll at the same
            // bounded cadence as the no-timer idle path so an arbitrary-thread
            // final owner cannot strand work until a long receive deadline.
            let sleep_ms = wait_ms.min(10);
            std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
        }
        // Whether the deadline was already past or we just slept up to it, there
        // is a due (or soon-due) timer: loop back so `run_one` expires it.
        true
    }

    /// Park for one exact process-capacity transition.
    ///
    /// The notifier is armed before the scalar epoch is rechecked. A release
    /// or limit increase in that window therefore either changes the epoch and
    /// returns immediately or leaves a retained notify permit for the wait.
    ///
    /// # Panics
    ///
    /// Panics if no Tokio runtime is active and the fallback current-thread
    /// runtime cannot be constructed, or if an active runtime rejects blocking
    /// on its current thread.
    pub fn park_for_process_capacity(&mut self, wait: crate::ProcessCapacityWait) {
        let notified = Arc::clone(&self.io.sched_inbox_notify).notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.kernel.state().process_capacity_epoch() != wait.epoch() {
            return;
        }

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                tokio::task::block_in_place(|| handle.block_on(notified));
            } else {
                handle.block_on(notified);
            }
            return;
        }

        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("process-capacity wait runtime")
            .block_on(notified);
    }

    /// Park the scheduler for up to `max_wait_ms` milliseconds, waking early if
    /// a port reader delivers data via `data_notify`.
    ///
    /// Used by `run()` and `run_entry()` when the run queue is empty, alive tasks
    /// remain, and no timer is pending (the no-timer idle
    /// wakeup). Without this, the scheduler would busy-poll every 1 ms even when
    /// all processes are blocked on port I/O and no data has arrived yet.
    ///
    /// On a multithreaded Tokio runtime this awaits notifications or the
    /// bounded sleep. A current-thread runtime entered by a synchronous VM
    /// drive cannot advance that Tokio timer, so it uses
    /// `thread::sleep(max_wait_ms)`, as do bare unit tests with no runtime.
    ///
    /// OTP: a scheduler with an empty run queue and no pending timers blocks in
    /// `scheduler_wait` (`erl_process.c`) until a pollset event wakes it --
    /// equivalent to an unbounded notify-wait in DREAM's single-thread model.
    /// `max_wait_ms` bounds the sleep so a scheduler that has no ports (and thus
    /// no notify) still exits the park and re-checks resident liveness.
    pub(crate) fn park_for_io(&mut self, max_wait_ms: u64) {
        #[cfg(feature = "test-observability")]
        self.work_observation.record_park_attempt();
        // msacc: time this park as `sleep` (the scheduler idle, blocked on port
        // data / a cross-scheduler poke). The span is recorded into the open
        // cycle's accumulator; the next run_one flush attributes it. Off when
        // msacc is disabled.
        let msacc_sleep_start = dreamvm_bif_erlang::msacc::is_enabled_on(&self.env.vm_registries)
            .then(std::time::Instant::now);
        self.do_park_for_io(max_wait_ms);
        if let Some(start) = msacc_sleep_start {
            self.msacc_acc.record(
                dreamvm_bif_erlang::msacc::MsaccState::Sleep,
                start.elapsed().as_nanos() as u64,
            );
        }
    }

    /// The actual park body for [`park_for_io`]: block up to `max_wait_ms`,
    /// waking early on port data or a cross-scheduler poke. Split out so the
    /// msacc `sleep` span can be timed around it without threading a guard
    /// through the early return.
    fn do_park_for_io(&mut self, max_wait_ms: u64) {
        // Pillar-3 timeout compression: if this VM's virtual clock is in
        // compression mode and a future timer is the only thing keeping the
        // scheduler idle, jump virtual now to that deadline and return at once
        // so the caller re-drives and fires it, instead of parking. Inert on a
        // production VM (one relaxed atomic load).
        if self.compress_idle_virtual_clock() {
            return;
        }

        // An idle worker can park here while waiting for a cross-scheduler
        // signal (a send/link/monitor/exit from a process on
        // another scheduler routed onto this scheduler's inbox). Wake on the
        // cross-scheduler inbox notify as well as the port-data notify, so a
        // sibling that routes a signal and pokes this notify wakes us within one
        // loop trip instead of waiting the full `max_wait_ms`. The bounded
        // `max_wait_ms` cap remains the correctness backstop: even with no poke,
        // an idle sibling re-checks its inbox every park interval, so a missed
        // poke costs at most one interval of latency rather than hanging.
        // Active-mode socket delivery wakeup seam: when this scheduler owns any
        // armed socket registration, a reader task may push a `SocketMessage`
        // while we are parked. Wake on `socket_delivery_notify` so the delivery
        // drains within one loop trip instead of waiting out `max_wait_ms` --
        // the unit-level fix for the idle-scheduler `{active, once}` stall that
        // blocks ssh handshakes.
        // Trap-completion wakeup: a process parked `TrapWaiting` on an async-I/O
        // BIF may own neither a port nor an active-mode socket registration (a
        // passive TLS acceptor never arms `{active, _}`). `trap_io` pokes
        // `socket_delivery_notify` when its future resolves, so also take the
        // async-select path -- and listen on that notify -- whenever a trap is
        // in flight, instead of blind-`thread::sleep`ing out `max_wait_ms` (the
        // persistent-TLS-acceptor liveness fix).
        // Host-op ingress wakeup: trusted host callbacks and bounded off-VM
        // callers can both queue work after this scheduler parks. Their senders
        // poke one shared notify so replies and incoming requests drain within
        // one loop trip instead of waiting out `max_wait_ms`.
        if let Ok(handle) = tokio::runtime::Handle::try_current()
            && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        {
            let port_notify = Arc::clone(self.io.port_table.data_notify());
            let inbox_notify = Arc::clone(&self.io.sched_inbox_notify);
            let socket_notify = Arc::clone(&self.io.socket_delivery_notify);
            let ingress_notify = self.kernel.external_ingress_notify();
            tokio::task::block_in_place(|| {
                handle.block_on(async move {
                    let sleep = tokio::time::sleep(std::time::Duration::from_millis(max_wait_ms));
                    tokio::pin!(sleep);
                    tokio::select! {
                        _ = port_notify.notified() => {}
                        _ = inbox_notify.notified() => {}
                        _ = socket_notify.notified() => {}
                        _ = ingress_notify.notified() => {}
                        _ = &mut sleep => {}
                    }
                });
            });
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(max_wait_ms));
    }

    /// Drive all processes until the scheduler is drained.
    ///
    /// Loops over scheduler slots until `Drained` is returned: the run lanes are
    /// empty and no more processes can run. `Exited` and `Exception` results
    /// are consumed internally. A process that exits or raises is removed from
    /// the Store by the slot runner; this method keeps driving the remaining
    /// processes until no resident is runnable.
    ///
    /// When the run queue empties but a `receive ... after` / `start_timer`
    /// timer is still pending, the loop parks on the nearest deadline
    /// (`park_until_next_timer`) instead of returning, so an otherwise-idle
    /// node still fires its timers.
    ///
    /// Use `run_one()` directly when you need to observe individual process
    /// exits or exceptions before the resident lanes drain.
    pub fn run(&mut self) -> RunResult {
        let _vm_global_guard = self.install_vm_globals();
        // Once node-down is determined, keep draining already-runnable work
        // before surfacing the first termination reason.
        let mut node_termination: Option<crate::SchedulerRunValue> = None;
        loop {
            match self.run_one_slot(true) {
                RunResult::Drained => {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    if self.selected_native_continuation_pending() {
                        self.park_for_selected_native_continuation();
                        continue;
                    }
                    // Run queue empty: park on the next timer if one is pending,
                    // otherwise the system is genuinely idle.
                    if node_termination.is_none() && self.park_until_next_timer() {
                        continue;
                    }
                    // Port/socket idle-poll gap fix: even with no pending timer,
                    // alive waiting processes may unblock on async I/O that has
                    // not yet arrived in the channel. If the Store still has BEAM tasks
                    // (processes exist but none are runnable) and no node
                    // termination has been decided, park waiting for either a
                    // port-data notification or the fallback cap, then loop to
                    // drain the channel.
                    //
                    // OTP: the scheduler blocks in `scheduler_wait` (`erl_process.c`)
                    // on a pollset event when no timer is pending. DREAM's
                    // single-thread equivalent is `park_for_io` -- a notify-select
                    // capped at 10 ms -- so port output wakes the scheduler within
                    // one loop trip instead of spinning at 1 ms intervals.
                    if node_termination.is_none() && self.kernel.beam_task_count() != 0 {
                        self.park_for_io(10);
                        continue;
                    }
                    return match node_termination {
                        Some(reason) => RunResult::NodeTerminated(reason),
                        None => RunResult::Drained,
                    };
                }
                // `run_one` has already re-enqueued a yielded process.
                RunResult::Yielded(_) => continue,
                RunResult::ProcessCapacityWait(wait) => {
                    self.park_for_process_capacity(wait);
                    continue;
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                RunResult::ResidentActionWait(_) => {
                    self.park_for_io(10);
                    continue;
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                RunResult::ProfileDeliveryWait => {
                    self.park_for_io(10);
                    continue;
                }
                // Both terminal-for-this-process states: keep driving
                // until the resident run lanes are fully drained.
                RunResult::Exited(_, _, _) | RunResult::Exception(_, _) => continue,
                // Process is parked on receive; keep driving the Store's
                // other runnable processes until they finish too. The
                // parked process is woken when its mailbox receives a
                // matching message and the owner's wake drain queues it.
                RunResult::Waiting(_) => continue,
                // A permanent/transient app's master died and the
                // start-type policy takes the node down. Record the reason and
                // keep draining so the controller teardown sweep runs; surface
                // it once the run lanes empty.
                RunResult::NodeTerminated(reason) => {
                    self.begin_vm_shutdown();
                    if node_termination.is_none() {
                        node_termination = Some(reason);
                    }
                    continue;
                }
                // init:stop/reboot intercept: propagate immediately; the
                // calling code (daemon run loop) handles teardown.
                RunResult::HaltRequested(code) => {
                    self.begin_vm_shutdown();
                    return RunResult::HaltRequested(code);
                }
            }
        }
    }

    /// Drive all processes until the entry process exits, then return its result.
    ///
    /// Drives the scheduler, including spawned workers and wakeups, until
    /// `entry_pid` exits normally, then returns `X[0]` from that process as the
    /// call result. Every other process is driven for as long as the entry
    /// process is still running, and the entry's normal exit ends the call
    /// immediately: processes it spawned do not have to finish, park, or even
    /// stop being runnable first.
    ///
    /// That is where OTP ends an equivalent run. `escript:run/2`
    /// (`lib/stdlib/src/escript.erl`) is `Module:main(Args), my_halt(0)`, so
    /// the entry function returning halts the node and takes every process it
    /// left behind with it.
    ///
    /// Worker processes that exit abnormally do not abort the call; their
    /// exception is silently consumed. This mirrors BEAM's default: a worker
    /// that raises terminates unless its links or monitors make the failure
    /// observable elsewhere.
    ///
    /// # Errors
    ///
    /// Returns the propagated `InterpError` unchanged when `entry_pid` itself
    /// raises an uncaught exception (`RunResult::Exception` for `entry_pid`).
    /// Returns `InterpError::Exception` wrapping an exit-class
    /// `{application_terminated, App, Reason}` term when the node goes down
    /// (a permanent/transient application's master died) while this call is
    /// still driving. Returns `InterpError::Exception` wrapping the halt exit
    /// code when `init:stop`/reboot is requested mid-drive
    /// (`RunResult::HaltRequested`). Returns
    /// `InterpError::UnsupportedInstruction { opcode: 0, name:
    /// "scheduler_drain_without_entry_exit" }` as a fail-fast sentinel if the
    /// run queue and pending timers both drain without `entry_pid` ever
    /// exiting -- not a real unsupported opcode, but a scheduler-invariant
    /// violation reusing that variant's shape to signal "this should be
    /// unreachable."
    pub fn run_entry(
        &mut self,
        entry_pid: &DreamPid,
    ) -> Result<crate::SchedulerRunValue, InterpError> {
        let _vm_global_guard = self.install_vm_globals();
        // A node-down verdict enqueues `exit(Master, shutdown)` to the remaining
        // masters. Keep draining so the teardown trees run, then
        // surface the termination once the run lanes empty. The first reason wins.
        let mut node_termination: Option<crate::SchedulerRunValue> = None;
        loop {
            match self.run_one_slot(true) {
                RunResult::Drained => {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    if self.selected_native_continuation_pending() {
                        self.park_for_selected_native_continuation();
                        continue;
                    }
                    // Run queue empty. If a timer is still pending (e.g. the
                    // entry process is parked in `receive ... after T`), park on
                    // the nearest deadline and loop -- the next `run_one` expires
                    // it and wakes the parked process.
                    if node_termination.is_none() && self.park_until_next_timer() {
                        continue;
                    }
                    // Port/socket idle-poll gap fix: if alive tasks remain but
                    // no timer is pending, park waiting for port-data notification
                    // (matching the same fix in `run()`). The entry has not
                    // exited here -- its exit returns directly -- so this only
                    // waits for the work the entry itself is blocked on.
                    if node_termination.is_none() && self.kernel.beam_task_count() != 0 {
                        self.park_for_io(10);
                        continue;
                    }
                    // Node went down: surface it as an exit-class exception
                    // carrying the `{application_terminated, App, Reason}` term.
                    if let Some(reason) = node_termination {
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        return Err(InterpError::Exception(dreamvm_error::Exception::exit(
                            reason,
                        )));
                        #[cfg(feature = "term-heap-kernel-migration")]
                        return Err(InterpError::OwnedExit { reason });
                    }
                    // The run queue and the timer wheel both drained without the
                    // entry ever exiting: a scheduler invariant violation. Fail
                    // fast.
                    return Err(InterpError::UnsupportedInstruction {
                        opcode: 0,
                        name: "scheduler_drain_without_entry_exit",
                    });
                }
                RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value)
                    if &pid == entry_pid =>
                {
                    // The entry process produced the call's result and nothing
                    // that runs afterwards can change it, so return it here
                    // rather than waiting for the rest of the node to quiesce.
                    //
                    // OTP ends the run at the same instant: `escript:run/2`
                    // (`lib/stdlib/src/escript.erl`) is `Module:main(Args),
                    // my_halt(0)`, so the entry function returning halts the
                    // node and takes every orphan process with it. DREAM's own
                    // production driver already matches that --
                    // `BootExecutor::drive_until_exit` returns
                    // `DriveOutcome::Returned(value)` on the target's normal
                    // exit -- and `run_entry` was the outlier.
                    //
                    // Waiting for quiescence let any surviving process withhold
                    // an answer that was already computed. A worker still in a
                    // loop keeps the run queue non-empty, so `Drained` never
                    // arrives; a worker parked in a long `receive ... after T`
                    // keeps `park_until_next_timer` returning true. Neither is
                    // bounded, and a persistent acceptor looping on `{error,
                    // closed}` after its listen socket is closed -- which is
                    // exactly what `ranch_acceptor:loop/4` guards against with
                    // its own `{error, closed} -> exit(closed)` clause -- pinned
                    // a scheduler thread at 100% CPU for as long as the caller
                    // was willing to wait.
                    return Ok(value);
                }
                // Worker or entry with abnormal exit reason (normal is handled above).
                RunResult::Exited(_pid, _reason, _val) => {
                    if std::env::var_os("DREAMVM_DEBUG_SCHED").is_some() {
                        eprintln!(
                            "DREAMVM_DEBUG_SCHED: exited (pid={:?}, reason={:?}, val={:?})",
                            _pid, _reason, _val
                        );
                    }
                    continue;
                }
                RunResult::Exception(pid, err) if &pid == entry_pid => {
                    return Err(err);
                }
                // Worker exception: silently consume and keep driving.
                //
                // Set the `DREAMVM_DEBUG_SCHED` env var to print the silenced
                // exception (useful when an entry process is unexpectedly
                // parked and the scheduler hits Drained -- a non-entry process
                // exception may carry the root cause).
                RunResult::Exception(_pid, _err) => {
                    if std::env::var_os("DREAMVM_DEBUG_SCHED").is_some() {
                        eprintln!(
                            "DREAMVM_DEBUG_SCHED: worker exception (pid={:?}): {:?}",
                            _pid, _err
                        );
                    }
                    continue;
                }
                RunResult::Yielded(_) => continue,
                RunResult::Waiting(_) => continue,
                #[cfg(feature = "term-heap-kernel-migration")]
                RunResult::ResidentActionWait(_) => {
                    self.park_for_io(10);
                    continue;
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                RunResult::ProfileDeliveryWait => {
                    self.park_for_io(10);
                    continue;
                }
                RunResult::ProcessCapacityWait(wait) => {
                    self.park_for_process_capacity(wait);
                    continue;
                }
                // The node went down (a permanent/transient
                // app's master died). Record the reason and keep draining so the
                // controller teardown sweep runs (every remaining app gets its
                // orderly `terminate/1`); surface it as an exit-class exception
                // once the run lanes empty.
                RunResult::NodeTerminated(reason) => {
                    self.begin_vm_shutdown();
                    if node_termination.is_none() {
                        node_termination = Some(reason);
                    }
                    continue;
                }
                // init:stop/reboot intercept: propagate immediately.
                RunResult::HaltRequested(code) => {
                    self.begin_vm_shutdown();
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    return Err(InterpError::Exception(dreamvm_error::Exception::exit(
                        dreamvm_term::Term::int(code as i64),
                    )));
                    #[cfg(feature = "term-heap-kernel-migration")]
                    return Err(InterpError::OwnedExit {
                        reason: OwnedTerm::portable_small(i64::from(code))
                            .expect("an i32 halt code belongs to the portable small domain"),
                    });
                }
            }
        }
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod emulator_logger_tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;

    fn list_elements(term: &Term) -> Vec<Term> {
        let mut elements = Vec::new();
        let mut cursor = term;
        loop {
            match cursor.view() {
                ReprView::Cons(head, tail) => {
                    elements.push(head.clone());
                    cursor = tail;
                }
                ReprView::Nil => return elements,
                other => panic!("expected a proper list, got {other:?}"),
            }
        }
    }

    fn map_value<'a>(map: &'a Term, key: &str) -> &'a Term {
        let entries: Vec<(&Term, &Term)> = match map.view() {
            ReprView::Map(map) => map.iter().map(|(key, value)| (key, value)).collect(),
            ReprView::HamtMap(map) => map.iter().collect(),
            other => panic!("expected a map, got {other:?}"),
        };
        entries
            .into_iter()
            .find_map(|(candidate, value)| {
                matches!(candidate.view(), ReprView::Atom(atom) if atom.atom().as_str() == key)
                    .then_some(value)
            })
            .unwrap_or_else(|| panic!("map is missing {key}"))
    }

    fn atom_name(term: &Term) -> &str {
        match term.view() {
            ReprView::Atom(atom) => atom.atom().as_str(),
            other => panic!("expected an atom, got {other:?}"),
        }
    }

    #[test]
    fn detached_report_preserves_source_group_leader_and_logger_after_retirement() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the logger fixture stays on its Store home");
        let logger = scheduler.test_admit_resident(SpawnOpts::default());
        let group_leader = scheduler.test_admit_resident(SpawnOpts::default());
        let dying = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler
            .test_with_resident_mut_preserving_membership(&dying, |process| {
                process.group_leader = Some(group_leader.clone());
            })
            .expect("the report source remains resident during setup");
        scheduler
            .env
            .vm_registries
            .system_flags
            .swap_system_logger(&Term::from(logger.clone()));
        let system_logger = scheduler.env.vm_registries.system_flags.system_logger();
        let report = scheduler
            .test_with_resident(&dying, |process| {
                PendingEmulatorErrorReport::capture(process, system_logger)
            })
            .expect("the report source remains resident during capture");

        scheduler.terminate_process(&dying, ExitReason::Kill);
        assert!(
            scheduler.test_with_resident(&dying, |_| ()).is_none(),
            "the source is retired before report delivery"
        );
        let reason = Term::atom(erly_symbols::Atom::from_utf8(b"boom").expect("static atom"));
        scheduler.emit_uncaught_error_report(report, &reason);

        let message = scheduler
            .test_with_resident(&logger, |process| process.inbox.peek_all())
            .expect("the exact logger remains resident")
            .into_iter()
            .next()
            .expect("the detached report reaches the exact logger");
        let ReprView::Tuple(fields) = message.view() else {
            panic!("the emulator report must be a tuple: {message:?}");
        };
        assert_eq!(fields.len(), 5);
        assert_eq!(atom_name(&fields[0]), "log");
        assert_eq!(atom_name(&fields[1]), "error");
        let args = list_elements(&fields[3]);
        assert_eq!(args, vec![Term::from(dying.clone()), reason]);
        assert_eq!(map_value(&fields[4], "pid"), &Term::from(dying));
        assert_eq!(map_value(&fields[4], "gl"), &Term::from(group_leader));
        let error_logger = map_value(&fields[4], "error_logger");
        assert_eq!(atom_name(map_value(error_logger, "emulator")), "true");
        assert_eq!(atom_name(map_value(error_logger, "tag")), "error");
        assert!(matches!(
            map_value(&fields[4], "time").view(),
            ReprView::Int(_)
        ));
    }

    #[test]
    fn consumed_transient_exception_suppresses_the_detached_report() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the transient fixture stays on its Store home");
        let logger = scheduler.test_admit_resident(SpawnOpts::default());
        let transient = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler
            .env
            .vm_registries
            .system_flags
            .swap_system_logger(&Term::from(logger.clone()));
        let system_logger = scheduler.env.vm_registries.system_flags.system_logger();
        let report = scheduler
            .test_with_resident(&transient, |process| {
                PendingEmulatorErrorReport::capture(process, system_logger)
            })
            .expect("the transient remains resident during capture");
        let route_key = scheduler
            .apply_result_route_key(&transient)
            .expect("the transient belongs to this scheduler");
        scheduler
            .io
            .apply_result_routes
            .insert(route_key, crate::io::ApplyResultRoute::Discard);

        let reason = Term::atom(erly_symbols::Atom::from_utf8(b"boom").expect("static atom"));
        let delivered = scheduler.route_transient_apply_exception(
            &transient,
            ExceptionClass::Error,
            reason.clone(),
            Term::nil(),
            reason.clone(),
        );
        assert!(
            delivered,
            "the exact transient route consumes the exception"
        );
        if !delivered {
            scheduler.emit_uncaught_error_report(report, &reason);
        }

        assert_eq!(
            scheduler
                .test_with_resident(&logger, |process| process.inbox.message_len())
                .expect("the logger remains resident"),
            0,
            "a consumed transient exception must not emit an emulator report"
        );
    }

    #[test]
    fn stale_captured_logger_pid_falls_back_to_current_registered_logger() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the logger fallback fixture stays on its Store home");
        let fallback_logger = scheduler.test_admit_resident(SpawnOpts::default());
        let stale_logger = scheduler.test_admit_resident(SpawnOpts::default());
        let dying = scheduler.test_admit_resident(SpawnOpts::default());
        let logger_name = scheduler
            .atom_table()
            .intern("logger")
            .expect("the fallback name fits the default atom table");
        scheduler
            .register_name(logger_name, fallback_logger.clone())
            .expect("the fallback logger name is free");
        scheduler
            .env
            .vm_registries
            .system_flags
            .swap_system_logger(&Term::from(stale_logger.clone()));
        let system_logger = scheduler.env.vm_registries.system_flags.system_logger();
        let report = scheduler
            .test_with_resident(&dying, |process| {
                PendingEmulatorErrorReport::capture(process, system_logger)
            })
            .expect("the report source remains resident during capture");

        scheduler.terminate_process(&stale_logger, ExitReason::Kill);
        scheduler.terminate_process(&dying, ExitReason::Kill);
        scheduler.emit_uncaught_error_report(
            report,
            &Term::atom(erly_symbols::Atom::from_utf8(b"boom").expect("static atom")),
        );

        assert_eq!(
            scheduler
                .test_with_resident(&fallback_logger, |process| process.inbox.message_len())
                .expect("the registered fallback logger remains resident"),
            1,
            "the detached stale pid must resolve through the current logger name"
        );
        assert!(matches!(
            scheduler
                .env
                .vm_registries
                .system_flags
                .system_logger()
                .view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "logger"
        ));
    }

    #[test]
    fn live_pid_logger_does_not_intern_fallback_name_at_atom_cap() {
        let mut scheduler = Scheduler::new(AtomTable::new(1_024), BifTable::new());
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the direct logger delivery runs on its Store home");
        assert!(
            scheduler.atom_table().existing("logger").is_none(),
            "the bare scheduler fixture set must not pre-admit the fallback name"
        );
        let logger = scheduler.test_admit_resident(SpawnOpts::default());
        let dying = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler
            .env
            .vm_registries
            .system_flags
            .swap_system_logger(&Term::from(logger.clone()));

        while scheduler.atom_table().len() < scheduler.atom_table().capacity() {
            let suffix = scheduler.atom_table().len();
            scheduler
                .atom_table()
                .intern(&format!("logger_cap_sentinel_{suffix}"))
                .expect("each remaining atom-table slot must be fillable");
        }
        assert_eq!(
            scheduler.atom_table().len(),
            scheduler.atom_table().capacity()
        );
        assert!(scheduler.atom_table().existing("logger").is_none());

        assert_eq!(scheduler.resolve_system_logger(), Some(logger.clone()));
        let report = scheduler
            .test_with_resident(&dying, |process| {
                PendingEmulatorErrorReport::capture(
                    process,
                    scheduler.env.vm_registries.system_flags.system_logger(),
                )
            })
            .expect("the report source remains resident during capture");
        scheduler.emit_uncaught_error_report(
            report,
            &Term::atom(erly_symbols::Atom::from_utf8(b"boom").expect("static atom")),
        );

        assert_eq!(
            scheduler
                .test_with_resident(&logger, |process| process.inbox.message_len())
                .expect("live logger remains resident"),
            1,
            "a full atom table must not drop an event routed to a live logger pid"
        );
        assert!(
            scheduler.atom_table().existing("logger").is_none(),
            "the live-pid branch must never intern the registered-name fallback"
        );
    }
}

#[cfg(test)]
mod gc_boundary_tests {
    use super::should_collect_at_boundary;

    #[test]
    fn ordinary_combined_allocation_pressure_collects_without_a_reservation() {
        assert!(should_collect_at_boundary(false, true, false, false, false));
    }

    #[test]
    fn a_quiet_boundary_does_not_collect() {
        assert!(!should_collect_at_boundary(
            false, false, false, false, false
        ));
    }

    /// OTP's `off_heap.overhead > bin_vheap_sz` term: off-heap binary payload
    /// alone must force a collection, with every heap-word condition quiet.
    #[test]
    fn a_full_binary_virtual_heap_collects_on_its_own() {
        assert!(should_collect_at_boundary(false, false, false, false, true));
    }
}

#[cfg(test)]
mod selected_hibernate_source_tests {
    fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
        source
            .split_once(signature)
            .unwrap_or_else(|| panic!("scheduler source retains {signature}"))
            .1
            .split_once("\n    fn ")
            .map_or_else(
                || panic!("{signature} retains a following method"),
                |(body, _)| body,
            )
    }

    #[test]
    fn hibernate_collection_retires_zero_roots_inside_the_inventory_scope() {
        let source = include_str!("mod.rs");
        let hibernate = function_body(source, "fn hibernate_park(");
        let inventory = hibernate
            .find(".with_hibernate_root_inventory(")
            .expect("hibernate borrows one exact root inventory");
        let selected = &hibernate[inventory..];
        let retain = selected
            .find("let mut retained_zero_roots = None;")
            .expect("the inventory callback owns zero-root retention");
        let collect = selected
            .find("collect_with_region_root_inventory(")
            .expect("the selected hibernate path collects RegionSet roots");
        let release = selected
            .find("drop(retained_zero_roots);")
            .expect("the inventory callback releases zero-root retention");
        assert!(retain < collect && collect < release);
        assert_eq!(selected.matches("drop(retained_zero_roots);").count(), 1);

        let split = function_body(source, "fn split_beam_slot_driver(");
        assert!(
            !split.contains("_term_domain_lease"),
            "the scheduler split cannot name the retired lease field"
        );
        assert!(split.contains("_identity_runtime_owner: _"));
    }
}

#[cfg(all(test, feature = "unsafe-arena"))]
mod apply_fun_slot_escape_tests {
    use super::*;
    use dreamvm_error::{ApplyFunContinuation, ApplyFunExecution};

    fn singleton(value: i64) -> Term {
        Term::cons(Term::int(value), Term::nil())
    }

    fn assert_singleton(term: &Term, expected: i64) {
        let (head, tail) = term.as_cons().expect("term remains a singleton list");
        assert_eq!(head.as_int(), Some(expected));
        assert!(tail.is_nil());
    }

    #[test]
    #[allow(unsafe_code)]
    fn initial_admission_pending_detaches_before_slot_boundary_collection() {
        let mut heap = dreamvm_gc::ProcessHeap::new();
        // SAFETY: the heap outlives the guard, this test performs no collection
        // before the escape value is detached, and the guard drops before heap
        // teardown.
        let arena = unsafe { heap.install_arena() };
        let result = Err(InterpError::ApplyFunRequested {
            execution: ApplyFunExecution::AdmissionPending {
                fun_term: singleton(101),
                args: vec![singleton(102)],
            },
            resume_ip: 7,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            omit_raise_site_frame: false,
            cont: Box::new(ApplyFunContinuation::MapsUpdateWith3 {
                pairs: vec![(singleton(103), singleton(104))],
                key: singleton(105),
                idx: 0,
            }),
        });

        let escaped = detach_slot_escape_from_arena(result);
        let mut no_roots = dreamvm_gc::Rootset::with_capacity(0);
        heap.gc_major_roots(&mut no_roots, None);

        let Err(InterpError::ApplyFunRequested {
            execution: ApplyFunExecution::AdmissionPending { fun_term, args },
            cont,
            resume_ip: 7,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
                omit_raise_site_frame: false,
        }) = escaped
        else {
            panic!("the exact admission wait must survive the boundary");
        };
        assert_singleton(&fun_term, 101);
        assert_singleton(&args[0], 102);
        let ApplyFunContinuation::MapsUpdateWith3 { pairs, key, .. } = *cont else {
            panic!("the higher-order continuation shape is preserved");
        };
        assert_singleton(&pairs[0].0, 103);
        assert_singleton(&pairs[0].1, 104);
        assert_singleton(&key, 105);
        drop(arena);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    #[allow(unsafe_code)]
    fn external_autoload_pending_detaches_fun_then_args_before_slot_collection() {
        let mut heap = dreamvm_gc::ProcessHeap::new();
        // SAFETY: the heap outlives the guard, and the escaping callback roots
        // are detached before this test performs the major collection.
        let arena = unsafe { heap.install_arena() };
        let module = AtomIndex::pack(
            erly_symbols::Atom::from_utf8(b"detached_external").expect("test atom"),
            1,
            0,
        );
        let result = Err(InterpError::ApplyFunRequested {
            execution: ApplyFunExecution::ExternalAutoloadPending {
                target_module: module.clone(),
                fun_term: singleton(201),
                args: vec![singleton(202), singleton(203)],
            },
            resume_ip: 17,
            omit_raise_site_frame: true,
            cont: Box::new(ApplyFunContinuation::MapsUpdateWith3 {
                pairs: vec![(singleton(204), singleton(205))],
                key: singleton(206),
                idx: 0,
            }),
        });

        let escaped = detach_slot_escape_from_arena(result);
        let mut no_roots = dreamvm_gc::Rootset::with_capacity(0);
        heap.gc_major_roots(&mut no_roots, None);

        let Err(InterpError::ApplyFunRequested {
            execution:
                ApplyFunExecution::ExternalAutoloadPending {
                    target_module,
                    fun_term,
                    args,
                },
            resume_ip: 17,
            omit_raise_site_frame: true,
            cont,
        }) = escaped
        else {
            panic!("the exact external callback wait survives the boundary");
        };
        assert_eq!(target_module, module);
        assert_singleton(&fun_term, 201);
        assert_singleton(&args[0], 202);
        assert_singleton(&args[1], 203);
        let ApplyFunContinuation::MapsUpdateWith3 { pairs, key, .. } = *cont else {
            panic!("the higher-order continuation shape is preserved");
        };
        assert_singleton(&pairs[0].0, 204);
        assert_singleton(&pairs[0].1, 205);
        assert_singleton(&key, 206);
        drop(arena);
    }
}

#[cfg(all(test, feature = "unsafe-arena"))]
mod hibernate_lifecycle_tests {
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets};
    use dreamvm_process::SpawnOpts;

    use super::*;

    fn parked_process(scheduler: &mut Scheduler) -> DreamPid {
        let module_atom = "hibernate_root_test"
            .parse::<erly_symbols::Atom>()
            .expect("test module name is a canonical atom");
        let function_atom = erly_symbols::Atom::known("run");
        let atom_image = dreamvm_ir::PortableModuleAtomImage::new(vec![
            module_atom.clone(),
            function_atom.clone(),
        ])
        .expect("hibernate fixture atom image contains unique identities");
        let module_locus = atom_image
            .locus_of(&module_atom)
            .expect("module atom belongs to its image");
        let function_locus = atom_image
            .locus_of(&function_atom)
            .expect("function atom belongs to its image");
        let function = scheduler.atom_table().intern("run").unwrap();
        let mut labels = LabelOffsets::new();
        labels.insert(Label(1), 0);
        let module = DreamModule::with_defaults(
            atom_image,
            module_locus,
            vec![FunctionIr {
                name: function_locus,
                arity: 0,
                entry: Label(1),
            }],
            vec![Instruction::Label { n: 1 }, Instruction::Return],
            labels,
        );
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate the parked hibernate fixture");
        scheduler.spawn_activated_module(
            module,
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        )
    }

    /// A quiet arena slot must decide from physical occupancy before proving
    /// that no opaque native execution owner exists. The proof counter is
    /// test-only and compile-time absent from production.
    #[test]
    fn noncollecting_arena_slot_skips_native_owner_registry_proof() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let _pid = parked_process(&mut scheduler);

        assert_eq!(scheduler.kernel.native_gc_owner_proof_checks(), 0);
        let _ = scheduler.run_one();
        assert_eq!(
            scheduler.kernel.native_gc_owner_proof_checks(),
            0,
            "physical occupancy must reject collection before native-owner proof"
        );
    }
}

#[cfg(test)]
mod absolute_deadline_tests {
    use super::absolute_deadline;

    #[test]
    fn oversized_relative_timeout_stays_at_the_latest_deadline() {
        assert_eq!(absolute_deadline(1, Some(u64::MAX)), Some(u64::MAX));
    }

    #[test]
    fn infinity_has_no_deadline() {
        assert_eq!(absolute_deadline(42, None), None);
    }
}

#[cfg(test)]
mod slot_reduction_accounting_tests {
    use super::{LatencyPolicy, SchedulingPolicy, SlotReductionAccounting};

    #[test]
    fn predispatch_finish_does_not_fold_stale_budget_state() {
        let mut accounting = SlotReductionAccounting::default();

        assert_eq!(accounting.take_spent(17), None);
    }

    #[test]
    fn ordinary_slot_exit_folds_exactly_once() {
        let mut accounting = SlotReductionAccounting::default();
        accounting.open();

        assert_eq!(
            accounting.take_spent(LatencyPolicy::SLOT_BUDGET - 37),
            Some(37)
        );
        assert_eq!(accounting.take_spent(LatencyPolicy::SLOT_BUDGET - 37), None);
    }

    #[test]
    fn boundary_overshoot_is_preserved() {
        let mut accounting = SlotReductionAccounting::default();
        accounting.open();

        assert_eq!(
            accounting.take_spent(-23),
            Some(LatencyPolicy::SLOT_BUDGET as u64 + 23)
        );
    }
}

#[cfg(test)]
mod vm_global_tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;

    #[test]
    fn scheduler_globals_install_this_vms_blocking_pool_accounting() {
        let scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let expected = Arc::clone(&scheduler.env.vm_registries.blocking_pool);

        {
            let _guard = scheduler.install_vm_globals();
            let installed = dreamvm_resources::blocking_pool::current()
                .expect("scheduler must install blocking-pool accounting");
            assert!(
                Arc::ptr_eq(&installed, &expected),
                "native offloads must charge the scheduler's own VM"
            );
        }

        assert!(
            dreamvm_resources::blocking_pool::current().is_none(),
            "dropping the scheduler-global guard must clear the thread-local"
        );
    }
}

#[cfg(test)]
mod suspended_signal_service_tests {
    //! Owner-local signal service for a process held `Suspended` while parked
    //! in receive.
    //!
    //! The BEAM-visible contract is pinned cross-engine by the
    //! `dream_waiting_suspend_diff` differential over the real
    //! `waiting_suspend.beam` fixture. These tests pin the scheduler-internal
    //! invariants that differential cannot see: the system-task one-shot is
    //! consumed by the parked serve (no leak to the next resident, no double
    //! service), typed signals convert at their arrival slots without
    //! publishing the saved task, a fatal exit tears the resident down without
    //! dispatch, service reductions are charged to the parked process, and a
    //! resume with a message already delivered under the hold publishes
    //! exactly one runnable wake.

    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{FunctionIr, Instruction, Label, LabelOffsets, Operand, Register};
    use dreamvm_process::{GcRequest, MonitorObject, Signal, SystemTaskKind};
    use erly_symbols::Atom;

    fn new_scheduler() -> Scheduler {
        Scheduler::new(AtomTable::default(), BifTable::new())
    }

    /// `receive _ -> ok end`: parks on `Wait` while the mailbox is empty,
    /// consumes one message and returns `ok` once woken.
    fn receiver_module(atoms: &AtomTable, name: &str) -> (DreamModule, AtomIndex) {
        let module_atom = name
            .parse::<Atom>()
            .expect("test module name is a canonical atom");
        let function_atom = Atom::known("run");
        let ok_atom = Atom::known("ok");
        let atom_image = dreamvm_ir::PortableModuleAtomImage::new(vec![
            module_atom.clone(),
            function_atom.clone(),
            ok_atom.clone(),
        ])
        .expect("receiver fixture atom image contains unique identities");
        let module_locus = atom_image
            .locus_of(&module_atom)
            .expect("module atom belongs to its image");
        let function_locus = atom_image
            .locus_of(&function_atom)
            .expect("function atom belongs to its image");
        let ok_locus = atom_image
            .locus_of(&ok_atom)
            .expect("result atom belongs to its image");
        let func = atoms.intern("run").expect("intern run");
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::LoopRec {
                fail: Label(2),
                dst: Register::X(0),
            },
            Instruction::RemoveMessage,
            Instruction::Move {
                src: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(ok_locus))),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 2 },
            Instruction::Wait { start: Label(1) },
        ];
        let mut label_offsets = LabelOffsets::new();
        for (i, instr) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instr {
                label_offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            atom_image,
            module_locus,
            vec![FunctionIr {
                name: function_locus,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        );
        (module, func)
    }

    /// Spawn the receiver and drive it into its parked `Waiting` receive so a
    /// real interpreter task is seated for the suspension to hold.
    fn park_receiver(sched: &mut Scheduler, name: &str) -> DreamPid {
        let (module, func) = receiver_module(sched.atom_table(), name);
        let module = sched
            .activate_portable_module(Arc::new(module))
            .expect("activate the parked receive fixture");
        let pid = sched.spawn_activated_module(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let slot = sched.run_one();
        assert!(
            matches!(slot, RunResult::Waiting(ref p) if p == &pid),
            "receiver must park on its empty receive: {slot:?}"
        );
        pid
    }

    fn status_of(sched: &Scheduler, pid: &DreamPid) -> Option<ProcessStatus> {
        sched.test_with_resident(pid, |process| process.status.clone())
    }

    fn reductions_of(sched: &Scheduler, pid: &DreamPid) -> u64 {
        sched
            .test_with_resident(pid, |process| process.reductions)
            .unwrap_or(0)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn poll_liveness(wait: &mut dreamvm_resources::ProcessLivenessWait) -> std::task::Poll<bool> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::future::Future::poll(std::pin::Pin::new(wait), &mut context)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn stage_liveness_request(
        sched: &mut Scheduler,
        requester: &DreamPid,
        target: &DreamPid,
    ) -> dreamvm_resources::ProcessLivenessWait {
        let (ack, wait) = dreamvm_resources::ProcessLivenessAck::channel();
        let reply = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(requester)
            .expect("the requester route prepares")
            .expect("the requester remains live")
            .prepare_process_liveness_reply(ack)
            .expect("the rootless reply prepares");
        let request = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(target)
            .expect("the target route prepares")
            .expect("the target remains live")
            .prepare_process_liveness_request(reply)
            .expect("the rootless request prepares");
        let accepted = sched.kernel.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, request)
        });
        assert!(accepted.expect("request publication does not unwind"));
        wait
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn trap_waiting_liveness_barrier_drains_without_resuming_trap() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "alive_trap_target");
        let requester = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process.status = ProcessStatus::TrapWaiting;
                process.pending_trap = Some(Box::pin(std::future::pending()));
            })
            .expect("target is resident");
        let mut wait = stage_liveness_request(&mut sched, &requester, &target);

        sched.drain_resident_signal_wakeups();

        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
        sched
            .test_with_resident(&target, |process| {
                assert_eq!(process.status, ProcessStatus::TrapWaiting);
                assert!(process.pending_trap.is_some());
            })
            .expect("the barrier does not retire the target");
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn suspended_liveness_barrier_is_owner_served_without_bytecode() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "alive_suspended_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        let requester = sched.test_admit_resident(SpawnOpts::default());
        assert_eq!(
            sched.test_with_resident_mut_rescheduled(&target, |process| {
                let hold = process.prepare_selected_suspend_hold(suspender.clone())
                    .expect("the fixture admits its suspension hold");
                let count = process.commit_selected_suspend_hold(hold);
                process.status = ProcessStatus::Suspended;
                count
            }).expect("the suspension target remains seated"),
            1
        );
        let mut wait = stage_liveness_request(&mut sched, &requester, &target);

        sched.drain_resident_signal_wakeups();

        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn fatal_signal_prefix_retires_liveness_barrier_as_false() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "alive_fatal_target");
        let from = sched.test_admit_resident(SpawnOpts::default());
        let requester = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process.status = ProcessStatus::TrapWaiting;
                process.pending_trap = Some(Box::pin(std::future::pending()));
                process.push_signal(Signal::Exit {
                    from,
                    reason: ExitReason::Kill,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .expect("target is resident");
        let mut wait = stage_liveness_request(&mut sched, &requester, &target);

        sched.drain_resident_signal_wakeups();

        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(false));
        assert!(!sched.test_contains_resident(&target));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn hibernated_liveness_barrier_is_served_off_lane() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "alive_hibernated_target");
        let requester = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process.status = ProcessStatus::Hibernated;
            })
            .expect("target is resident");
        let mut wait = stage_liveness_request(&mut sched, &requester, &target);

        sched.drain_resident_signal_wakeups();

        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Hibernated));
    }

    fn tuple_tag(term: &Term) -> Option<String> {
        match term.view() {
            ReprView::Tuple(elems) => match elems.first().map(Term::view) {
                Some(ReprView::Atom(a)) => Some(a.atom().as_str().to_owned()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The production `erts_internal:request_system_task` route against a
    /// suspended parked target: the owner serves the GC off-slot, replies to
    /// the requester, consumes the armed one-shot, charges the parked process
    /// the collection's reductions, and never publishes the saved task. A
    /// second serve pass finds nothing (no double reply, no leaked request).
    #[test]
    fn suspended_service_serves_system_gc_once_and_consumes_the_one_shot() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_gc_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        let requester = sched.test_admit_resident(SpawnOpts::default());

        assert_eq!(
            sched.test_with_resident_mut_rescheduled(&target, |process| {
                let hold = process.prepare_selected_suspend_hold(suspender.clone())
                    .expect("the fixture admits its suspension hold");
                let count = process.commit_selected_suspend_hold(hold);
                process.status = ProcessStatus::Suspended;
                count
            }).expect("the suspension target remains seated"),
            1
        );
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));

        let queued = sched.test_with_resident_ops(|residents| {
            residents.queue_system_task(
                &target,
                requester.clone(),
                Term::from(42_i64),
                SystemTaskKind::GarbageCollect {
                    mode: GcRequest::Major,
                },
            )
        });
        assert!(queued, "a live suspended target accepts the system task");
        let reds_before = reductions_of(&sched, &target);

        // The production wake route: the queued signal's wakeup is drained at
        // the scheduler boundary and lands in the `Suspended` arm.
        sched.drain_resident_signal_wakeups();

        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        sched
            .test_with_resident(&target, |target_proc| {
                assert!(
                    target_proc.flags.gc_request.is_none(),
                    "the served GC request must be cleared"
                );
            })
            .expect("target is live");
        let expected_reply = Term::tuple(vec![
            Term::atom(Atom::known("garbage_collect")),
            Term::from(42_i64),
            Term::atom(Atom::known("true")),
        ]);
        let replies = sched
            .test_with_resident(&requester, |requester| requester.inbox.peek_all())
            .expect("requester is live");
        assert_eq!(replies, vec![expected_reply.clone()]);
        assert!(
            reductions_of(&sched, &target) > reds_before,
            "the collection's reduction cost is charged to the parked process"
        );

        // A second pass over the same resident must find nothing to serve.
        sched.service_suspended_process_signals(&target);
        let replies = sched
            .test_with_resident(&requester, |requester| requester.inbox.peek_all())
            .expect("requester is live");
        assert_eq!(replies, vec![expected_reply], "no double service");
    }

    /// An untrappable exit reaching a suspended parked process tears it down
    /// immediately: no resume, no bytecode, task and table entry both gone.
    #[test]
    fn suspended_fatal_exit_terminates_without_running_bytecode() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_kill_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        assert_eq!(
            sched.test_with_resident_mut_rescheduled(&target, |process| {
                let hold = process.prepare_selected_suspend_hold(suspender.clone())
                    .expect("the fixture admits its suspension hold");
                let count = process.commit_selected_suspend_hold(hold);
                process.status = ProcessStatus::Suspended;
                count
            }).expect("the suspension target remains seated"),
            1
        );

        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        let from = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 999, 0, 0));
        sched
            .test_with_resident_mut_preserving_membership(&target, |target| {
                target.push_signal(Signal::Exit {
                    from,
                    reason: ExitReason::Kill,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .expect("target is live");
        sched.wake_for_signal(target.clone());
        sched.drain_resident_signal_wakeups();

        assert!(
            !sched.test_contains_resident(&target),
            "a killed suspended process leaves the table without resuming"
        );
        assert!(!sched.has_task(&target));
    }

    /// Trappable exits and monitor DOWNs fold into the suspended process's
    /// mailbox at their arrival slots, interleaved with ordinary messages in
    /// true arrival order, while the process stays `Suspended` and unpublished.
    #[test]
    fn suspended_trappable_signals_convert_in_arrival_order() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_order_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        let peer = sched.test_admit_resident(SpawnOpts::default());
        let mref = sched
            .vm_identity_domain()
            .mint_ref([77, 0, 0])
            .expect("mint monitor ref");
        sched
            .test_with_resident_ops(|residents| residents.monitor(&target, &peer, mref.clone()))
            .expect("place target's monitor on the peer");
        sched
            .test_with_resident_mut_preserving_membership(&target, |target| {
                target.flags.trap_exit = true
            })
            .expect("target is live");
        assert_eq!(
            sched.test_with_resident_mut_rescheduled(&target, |process| {
                let hold = process.prepare_selected_suspend_hold(suspender.clone())
                    .expect("the fixture admits its suspension hold");
                let count = process.commit_selected_suspend_hold(hold);
                process.status = ProcessStatus::Suspended;
                count
            }).expect("the suspension target remains seated"),
            1
        );

        let die = Term::atom_indexed(sched.atom_table().intern("die").expect("intern"));
        let bye = Term::atom_indexed(sched.atom_table().intern("bye").expect("intern"));
        sched
            .test_with_resident_mut_preserving_membership(&target, |proc| {
                proc.push_signal(Signal::Exit {
                    from: peer.clone(),
                    reason: ExitReason::Abnormal(die.clone()),
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
                proc.push_with_token(Term::from(7_i64), None);
                proc.push_signal(Signal::Down {
                    ref_id: mref,
                    object: MonitorObject::Pid(peer.clone()),
                    reason: bye,
                });
            })
            .expect("target is live");
        sched.wake_for_signal(target.clone());
        sched.drain_resident_signal_wakeups();

        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "converting signals for a held process publishes no wake"
        );
        let mailbox = sched
            .test_with_resident(&target, |target| target.inbox.peek_all())
            .expect("target is live");
        assert_eq!(mailbox.len(), 3, "all three arrivals are mailbox entries");
        assert_eq!(tuple_tag(&mailbox[0]).as_deref(), Some("EXIT"));
        assert_eq!(mailbox[1], Term::from(7_i64));
        assert_eq!(tuple_tag(&mailbox[2]).as_deref(), Some("DOWN"));
    }

    /// A message delivered under the hold cannot wake the target; the last
    /// resume publishes exactly one runnable wake, and the resumed receive
    /// consumes the retained message.
    #[test]
    fn resume_with_message_delivered_under_hold_publishes_exactly_one_wake() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_resume_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        assert_eq!(
            sched.test_with_resident_mut_rescheduled(&target, |process| {
                let hold = process.prepare_selected_suspend_hold(suspender.clone())
                    .expect("the fixture admits its suspension hold");
                let count = process.commit_selected_suspend_hold(hold);
                process.status = ProcessStatus::Suspended;
                count
            }).expect("the suspension target remains seated"),
            1
        );

        assert!(
            sched.test_with_resident_ops(|residents| residents.send(&target, Term::from(1_i64)))
        );
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "delivery under the hold must not queue a wake"
        );

        assert_eq!(
            sched.test_with_resident_mut_rescheduled(&target, |process| {
                let remaining = process.remove_suspender(&suspender);
                if remaining == Some(0) {
                    process.status = ProcessStatus::Runnable;
                }
                remaining
            }).expect("the resumed target remains seated"),
            Some(0)
        );
        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "the rescheduled resident already owns its runnable queue seat"
        );

        sched.drain_resident_signal_wakeups();
        assert!(sched.test_pending_wakeup_nominations().is_empty());

        let slot = sched.run_one();
        assert!(
            matches!(slot, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &target),
            "the resumed receive consumes the retained message: {slot:?}"
        );
    }
}
