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
mod native_crash_report;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_config::BootMode;
use dreamvm_error::Class as ExceptionClass;

use dreamvm_interp::{
    CurrentProcessSlot, Dispatcher, HibernateContinuation, InterpError, LatencyPolicy,
    ProcessBifCtx, ProcessImpl, RunningSlotContext, SchedulerInfo,
};
use dreamvm_ir::DreamModule;

use dreamvm_nif::{CanonicalMapBuildBudget, Encode, EncodeContext, EncodeRecipe};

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

use dreamvm_term::{BuiltTerm, OwnedTerm, PreparedTermBuildPlan, RegionSetTermBuildRejection};

use crate::process_kernel::RunningResidentMaterialization;
use crate::resident_store::{ActiveExecution, InitialMembership, ResidentExecution};
use crate::root_inventory::RootCountPlan;

use crate::task::PendingResidentMaterialization;
use crate::{DirectSpawnError, EntryPoint, RunResult, Scheduler, Task};
use helpers::max_heap_size_do_kill;

use helpers::{
    SelectedSystemMonitorEvent, SelectedSystemMonitorMfa, check_long_msgq_edges,
    queue_selected_system_monitor_event, selected_profile_mfa_at_ip, selected_schedule_mfa,
    selected_system_monitor_mfa_at_ip,
};

use module_load::{AutoloadFailure, AutoloadRequest};

/// Slot budget for an armed `init:stop` halt drain (see
/// `SchedulerIo::halt_drain`). Quiescence normally arrives within a handful
/// of slots (the io chain after `q().` is shell -> group -> user_drv ->
/// prim_tty); the budget only matters when a busy-looping process never
/// parks. 100k slots keeps that worst case sub-second-ish in debug builds
/// while leaving generous room for a deep io fan-out.
const HALT_DRAIN_SLOT_BUDGET: u32 = 100_000;

const SELECTED_NATIVE_APPLY_RETRY_DELAY_MS: u64 = 1;

// No resident word, Task borrow or resource owner crosses retirement.
// Logical budget accounting remains with the original Task. Only its
// physical slice identity, trace and timing state cross retirement.
type SameSlotContinuation = (
    DreamPid,
    crate::resident_store::ResidentAddress,
    bool,
    std::time::Duration,
    u32,
    usize,
    Option<Option<SelectedSystemMonitorMfa>>,
);

type ColdNativeRetirement = (
    Option<Box<dyn crate::SelectedNativeContinuation>>,
    crate::process_kernel::NativeStepOutcome,
    u32,
);

/// Rare post-slot effects and retries, allocated lazily behind a single
/// `RefCell<Option<Box<Self>>>` so ordinary actor turns pay only a 16-byte
/// stack slot and zero initialization work.
#[derive(Default)]
struct ColdPostSlotEffects {
    system_task_retry: Option<DreamPid>,
    nif_init_retry: Option<DreamPid>,
    nif_init_retirement: Option<(DreamPid, dreamvm_interp::ResidentCodeMutationRetirement)>,
    ets_candidate_retirement: Option<(DreamPid, OwnedTerm)>,
    ets_clear_retirement: Option<(DreamPid, dreamvm_interp::ResidentEtsClearRetirementOwner)>,
    on_load_trace_retirement: Option<(
        DreamPid,
        dreamvm_bif_erlang::trace::SelectedOnLoadTraceRetirement,
    )>,
    lexical_semantic_retry: Option<(DreamPid, u8)>,
    receive_removal_retry: Option<(DreamPid, u8)>,
    signal_service: Option<DreamPid>,
    send_trace_callback: Option<DreamPid>,
    call_trace_callback: Option<DreamPid>,
    name_trace_callback: Option<DreamPid>,
    rootless_trace_callback: Option<DreamPid>,
    classic_birth_callback: Option<SelectedClassicPostlease>,
    process_info_probe: Option<DreamPid>,
    process_info_probe_retirement:
        Option<(DreamPid, crate::process_info_probe::PendingResidentProcessInfoProbe)>,
    system_task_containment: Option<(DreamPid, crate::host_attachment::HostPanic)>,
    introspect_retirement: Option<(DreamPid, crate::process_kernel::SelectedIntrospectCompletion)>,
    on_load_terminal_effect: Option<crate::task::OnLoadCoordinatorTerminalEffect>,
    native_step: Option<dreamvm_interp::NativeLocalCallEntryRequest>,
    native_retirement: Option<ColdNativeRetirement>,
    next_same_slot: Option<SameSlotContinuation>,
}

impl ColdPostSlotEffects {
    #[cold]
    #[inline(never)]
    fn alloc_boxed() -> Box<Self> {
        Box::new(Self::default())
    }
}

#[derive(Clone, Copy)]
enum ColdPidEffectKind {
    SystemTaskRetry,
    NifInitRetry,
    SignalService,
    SendTraceCallback,
    CallTraceCallback,
    NameTraceCallback,
    RootlessTraceCallback,
    ProcessInfoProbe,
}

#[cold]
#[inline(never)]
fn stage_cold_pid_effect(
    cell: &std::cell::RefCell<Option<Box<ColdPostSlotEffects>>>,
    kind: ColdPidEffectKind,
    pid: &DreamPid,
) {
    let mut guard = cell.borrow_mut();
    let effects = guard.get_or_insert_with(ColdPostSlotEffects::alloc_boxed);
    let cloned = pid.clone();
    match kind {
        ColdPidEffectKind::SystemTaskRetry => effects.system_task_retry = Some(cloned),
        ColdPidEffectKind::NifInitRetry => effects.nif_init_retry = Some(cloned),
        ColdPidEffectKind::SignalService => effects.signal_service = Some(cloned),
        ColdPidEffectKind::SendTraceCallback => effects.send_trace_callback = Some(cloned),
        ColdPidEffectKind::CallTraceCallback => effects.call_trace_callback = Some(cloned),
        ColdPidEffectKind::NameTraceCallback => effects.name_trace_callback = Some(cloned),
        ColdPidEffectKind::RootlessTraceCallback => effects.rootless_trace_callback = Some(cloned),
        ColdPidEffectKind::ProcessInfoProbe => effects.process_info_probe = Some(cloned),
    }
}

#[cold]
#[inline(never)]
fn stage_cold_retry_effect(
    cell: &std::cell::RefCell<Option<Box<ColdPostSlotEffects>>>,
    is_receive_removal: bool,
    pid: &DreamPid,
    attempt: u8,
) {
    let mut guard = cell.borrow_mut();
    let effects = guard.get_or_insert_with(ColdPostSlotEffects::alloc_boxed);
    let entry = Some((pid.clone(), attempt));
    if is_receive_removal {
        effects.receive_removal_retry = entry;
    } else {
        effects.lexical_semantic_retry = entry;
    }
}

#[cold]
#[inline(never)]
fn stage_cold_classic_birth_callback(
    cell: &std::cell::RefCell<Option<Box<ColdPostSlotEffects>>>,
    callback: SelectedClassicPostlease,
) {
    let mut guard = cell.borrow_mut();
    let effects = guard.get_or_insert_with(ColdPostSlotEffects::alloc_boxed);
    effects.classic_birth_callback = Some(callback);
}

#[inline]
fn clear_cold_receive_removal_retry(
    cell: &std::cell::RefCell<Option<Box<ColdPostSlotEffects>>>,
) {
    if let Some(effects) = cell.borrow_mut().as_deref_mut() {
        effects.receive_removal_retry = None;
    }
}

#[cold]
#[inline(never)]
fn emit_slot_long_schedule(
    vm_registries: &dreamvm_bif_erlang::vm_registries::VmRegistries,
    identity_domain: &dreamvm_term::VmIdentityDomain,
    system_monitor_sender: &dreamvm_node_substrate::HostOpSender,
    erl_pid: &DreamPid,
    slot_elapsed: std::time::Duration,
    in_mfa: &Option<Option<SelectedSystemMonitorMfa>>,
    out_mfa: &Option<Option<SelectedSystemMonitorMfa>>,
) {
    match dreamvm_bif_erlang::trace::system_monitor_sessions_on(vm_registries) {
        Ok(sessions) => {
            for (_, snap) in sessions {
                let Some(mon_pid) = snap.pid else {
                    continue;
                };
                if snap.long_schedule_ms == 0
                    || slot_elapsed <= std::time::Duration::from_millis(snap.long_schedule_ms)
                {
                    continue;
                }
                mon_pid
                    .local_parts(identity_domain)
                    .expect("system monitor target must belong to this VM");
                let event = SelectedSystemMonitorEvent::LongSchedule {
                    process: erl_pid.clone(),
                    elapsed_ms: slot_elapsed.as_millis() as u64,
                    in_mfa: in_mfa.as_ref().cloned().flatten(),
                    out_mfa: out_mfa.as_ref().cloned().flatten(),
                };
                let _ = queue_selected_system_monitor_event(
                    system_monitor_sender,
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
}

// Keep the large retirement receipts in this one frame instead of repeating
// their temporary storage at every finish_slot expansion. The seats carry
// them past the resident lease; retirement still happens after restoration.
#[inline(never)]
fn collect_slot_retirements(
    interp: &mut ProcessImpl,
    pid: &DreamPid,
    cold_effects: &std::cell::RefCell<Option<Box<ColdPostSlotEffects>>>,
) {
    let on_load = interp.take_on_load_trace_retirement();
    let ets_clear = interp.take_ets_clear_retirement();
    let ets_candidate = interp.take_ets_candidate_retirement();
    let code_mutation = interp.take_resident_code_mutation_retirement();
    if on_load.is_none() && ets_clear.is_none() && ets_candidate.is_none() && code_mutation.is_none() {
        return;
    }
    let mut guard = cold_effects.borrow_mut();
    let effects = guard.get_or_insert_with(ColdPostSlotEffects::alloc_boxed);
    if let Some(retirement) = on_load {
        assert!(effects.on_load_trace_retirement.is_none());
        effects.on_load_trace_retirement = Some((pid.clone(), retirement));
    }
    if let Some(retirement) = ets_clear {
        assert!(effects.ets_clear_retirement.is_none());
        effects.ets_clear_retirement = Some((pid.clone(), retirement));
    }
    if let Some(retirement) = ets_candidate {
        assert!(effects.ets_candidate_retirement.is_none());
        effects.ets_candidate_retirement = Some((pid.clone(), retirement));
    }
    if let Some(retirement) = code_mutation {
        assert!(effects.nif_init_retirement.is_none());
        effects.nif_init_retirement = Some((pid.clone(), retirement));
    }
}

#[cfg(feature = "test-observability")]
pub(crate) mod direct_yield_observation {
    use dreamvm_term::Pid;
    use std::cell::RefCell;

    thread_local! {
        static ACTIVE: RefCell<Option<(Pid, usize)>> = const { RefCell::new(None) };
    }

    pub(crate) fn record(pid: &Pid) {
        ACTIVE.with_borrow_mut(|active| {
            if let Some((target, count)) = active
                && target == pid
            {
                *count += 1;
            }
        });
    }

    pub(crate) fn observe<R>(pid: &Pid, action: impl FnOnce() -> R) -> (R, usize) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                ACTIVE.with_borrow_mut(|active| *active = None);
            }
        }
        ACTIVE.with_borrow_mut(|active| {
            assert!(active.is_none(), "direct yield observation cannot nest");
            *active = Some((pid.clone(), 0));
        });
        let _reset = Reset;
        let result = action();
        let count = ACTIVE.with_borrow(|active| active.as_ref().expect("armed observer").1);
        (result, count)
    }
}

/// Return user-mode CPU for the current scheduler thread, never wall/system time.
pub(crate) fn thread_user_cpu_us() -> Option<u64> {
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    {
        use nix::sys::time::TimeValLike;
        let usage =
            nix::sys::resource::getrusage(nix::sys::resource::UsageWho::RUSAGE_THREAD).ok()?;
        u64::try_from(usage.user_time().num_microseconds()).ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd")))]
    {
        None
    }
}

/// Physical terminal cleanup uses the same trace-to-Live fence as ordinary
/// close, without admitting lifecycle delivery after dispatch has halted.
fn shutdown_retire_ports(
    table: &mut dreamvm_port::PortTable,
    vm: &dreamvm_bif_erlang::VmRegistries,
    services: &dreamvm_process::ProcessServices,
    owner: Option<&DreamPid>,
) -> Option<Box<dyn std::any::Any + Send>> {
    let domain = table.identity_domain().clone();
    let mut first = None;
    let mut attempt = 0;
    while let Some(port) = table
        .shutdown_next_port(owner)
        .expect("shutdown retains its original local owner")
    {
        let mut sessions = vm.trace_write();
        let identity = dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(&port, &domain)
            .expect("shutdown retains the original full Port domain");
        let mut retirement = if sessions.has_selected_port_trace(&identity, &domain) {
            match sessions.prepare_selected_port_trace_retirement(identity, &domain) {
                Ok(retirement) => Some(retirement),
                Err(dreamvm_trace::registry::SelectedTraceePublicationRejection::Allocation) => {
                    drop(sessions);
                    crate::process_kernel::wait_selected_cleanup_admission(&mut attempt);
                    continue;
                }
                Err(failure) => {
                    panic!("shutdown trace retirement violates its invariant: {failure:?}")
                }
            }
        } else {
            None
        };
        let mut closed = table
            .shutdown_take_port(&port)
            .expect("shutdown retains the exact original table seat");
        if let Some(retirement) = &mut retirement {
            sessions.commit_selected_port_trace_retirement(retirement, &domain);
        }
        drop(sessions);
        attempt = 0;
        let callbacks = closed.finish_callbacks();
        let unregister = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = services.unregister_port(&port);
        }));
        let sources = closed.retire();
        let associations = retirement.map_or(Ok(()), |retirement| retirement.retire());
        for incident in [
            callbacks.err(),
            unregister.err(),
            sources.err(),
            associations.err(),
        ]
        .into_iter()
        .flatten()
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }
    first
}

/// One Task's logical budget and already published ordinary-work prefix.
///
/// Interpreter budget and virtual work remain in `ProcessImpl`. Service may
/// publish completed work without closing that budget. Running observations
/// and later folds add only the suffix beyond this prefix.
#[derive(Default)]
pub(crate) struct SlotReductionAccounting {
    pub(crate) open: bool,
    accounted_prefix: u64,
}

impl SlotReductionAccounting {
    pub(crate) fn begin_turn(
        &mut self,
        process: &mut ProcessImpl,
        metrics: &dreamvm_resources::runtime_metrics::RuntimeMetrics,
    ) {
        assert!(!self.open, "only a closed logical turn gets a fresh budget");
        process.reset_slot_reductions();
        self.open = true;
        self.accounted_prefix = 0;
        metrics.add_context_switch();
    }

    pub(crate) fn current_spent(&self, reported: u64) -> u64 {
        if self.open {
            reported.saturating_sub(self.accounted_prefix)
        } else {
            0
        }
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.accounted_prefix = 0;
    }

    /// A postlease producer already publishes this charge to Process and VM.
    /// Retain any earlier uncommitted suffix rather than acknowledging it too.
    pub(crate) fn acknowledge_published_charge(&mut self, before: u64, after: u64) {
        if self.open {
            self.accounted_prefix = self
                .accounted_prefix
                .saturating_add(after.saturating_sub(before));
        }
    }

    /// Publish the current suffix once without granting a new budget.
    fn fold(
        &mut self,
        reported: u64,
        metrics: &dreamvm_resources::runtime_metrics::RuntimeMetrics,
        charge_resident: impl FnOnce(u64) -> bool,
    ) -> bool {
        if !self.open {
            return false;
        }
        let spent = self.current_spent(reported);
        if spent == 0 {
            return true;
        }
        if !charge_resident(spent) {
            return false;
        }
        self.accounted_prefix = reported;
        metrics.add_reductions(spent);
        true
    }

    /// Complete one private native budget and open the next logical turn.
    /// The original resident and mutable interpreter loan are both still
    /// seated, so no physical dequeue or schedule trace edge occurs here.
    fn quiet_refill(
        &mut self,
        process: &mut ProcessImpl,
        resident_ops: &mut ResidentOps<'_, '_>,
        metrics: &dreamvm_resources::runtime_metrics::RuntimeMetrics,
        logical_slot_clock: &mut u64,
        remaining: i32,
    ) -> Option<i32> {
        if !self.open
            || remaining > 0
            || remaining > process.fcalls
            || remaining < -LatencyPolicy::SLOT_BUDGET
        {
            return None;
        }
        let prior = process.fcalls;
        process.fcalls = remaining;
        let spent = process.current_slot_reductions();
        if !self.fold(spent, metrics, |spent| {
            resident_ops.add_current_native_reductions(spent)
        }) {
            process.fcalls = prior;
            return None;
        }
        self.close();
        self.begin_turn(process, metrics);
        *logical_slot_clock = logical_slot_clock.wrapping_add(1);
        #[cfg(all(feature = "beam", feature = "test-observability"))]
        crate::effect_counters::record_native_quiet_refill();
        Some(process.fcalls)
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

// A completed effect transfers its exact continuation without another
// allocation; retries keep their original transaction holder.
enum SelectedClassicPostlease {
    Primitive(dreamvm_term::Pid),
    Birth(dreamvm_term::Pid),
    Datagram(dreamvm_term::Pid),
    PortHome(dreamvm_term::Pid),
}

#[allow(clippy::large_enum_variant)]
enum PendingResidentMaterializationAttempt {
    Installed,
    #[cfg(feature = "scoped-transaction-jit")]
    BeamSendContinue,
    CallbackTrapInstalled,
    MailboxAwaitStarted,
    BeamYield,
    RustlerNifComplete,
    NativeFiber(crate::task::PendingNativeFiberSendSuccess),
    NativeRequestComplete(dreamvm_term::Ref),
    FiberEval(crate::task::PreparedResidentFiberEval),
    FiberResolver(crate::task::PreparedResidentFiberResolver),
    FiberDeliver(dreamvm_process::FiberDeliver),
    InetWaitInstalled,
    InetSignalFirst(crate::task::PendingResidentInetControl),
    ExceptionFrom(crate::task::CompletedResidentExceptionFromSequence),
    NifInitRetry {
        request: dreamvm_interp::ResidentNifInitRequest,
        allocation_retry: bool,
    },
    SpawnPostpublication(crate::process_kernel::PreparedRunningProcessBifContainment),
    ClassicBirthPostlease(crate::task::PendingResidentClassicBirth),
    NativeSpawnPostlease(crate::selected_native_spawn::PendingResidentNativeSpawn),
    PortHomePostlease(crate::port_home_operation::PendingResidentPortHome),
    ProcessInfoProbePostlease(crate::process_info_probe::PendingResidentProcessInfoProbe),
    ProcessInfoProbeSignalYield,
    ProcessInfoProbeFatal {
        pending: crate::process_info_probe::PendingResidentProcessInfoProbe,
        failure: dreamvm_interp::ResidentStatelessBifFailure,
    },
    PrimitiveConnectPostlease(crate::primitive_port_connect::PendingResidentPrimitivePortConnect),
    ClassicDatagramPostlease(crate::classic_datagram::PendingResidentClassicDatagram),
    ClassicDatagramSendPostlease(crate::task::PendingResidentSend),
    Retry(PendingResidentMaterialization),
    Fatal(InterpError),
}

enum SelectedFiberEvalAdmission {
    Ready(DreamPid),
    Retry(crate::task::PreparedResidentFiberEval),
    Unavailable(crate::task::PreparedResidentFiberEval),
    Fatal,
}

enum SelectedFiberEvalJoinedAdmission<P> {
    Ready(DreamPid),
    Retry(crate::task::PreparedResidentFiberEval, P),
    Unavailable(crate::task::PreparedResidentFiberEval, P),
    Fatal(P),
}

enum SelectedFreshChildImport {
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
    task: Task,
    argument_count: usize,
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
            mut placement,
            task,
            argument_count,
        } = self;
        let pid = process.pid().clone();
        let atom_table = kernel.state().arc_atom_table();
        let lease = kernel.state.term_domain_lease();
        let (candidate, mut publication) = process
            .into_runtime_admission()
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let seat = kernel
            .residents
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Beam(
                    crate::resident_store::BeamTaskOwner::new(task),
                )),
                InitialMembership::Queued,
            )
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let mut resident = Some(seat.install());
        let mut detach_retirement = None;
        let arguments = loop {
            // Existing claims retain permission through PID publication. Only
            // unclaimed sources need the reachable-entry retirement recheck.
            let has_literal_area_admissions = publication.has_literal_area_admissions();
            let arguments = if argument_count == 0 || has_literal_area_admissions {
                None
            } else {
                let prepared = resident
                    .as_mut()
                    .expect("the unpublished entry retains its seat")
                    .with_private_beam_arguments(|mut scope, task| {
                        if !scope.has_persistent_literal_origins() {
                            return Ok(None);
                        }
                        task.interp
                            .with_selected_spawn_argument_slots(argument_count, |words| {
                                scope
                                    .detach_owned_term_cohort(lease, words, &mut detach_retirement)
                                    .result
                                    .map(Some)
                                    .map_err(|_| DirectSpawnError::SystemLimit)
                            })
                            .expect("the original entry prefix remains reserved")
                    });
                match prepared {
                    Ok(arguments) => arguments,
                    Err(error) => {
                        // Roll the private body back before retiring its failed
                        // detach owners, and only after the heap callback ended.
                        drop(resident.take());
                        if let Some(cancellation) = detach_retirement.take()
                            && let Err(incident) = cancellation.retire()
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return Err(error);
                    }
                }
            };
            let mut retired = false;
            let published = publication.try_publish_if_with_claim(
                &mut || {
                    if !has_literal_area_admissions
                        && arguments
                            .as_ref()
                            .is_some_and(|cohort| !cohort.persistent_literals_are_published())
                    {
                        retired = true;
                        return false;
                    }
                    // The placement token already owns its write guard and exact
                    // capacity. Insertion acquires no lock and occurs only after
                    // this birth is ordered before the release's live snapshot.
                    if let Some(placement) = placement.take() {
                        placement.publish();
                    }
                    true
                },
                &mut |claim| {
                    if let Some(cancellation) = detach_retirement.take() {
                        resident
                            .as_mut()
                            .expect("a successful publication still owns its private seat")
                            .with_private_beam_arguments(|_, task| {
                                task.interp.retain_resident_code_mutation_retirement(
                                    dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                                        cancellation,
                                    ),
                                );
                            });
                    }
                    let _ = resident
                        .take()
                        .expect("the ready entry commits once")
                        .commit(claim);
                },
            );
            if published {
                break arguments;
            }
            assert!(retired, "a private BEAM PID publishes once");
            let mut arguments = arguments;
            resident
                .as_mut()
                .expect("the retired entry remains private")
                .with_private_beam_arguments(|mut scope, task| {
                    task.interp
                        .with_selected_spawn_argument_slots(argument_count, |words| {
                            let mut outputs = Vec::new();
                            outputs
                                .try_reserve_exact(words.len())
                                .map_err(|_| DirectSpawnError::SystemLimit)?;
                            outputs.resize(words.len(), scope.nil());
                            let mut slots = dreamvm_gc::RootSlotBuffer::try_with_len(words.len())
                                .ok_or(DirectSpawnError::SystemLimit)?;
                            for (seat, word) in slots.iter_mut().zip(words.iter_mut()) {
                                *seat = Some(word);
                            }
                            let roots = dreamvm_gc::Rootset::from_complete_slot_buffer(slots)
                                .expect("every original entry argument is rooted");
                            let installer = scope
                                .prepare_guarded_owned_term_cohort_install(
                                    lease,
                                    &mut arguments,
                                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                                    &mut outputs,
                                    |_| Ok::<_, core::convert::Infallible>(roots),
                                )
                                .map_err(|_| DirectSpawnError::SystemLimit)?;
                            let commit = installer
                                .install()
                                .map_err(|_| DirectSpawnError::SystemLimit)?;
                            if commit.retirement_incident {
                                return Err(DirectSpawnError::SystemLimit);
                            }
                            words.copy_from_slice(&outputs);
                            Ok(())
                        })
                        .expect("the original entry prefix remains reserved")
                })?;
            // The old guard contains retired cells by design. The next loop
            // captures the newly installed X roots, never that old cohort.
            if let Some(arguments) = arguments
                && let Some(incident) =
                    crate::process_kernel::retire_selected_send_values(arguments.into_exact_terms())
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
        };
        if let Some(arguments) = arguments
            && let Some(incident) =
                crate::process_kernel::retire_selected_send_values(arguments.into_exact_terms())
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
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

/// Original post-dispatch outcome retained while its collection edge retries.
/// Success has already detached its value through the selected return holder;
/// this continuation contains no copied resident execution word.
pub(crate) type GcRetrySeat = Box<[Option<PendingGc>; 1]>;

/// The original GC purpose, with no invented dispatch outcome for system tasks.
#[allow(
    clippy::large_enum_variant,
    reason = "the preallocated original GC seat moves its purpose without another allocation"
)]
pub(crate) enum PendingGc {
    PostDispatch(PendingPostDispatchGc),
    SystemTask(PendingSystemTaskGc),
}

pub(crate) struct PendingSystemTaskGc {
    pub(crate) purpose: PendingSystemTaskGcPurpose,
    pub(crate) requested_mode: dreamvm_process::GcRequest,
    pub(crate) start_info: Option<dreamvm_process::inbox::ResidentGcTraceInfo>,
    pub(crate) generation: dreamvm_process::DirectoryGeneration,
    pub(crate) x_extent: usize,
    pub(crate) y_extent: usize,
    pub(crate) trace: Option<crate::process_kernel::PendingSelectedGcTrace>,
    pub(crate) phase: Option<PendingSelectedGcPhase>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the literal release continuation carries its original admitted resources inline across GC retries"
)]
pub(crate) enum PendingSystemTaskGcPurpose {
    Requests,
    NativeLiteralRelease,
    NativeHost,
    LiteralRelease {
        request: Option<dreamvm_process::PendingPersistentLiteralRelease>,
        copied: bool,
        allocation: Option<dreamvm_gc::ProcessRegionMaxHeapAdmission>,
        hibernate_reductions: Option<u32>,
    },
}

pub(crate) enum PendingSelectedGcPhase {
    CaptureStart(dreamvm_gc::ProcessRegionCollectionRequest),
    Start(dreamvm_gc::ProcessRegionCollectionRequest),
    Admission(dreamvm_gc::ProcessRegionCollectionAdmission),
    Max(dreamvm_gc::ProcessRegionDeferredCollection),
    MinorEnd(dreamvm_gc::ProcessRegionDeferredCollection),
    MajorStart(dreamvm_gc::ProcessRegionDeferredCollection),
    Completed {
        reductions: u32,
        retirement_incident: bool,
    },
    Refused,
    Cancelled,
}

impl PendingSystemTaskGcPurpose {
    fn retire_literal_source(&mut self) -> std::thread::Result<()> {
        match self {
            Self::LiteralRelease { request, .. } => request
                .take()
                .map_or(Ok(()), retire_literal_release_request),
            Self::Requests | Self::NativeLiteralRelease | Self::NativeHost => Ok(()),
        }
    }

    pub(crate) fn complete_literal_release(&mut self) {
        let Self::LiteralRelease {
            request,
            copied: true,
            hibernate_reductions: Some(_),
            ..
        } = self
        else {
            return;
        };
        let Some(request) = request.take() else {
            return;
        };
        let dreamvm_process::PendingPersistentLiteralRelease {
            source, completion, ..
        } = request;
        let incident = crate::process_kernel::retire_selected_send_values(source);
        completion.complete();
        if let Some(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

impl Drop for PendingSystemTaskGcPurpose {
    fn drop(&mut self) {
        // Normal retirement returns incidents through its original terminal.
        // Abandoned task and transfer metadata still retire each role.
        if let Err(incident) = self.retire_literal_source() {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

pub(crate) fn retire_literal_release_request(
    request: dreamvm_process::PendingPersistentLiteralRelease,
) -> std::thread::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(request)))
}

impl PendingGc {
    pub(crate) fn retire_literal_source(&mut self) -> std::thread::Result<()> {
        match self {
            Self::SystemTask(pending) => pending.purpose.retire_literal_source(),
            Self::PostDispatch(_) => Ok(()),
        }
    }

    pub(crate) fn is_native_literal_release(&self) -> bool {
        matches!(
            self,
            Self::SystemTask(PendingSystemTaskGc {
                purpose: PendingSystemTaskGcPurpose::NativeLiteralRelease,
                ..
            })
        )
    }

    pub(crate) fn is_literal_release(&self) -> bool {
        matches!(
            self,
            Self::SystemTask(PendingSystemTaskGc {
                purpose: PendingSystemTaskGcPurpose::LiteralRelease { .. },
                ..
            })
        )
    }

    pub(crate) fn freezes_source(&self) -> bool {
        fn phase_freezes(phase: &PendingSelectedGcPhase) -> bool {
            // Start remains in the seat while trace publication temporarily
            // lends its trace. Keep the captured observation valid throughout
            // that callback and the collection that follows it.
            matches!(
                phase,
                PendingSelectedGcPhase::Start(_)
                    | PendingSelectedGcPhase::Admission(_)
                    | PendingSelectedGcPhase::Max(_)
                    | PendingSelectedGcPhase::MinorEnd(_)
                    | PendingSelectedGcPhase::MajorStart(_)
                    | PendingSelectedGcPhase::Completed { .. }
            )
        }
        match self {
            Self::SystemTask(pending) => {
                if matches!(pending.phase, Some(PendingSelectedGcPhase::Cancelled)) {
                    false
                } else {
                    matches!(
                        pending.purpose,
                        PendingSystemTaskGcPurpose::LiteralRelease { .. }
                            | PendingSystemTaskGcPurpose::NativeLiteralRelease
                    ) || pending.phase.as_ref().is_some_and(phase_freezes)
                }
            }
            Self::PostDispatch(pending) => match pending.state.as_ref() {
                Some(PendingPostDispatchGcState::BeforeCollection {
                    phase: Some(phase), ..
                }) => phase_freezes(phase),
                _ => false,
            },
        }
    }

    pub(crate) fn collection_phase_mut(&mut self) -> Option<&mut Option<PendingSelectedGcPhase>> {
        match self {
            Self::SystemTask(pending) => Some(&mut pending.phase),
            Self::PostDispatch(pending) => match pending.state.as_mut()? {
                PendingPostDispatchGcState::BeforeCollection { phase, .. } => Some(phase),
            },
        }
    }

    pub(crate) fn trace_capture(
        &self,
    ) -> Option<(
        dreamvm_gc::ProcessRegionCollectionRequest,
        Option<dreamvm_process::inbox::ResidentGcTraceInfo>,
    )> {
        let (phase, info) = match self {
            Self::SystemTask(pending) => (&pending.phase, pending.start_info),
            Self::PostDispatch(pending) => match pending.state.as_ref()? {
                PendingPostDispatchGcState::BeforeCollection {
                    phase, start_info, ..
                } => (phase, *start_info),
            },
        };
        match phase {
            Some(PendingSelectedGcPhase::CaptureStart(request)) => Some((*request, info)),
            _ => None,
        }
    }

    pub(crate) fn trace_start_info_mut(
        &mut self,
    ) -> Option<&mut Option<dreamvm_process::inbox::ResidentGcTraceInfo>> {
        match self {
            Self::SystemTask(pending) => Some(&mut pending.start_info),
            Self::PostDispatch(pending) => match pending.state.as_mut()? {
                PendingPostDispatchGcState::BeforeCollection { start_info, .. } => Some(start_info),
            },
        }
    }

    pub(crate) fn cancel_source_for_terminal(&mut self) {
        // A proven terminal owns retirement of the frozen trace. Its mark
        // plan must end before terminal service can mutate the old heap.
        if self.freezes_source()
            && let Some(phase) = self.collection_phase_mut()
        {
            *phase = Some(PendingSelectedGcPhase::Cancelled);
        }
    }
    pub(crate) fn post_dispatch(&self) -> Option<&PendingPostDispatchGc> {
        match self {
            Self::PostDispatch(pending) => Some(pending),
            Self::SystemTask(_) => None,
        }
    }
    pub(crate) fn post_dispatch_mut(&mut self) -> Option<&mut PendingPostDispatchGc> {
        match self {
            Self::PostDispatch(pending) => Some(pending),
            Self::SystemTask(_) => None,
        }
    }
    pub(crate) fn generation(&self) -> dreamvm_process::DirectoryGeneration {
        match self {
            Self::PostDispatch(pending) => pending.generation,
            Self::SystemTask(pending) => pending.generation,
        }
    }
    pub(crate) fn trace_mut(
        &mut self,
    ) -> Option<&mut Option<crate::process_kernel::PendingSelectedGcTrace>> {
        match self {
            Self::PostDispatch(pending) => match pending.state.as_mut()? {
                PendingPostDispatchGcState::BeforeCollection { trace, .. } => Some(trace),
            },
            Self::SystemTask(pending) => Some(&mut pending.trace),
        }
    }
    pub(crate) fn has_trace(&self) -> bool {
        match self {
            Self::PostDispatch(pending) => match pending.state.as_ref() {
                Some(PendingPostDispatchGcState::BeforeCollection {
                    phase: Some(PendingSelectedGcPhase::Cancelled),
                    ..
                }) => false,
                Some(PendingPostDispatchGcState::BeforeCollection { trace: Some(_), .. })
                | Some(PendingPostDispatchGcState::BeforeCollection {
                    phase: Some(PendingSelectedGcPhase::CaptureStart(_)),
                    ..
                }) => true,
                _ => false,
            },
            Self::SystemTask(pending) => {
                pending.trace.is_some()
                    && !matches!(pending.phase, Some(PendingSelectedGcPhase::Cancelled))
            }
        }
    }
}
pub(crate) struct PendingPostDispatchGc {
    pub(crate) generation: dreamvm_process::DirectoryGeneration,
    pub(crate) result: Option<Result<(), InterpError>>,
    pub(crate) owned_return_value: Option<OwnedTerm>,
    pub(crate) post_effect: PostBeamSlotEffect,
    pub(crate) on_load_returned: bool,
    pub(crate) selected_native_fiber_wait: bool,
    pub(crate) state: Option<PendingPostDispatchGcState>,
}

#[inline(never)]
#[allow(
    clippy::too_many_arguments,
    reason = "each field moves into the pre-admitted exact GC purpose"
)]
fn retain_post_dispatch_gc(
    seat: &mut GcRetrySeat,
    generation: dreamvm_process::DirectoryGeneration,
    result: Result<(), InterpError>,
    owned_return_value: Option<OwnedTerm>,
    post_effect: PostBeamSlotEffect,
    on_load_returned: bool,
    selected_native_fiber_wait: bool,
    snapshot: RunningGcSnapshot,
    x_extent: usize,
    y_extent: usize,
    allocation_pressure: bool,
    heap_capacity_request: Option<dreamvm_term::YoungCapacityRequest>,
    trace: Option<crate::process_kernel::PendingSelectedGcTrace>,
    start_info: Option<dreamvm_process::inbox::ResidentGcTraceInfo>,
    phase: Option<PendingSelectedGcPhase>,
) {
    assert!(
        seat[0].is_none(),
        "an empty seat admits one exact GC purpose"
    );
    seat[0] = Some(PendingGc::PostDispatch(PendingPostDispatchGc {
        generation,
        result: Some(result),
        owned_return_value,
        post_effect,
        on_load_returned,
        selected_native_fiber_wait,
        state: Some(PendingPostDispatchGcState::BeforeCollection {
            snapshot,
            x_extent,
            y_extent,
            allocation_pressure,
            heap_capacity_request,
            trace,
            start_info,
            phase,
        }),
    }));
}

#[inline(never)]
fn clear_consumed_gc_seat(seat: &mut GcRetrySeat) {
    let pending = seat[0]
        .as_ref()
        .and_then(PendingGc::post_dispatch)
        .expect("a resumed seat owns its GC purpose");
    assert!(
        pending.result.is_none()
            && pending.owned_return_value.is_none()
            && pending.state.is_none()
            && matches!(pending.post_effect, PostBeamSlotEffect::None),
        "only consumed GC state returns to empty scratch"
    );
    seat[0] = None;
}

// Original post-dispatch outcome custody; the GC phase and snapshot stay intact.
pub(crate) struct GcRetrySeatFlight {
    pending: Option<
        allocator_api2::boxed::Box<[Option<PendingGcFlight>; 1], dreamvm_alloc::OriginAllocator>,
    >,
}
#[allow(
    clippy::large_enum_variant,
    reason = "the preallocated original GC seat moves its purpose without another allocation"
)]
enum PendingGcFlight {
    PostDispatch(PendingPostDispatchGcFlight),
    SystemTask(PendingSystemTaskGc),
}
impl PendingGcFlight {
    fn post_dispatch(&self) -> Option<&PendingPostDispatchGcFlight> {
        match self {
            Self::PostDispatch(pending) => Some(pending),
            Self::SystemTask(_) => None,
        }
    }
}
pub(crate) struct PendingPostDispatchGcFlight {
    generation: dreamvm_process::DirectoryGeneration,
    result: Option<Result<(), dreamvm_interp::InterpErrorTransfer>>,
    owned_return_value: Option<OwnedTerm>,
    post_effect: PostBeamSlotEffectFlight,
    on_load_returned: bool,
    selected_native_fiber_wait: bool,
    state: Option<PendingPostDispatchGcState>,
}
pub(crate) struct GcRetrySeatForward {
    error: Option<(
        dreamvm_interp::InterpErrorForward,
        dreamvm_interp::InterpErrorInverse,
    )>,
    flight_box: Option<
        allocator_api2::boxed::Box<[Option<PendingGcFlight>; 1], dreamvm_alloc::OriginAllocator>,
    >,
}
pub(crate) struct GcRetrySeatInverse {
    original: GcRetrySeat,
    error: Option<dreamvm_interp::InterpErrorInverse>,
}
impl GcRetrySeatForward {
    pub(crate) fn prepare(
        original: &GcRetrySeat,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let error = match original[0]
            .as_ref()
            .and_then(PendingGc::post_dispatch)
            .and_then(|pending| pending.result.as_ref())
        {
            Some(Err(error)) => Some(error.prepare_owner_transfer_storage(scope, lease)?),
            _ => None,
        };
        let flight_box = if original[0].is_some() {
            Some(
                allocator_api2::boxed::Box::try_new_in([None], dreamvm_alloc::capture_allocator())
                    .map_err(|_| {
                        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation
                    })?,
            )
        } else {
            None
        };
        Ok(Self { error, flight_box })
    }
    pub(crate) fn withdraw(
        self,
        mut original: GcRetrySeat,
    ) -> (GcRetrySeatFlight, GcRetrySeatInverse) {
        let mut inverse = None;
        let pending_value = original[0].take().map(|pending| {
            let pending = match pending {
                PendingGc::PostDispatch(pending) => pending,
                PendingGc::SystemTask(pending) => return PendingGcFlight::SystemTask(pending),
            };
            let PendingPostDispatchGc {
                generation,
                result,
                owned_return_value,
                post_effect,
                on_load_returned,
                selected_native_fiber_wait,
                state,
            } = pending;
            let result = match (result, self.error) {
                (Some(Err(error)), Some((forward, original_inverse))) => {
                    inverse = Some(original_inverse);
                    Some(Err(error.into_prepared_owner_transfer(forward)))
                }
                (None, None) => None,
                (Some(Ok(())), None) => Some(Ok(())),
                _ => panic!("original GC outcome and admitted error custody must match"),
            };
            PendingGcFlight::PostDispatch(PendingPostDispatchGcFlight {
                generation,
                result,
                owned_return_value,
                post_effect: post_effect.into_owner_transfer(),
                on_load_returned,
                selected_native_fiber_wait,
                state,
            })
        });
        let pending = match (pending_value, self.flight_box) {
            (Some(value), Some(mut flight_box)) => {
                flight_box[0] = Some(value);
                Some(flight_box)
            }
            (None, None) => None,
            _ => panic!("original GC outcome and preadmitted flight storage must match"),
        };
        (
            GcRetrySeatFlight { pending },
            GcRetrySeatInverse {
                original,
                error: inverse,
            },
        )
    }
}
impl GcRetrySeatFlight {
    pub(crate) fn prepare_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<GcRetrySeatInverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        if values.capacity() != 1 {
            return Err(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation);
        }
        values.push(None);
        let original = match values.into_boxed_slice().try_into() {
            Ok(original) => original,
            Err(_) => panic!("one preadmitted GC outcome seat"),
        };
        let error = match self
            .pending
            .as_deref()
            .and_then(|[slot]| slot.as_ref())
            .and_then(PendingGcFlight::post_dispatch)
            .and_then(|pending| pending.result.as_ref())
        {
            Some(Err(error)) => Some(error.prepare_owner_restore_storage(scope, lease)?),
            _ => None,
        };
        Ok(GcRetrySeatInverse { original, error })
    }
    pub(crate) fn validate_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(Err(error)) = self
            .pending
            .as_deref()
            .and_then(|[slot]| slot.as_ref())
            .and_then(PendingGcFlight::post_dispatch)
            .and_then(|pending| pending.result.as_ref())
        {
            error.validate_owner_restore(scope, lease)?;
        }
        Ok(())
    }
    pub(crate) fn restore(self, storage: GcRetrySeatInverse) -> GcRetrySeat {
        let GcRetrySeatInverse {
            mut original,
            error,
        } = storage;
        assert!(original[0].is_none());
        let pending_value = self.pending.and_then(|mut flight_box| flight_box[0].take());
        original[0] = pending_value.map(|pending| {
            let pending = match pending {
                PendingGcFlight::PostDispatch(pending) => pending,
                PendingGcFlight::SystemTask(pending) => return PendingGc::SystemTask(pending),
            };
            let PendingPostDispatchGcFlight {
                generation,
                result,
                owned_return_value,
                post_effect,
                on_load_returned,
                selected_native_fiber_wait,
                state,
            } = pending;
            let result = match (result, error) {
                (Some(Err(error)), Some(inverse)) => {
                    Some(Err(error.into_prepared_owner_restore(inverse)))
                }
                (None, None) => None,
                (Some(Ok(())), None) => Some(Ok(())),
                _ => panic!("original GC outcome and restore custody must match"),
            };
            PendingGc::PostDispatch(PendingPostDispatchGc {
                generation,
                result,
                owned_return_value,
                post_effect: post_effect.restore(),
                on_load_returned,
                selected_native_fiber_wait,
                state,
            })
        });
        original
    }
}
pub(crate) enum PendingPostDispatchGcState {
    BeforeCollection {
        snapshot: RunningGcSnapshot,
        x_extent: usize,
        y_extent: usize,
        allocation_pressure: bool,
        heap_capacity_request: Option<dreamvm_term::YoungCapacityRequest>,
        trace: Option<crate::process_kernel::PendingSelectedGcTrace>,
        start_info: Option<dreamvm_process::inbox::ResidentGcTraceInfo>,
        phase: Option<PendingSelectedGcPhase>,
    },
}

pub(crate) struct RunningGcSnapshot {
    contiguous_young_before_gc: usize,
    young_limit: usize,
    /// Whether the process's off-heap binary payload has passed its virtual-heap
    /// limit. Read here so the `will_gc` prediction can mirror the later
    /// boundary decision without re-borrowing the process.
    binary_vheap_full: bool,
    cold_allocation_pressure: bool,
    /// Fragment words of the messages taken since the last collection (OTP
    /// `mbuf_sz`). Once they exceed the free block the process is due a
    /// collection, as OTP decides when a BIF returns.
    received_fragment_words: usize,
    gc_request: Option<dreamvm_process::GcRequest>,
    trace_flags: u32,
    max_heap_size: Option<usize>,

    max_heap_size_kill: bool,

    max_heap_size_error_logger: bool,

    max_heap_size_include_shared_binaries: bool,

    min_heap_size: usize,

    message_queue_data_off_heap: bool,
}

pub(crate) fn selected_gc_trace_info(
    heap: dreamvm_gc::ProcessHeapObservation,
    stack_words: usize,
    wordsize: usize,
) -> dreamvm_process::inbox::ResidentGcTraceInfo {
    // OTP erl_gc.c::erts_process_gc_info, preceded by erl_trace.c::trace_gc's
    // requested/reclaimed word count. Original placement separates installed
    // message fragments from contiguous direct words until actual collection.
    dreamvm_process::inbox::ResidentGcTraceInfo {
        values: [
            wordsize,
            heap.old_limit,
            heap.young_limit,
            heap.young_len - heap.young_contiguous_len,
            heap.young_survivor_len,
            stack_words,
            heap.old_len,
            heap.young_contiguous_len,
            heap.bin_vheap,
            heap.bin_vheap_size,
            heap.bin_old_vheap,
            heap.bin_old_vheap_size,
        ],
    }
}

#[cfg(test)]
#[test]
fn old_integer_trace_reclamation_uses_qualified_before_generations() {
    use core::convert::Infallible;
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut root = heap.with_term_scope(|scope| scope.nil());
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
        let big = builder.bigint((1_u128 << 80).into())?;
        builder.select_result(big)
    })
    .unwrap();
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |_| -> Result<dreamvm_term::AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut root)
    });
    for _ in 0..2 {
        heap.with_term_scope(|mut scope| {
            scope
                .collect_with_region_root_inventory(
                    &lease,
                    dreamvm_term::RegionSetCollectionKind::Minor,
                    |admission| {
                        admission.admit(root).unwrap();
                        let mut roots = dreamvm_gc::Rootset::with_capacity(1);
                        roots.push(&mut root);
                        Ok::<_, Infallible>((
                            roots,
                            dreamvm_gc::ProcessRegionPostCollection::none(),
                        ))
                    },
                )
                .unwrap()
        });
    }
    assert_eq!(
        heap.observation().old_len,
        3,
        "ordinary occupancy includes the old boxed integer"
    );
    let before = heap.with_term_scope(|scope| scope.gc_info_observation());
    assert_eq!(before.old_len, 3);
    let start = selected_gc_trace_info(before, 0, 0);
    let commit = heap.with_term_scope(|mut scope| {
        scope
            .collect_with_region_root_inventory(
                &lease,
                dreamvm_term::RegionSetCollectionKind::Full,
                |_| {
                    Ok::<_, Infallible>((
                        dreamvm_gc::Rootset::with_capacity(0),
                        dreamvm_gc::ProcessRegionPostCollection::none(),
                    ))
                },
            )
            .unwrap()
    });
    let after = heap.with_term_scope(|scope| scope.gc_info_observation());
    let reclaimed = commit.reclaimed_words;
    assert_eq!(reclaimed, 3);
    let end = selected_gc_trace_info(after, 0, reclaimed);
    assert_eq!(
        (start.values[6], end.values[0], end.values[6], end.values[7]),
        (3, 3, 0, 0)
    );
}

#[cfg(test)]
#[test]
fn discarded_fragment_trace_reclamation_includes_message_words() {
    use core::convert::Infallible;
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    let source = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
        let big = builder.bigint((1_u128 << 80).into())?;
        let pair = builder.tuple(&[big, big])?;
        builder.select_result(pair)
    })
    .unwrap();
    let (plan, owned) = source.prepare_incoming_message_copy(&[]).unwrap();
    assert!(owned.is_empty());
    let discarded = heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |_| -> Result<dreamvm_term::AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .with_incoming_message_allocation(Some(
                dreamvm_term::RegionSetIncomingMessageAllocation::new(0),
            ))
            .build()
            .unwrap()
    });
    drop(discarded);
    let before = heap.with_term_scope(|scope| scope.gc_info_observation());
    let start = selected_gc_trace_info(before, 0, 0);
    assert_eq!(
        (start.values[3], start.values[6], start.values[7]),
        (9, 0, 0)
    );
    let commit = heap.with_term_scope(|mut scope| {
        scope
            .collect_with_region_root_inventory(
                &lease,
                dreamvm_term::RegionSetCollectionKind::Full,
                |_| {
                    Ok::<_, Infallible>((
                        dreamvm_gc::Rootset::with_capacity(0),
                        dreamvm_gc::ProcessRegionPostCollection::none(),
                    ))
                },
            )
            .unwrap()
    });
    let after = heap.with_term_scope(|scope| scope.gc_info_observation());
    assert_eq!(commit.reclaimed_words, 9);
    assert_eq!((after.young_len, after.old_len), (0, 0));
}

/// Clears the selected collector's process-local allocation-pressure cap at
/// slot exit.
struct SlotAllocPressureGuard;

impl Drop for SlotAllocPressureGuard {
    fn drop(&mut self) {
        dreamvm_gc::clear_alloc_pressure_cap();
    }
}

impl Default for RunningGcSnapshot {
    fn default() -> Self {
        Self {
            contiguous_young_before_gc: 0,
            young_limit: usize::MAX,
            binary_vheap_full: false,
            cold_allocation_pressure: false,
            received_fragment_words: 0,
            gc_request: None,
            trace_flags: 0,

            max_heap_size: None,

            max_heap_size_kill: false,

            max_heap_size_error_logger: false,

            max_heap_size_include_shared_binaries: false,

            min_heap_size: dreamvm_gc::INITIAL_HEAP_SIZE,

            message_queue_data_off_heap: false,
        }
    }
}

#[cold]
#[inline(never)]
fn settle_restored_native_outcome(
    outcome: crate::process_kernel::NativeStepOutcome,
    pid: &DreamPid,
    incident: &mut Option<Box<crate::PendingSelectedSlotIncident>>,
) -> Option<Box<crate::process_kernel::NativeStepOutcome>> {
    match outcome {
        crate::process_kernel::NativeStepOutcome::ContinueBytecode => None,
        crate::process_kernel::NativeStepOutcome::FrameworkPanic { payload, displaced } => {
            // Both the generated lender and the original RunLease have ended.
            // Retire normal escape custody before seating the primary incident.
            if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced)))
            {
                crate::host_attachment::retire_panic_contained(secondary);
            }
            // The existing incident Drop contains an independent control
            // retirement panic before the original primary incident is seated.
            drop(incident.take());
            *incident = Some(Box::new(crate::PendingSelectedSlotIncident::new(
                pid.clone(),
                payload,
            )));
            None
        }
        crate::process_kernel::NativeStepOutcome::ProtocolFailure { displaced } => {
            // Original result custody retires only after the lender is restored.
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced)))
            {
                drop(incident.take());
                *incident = Some(Box::new(crate::PendingSelectedSlotIncident::new(
                    pid.clone(),
                    payload,
                )));
                return None;
            }
            Some(Box::new(
                crate::process_kernel::NativeStepOutcome::ProtocolFailure { displaced: None },
            ))
        }
        outcome => Some(Box::new(outcome)),
    }
}

#[cold]
#[inline(never)]
fn settle_cold_next_same_slot(
    kernel: &mut crate::process_kernel::ProcessKernel,
    query_environment: &std::sync::Arc<crate::Environment>,
    process_accounting: &dreamvm_alloc::AccountingContext,
    driven_ok: bool,
    cold: &mut ColdPostSlotEffects,
    same_slot_incident: &mut Option<Box<crate::PendingSelectedSlotIncident>>,
    same_slot_native_settlement: &mut Option<Box<crate::process_kernel::NativeStepOutcome>>,
) -> Box<SameSlotContinuation> {
    let mut continuation = Box::new(
        cold.next_same_slot
            .take()
            .expect("checked next_same_slot exists"),
    );
    if let Err(incident) = kernel.retire_marked_native_callers(&continuation.0) {
        same_slot_incident.get_or_insert_with(|| {
            Box::new(crate::PendingSelectedSlotIncident::new(
                continuation.0.clone(),
                incident,
            ))
        });
    }
    if let Some(request) = cold.native_step.take() {
        assert!(driven_ok);
        let scope = process_accounting.enter();
        let timing_on = dreamvm_bif_erlang::trace::system_monitor_long_schedule_on(
            &query_environment.vm_registries,
        );
        let started = timing_on.then(std::time::Instant::now);
        continuation.4 = request.slot_steps();
        let outcome = kernel
            .drive_native_local_call(
                &continuation.0,
                continuation.1,
                query_environment,
                request,
                &mut continuation.5,
            )
            .expect("a native boundary retains its exact selected resident");
        drop(scope);
        if let Some(started) = started {
            continuation.3 += started.elapsed();
        }
        *same_slot_native_settlement = settle_restored_native_outcome(
            outcome,
            &continuation.0,
            same_slot_incident,
        );
        return continuation;
    }
    if let Some((retirement, outcome, _slot_steps)) = cold.native_retirement.take() {
        assert!(driven_ok);
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retirement)))
        {
            same_slot_incident.get_or_insert_with(|| {
                Box::new(crate::PendingSelectedSlotIncident::new(
                    continuation.0.clone(),
                    incident,
                ))
            });
        }
        *same_slot_native_settlement = settle_restored_native_outcome(
            outcome,
            &continuation.0,
            same_slot_incident,
        );
        return continuation;
    }
    assert!(
        driven_ok,
        "the exact selected lease restores before source retirement"
    );
    let (_, retirement) = cold
        .nif_init_retirement
        .take()
        .expect("a restored cleanup stop retains one source receipt");
    // drive_selected_beam consumed restore_origin. No Store lease,
    // resident loan, heap projection or code guard remains here.
    if let Err(incident) = retirement.retire() {
        same_slot_incident.get_or_insert_with(|| {
            Box::new(crate::PendingSelectedSlotIncident::new(
                continuation.0.clone(),
                incident,
            ))
        });
    }
    continuation
}

#[cold]
#[inline(never)]
fn report_interpreter_fault(task: &Task, erl_pid: &DreamPid, other_err: InterpError) -> ! {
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

#[allow(clippy::large_enum_variant)]
enum DispatcherSlotOutcome {
    Interpreter(Result<dreamvm_interp::ProcessWord, ()>),
    Native(
        crate::SelectedNativeScopedRunResult,
        Option<std::time::Duration>,
        u32,
    ),
}

#[cfg(all(feature = "scoped-transaction-jit", feature = "test-observability"))]
std::thread_local! {
    static TRANSACTION_WORKSPACE_REFUSAL: std::cell::Cell<Option<(dreamvm_ir::InstructionSource, bool)>> = const { std::cell::Cell::new(None) };
}

/// Refuse one matching transaction's real lazy workspace admission.
#[cfg(all(feature = "scoped-transaction-jit", feature = "test-observability"))]
#[doc(hidden)]
pub fn with_native_transaction_workspace_refusal<R>(
    source: dreamvm_ir::InstructionSource,
    run: impl FnOnce() -> R,
) -> (R, bool) {
    struct Restore(Option<(dreamvm_ir::InstructionSource, bool)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TRANSACTION_WORKSPACE_REFUSAL.set(self.0);
        }
    }
    let _restore = Restore(TRANSACTION_WORKSPACE_REFUSAL.replace(Some((source, false))));
    let result = run();
    let refused = TRANSACTION_WORKSPACE_REFUSAL.get() == Some((source, true));
    (result, refused)
}

#[cfg(all(feature = "scoped-transaction-jit", feature = "test-observability"))]
fn refuse_transaction_workspace(request: &dreamvm_interp::NativeTransactionEntryRequest) -> bool {
    let Some((source, false)) = TRANSACTION_WORKSPACE_REFUSAL.get() else {
        return false;
    };
    if request.source() != Some(source) {
        return false;
    }
    TRANSACTION_WORKSPACE_REFUSAL.set(Some((source, true)));
    true
}

#[cfg(feature = "scoped-transaction-jit")]
#[allow(
    clippy::too_many_arguments,
    reason = "the current Dispatcher and its existing slot services stay borrowed separately"
)]
fn enter_transaction_offer_in_dispatcher(
    dispatcher: &mut Dispatcher<'_, '_, '_>,
    executor: &dyn crate::SelectedNativeExecutor,
    mut request: dreamvm_interp::NativeTransactionEntryRequest,
    parked_native_callers: &mut Vec<crate::NativeExternalCallerControl>,
    epoch: &AtomicU64,
    trace_generation: &AtomicU64,
    identity_runtime_owner: &dreamvm_term::VmIdentityRuntimeOwner,
    quiet_refill: &mut crate::selected_native_execution::NativeQuietRefill<'_>,
) -> Option<crate::SelectedNativeScopedRunResult> {
    let mut ran = false;
    loop {
        let entered = executor.enter_transaction_in_scope(
            crate::SelectedNativeRunScope::with_dispatcher(
                dispatcher,
                epoch,
                Some(identity_runtime_owner),
                parked_native_callers,
            )
            .with_trace_generation(trace_generation)
            .with_quiet_refill(quiet_refill),
            &request,
        );
        let Some(entered) = entered else {
            if let Some(fallback) = dispatcher.fallback_native_transaction_head(&request) {
                let entered = executor.enter_in_scope(
                    crate::SelectedNativeRunScope::with_dispatcher(
                        dispatcher,
                        epoch,
                        Some(identity_runtime_owner),
                        parked_native_callers,
                    )
                    .with_trace_generation(trace_generation)
                    .with_quiet_refill(quiet_refill),
                    fallback,
                );
                if entered.is_some() {
                    return entered;
                }
            }
            return ran.then(|| {
                crate::SelectedNativeScopedRunResult::new(
                    crate::SelectedNativeOutcome::Transaction(
                        crate::SelectedNativeTransactionOutcome::ContinueBytecode,
                    ),
                    None,
                )
            });
        };
        ran = true;
        let (outcome, retirement) = entered.into_parts();
        match (outcome, retirement) {
            (
                crate::SelectedNativeOutcome::Transaction(
                    crate::SelectedNativeTransactionOutcome::ContinueBytecode,
                ),
                None,
            ) => {
                if let Some(next) = dispatcher.take_native_transaction_entry_request() {
                    request = next;
                } else {
                    return Some(crate::SelectedNativeScopedRunResult::new(
                        crate::SelectedNativeOutcome::Transaction(
                            crate::SelectedNativeTransactionOutcome::ContinueBytecode,
                        ),
                        None,
                    ));
                }
            }
            (outcome, retirement) => {
                dispatcher.discard_native_transaction_entry_hint();
                return Some(crate::SelectedNativeScopedRunResult::new(
                    outcome, retirement,
                ));
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the existing slot driver lends its dispatcher, executor, original entry and independent quiet-budget owners without replacement parameter custody"
)]
fn run_dispatcher_with_native_term_entry(
    dispatcher: &mut Dispatcher<'_, '_, '_>,
    executor: Option<&dyn crate::SelectedNativeExecutor>,
    mut initial_request: Option<dreamvm_interp::NativeLocalCallEntryRequest>,
    parked_native_callers: &mut Vec<crate::NativeExternalCallerControl>,
    epoch: &AtomicU64,
    trace_generation: &AtomicU64,
    identity_runtime_owner: &dreamvm_term::VmIdentityRuntimeOwner,
    quiet_refill: &mut crate::selected_native_execution::NativeQuietRefill<'_>,
    slot_timing_on: bool,
    out_error: &mut Option<InterpError>,
) -> DispatcherSlotOutcome {
    let Some(executor) = executor else {
        return DispatcherSlotOutcome::Interpreter(dispatcher.run_in_place_into(out_error));
    };

    loop {
        let request = match initial_request.take() {
            Some(request) => request,
            None => match dispatcher.run_for_native_term_entry_into(out_error) {
                Ok(word) => return DispatcherSlotOutcome::Interpreter(Ok(word)),
                Err(()) => match out_error.take() {
                    Some(InterpError::NativeLocalCallEntryRequested(request)) => request,
                    #[cfg(feature = "scoped-transaction-jit")]
                    Some(InterpError::NativeTransactionEntryRequested(request)) => {
                        let native_started = slot_timing_on.then(std::time::Instant::now);
                        let entered = dispatcher.with_native_term_entry(|dispatcher| {
                            enter_transaction_offer_in_dispatcher(
                                dispatcher,
                                executor,
                                request,
                                parked_native_callers,
                                epoch,
                                trace_generation,
                                identity_runtime_owner,
                                quiet_refill,
                            )
                        });
                        if let Some(entered) = entered {
                            return DispatcherSlotOutcome::Native(
                                entered,
                                native_started.map(|start| start.elapsed()),
                                dispatcher.slot_steps(),
                            );
                        }
                        continue;
                    }
                    other => {
                        *out_error = other;
                        return DispatcherSlotOutcome::Interpreter(Err(()));
                    }
                },
            },
        };
        if request.is_return_resume()
            && !matches!(
                request.entry_mode(),
                dreamvm_interp::NativeLocalCallEntryMode::TermControl
                    | dreamvm_interp::NativeLocalCallEntryMode::Direct
            )
        {
            *out_error = Some(InterpError::NativeLocalCallEntryRequested(request));
            return DispatcherSlotOutcome::Interpreter(Err(()));
        }

        let native_started = slot_timing_on.then(std::time::Instant::now);
        let entered = dispatcher.with_native_term_entry(|dispatcher| {
            executor.enter_in_scope(
                crate::SelectedNativeRunScope::with_dispatcher(
                    dispatcher,
                    epoch,
                    Some(identity_runtime_owner),
                    parked_native_callers,
                )
                .with_trace_generation(trace_generation)
                .with_quiet_refill(quiet_refill),
                request,
            )
        });
        if let Some(entered) = entered {
            return DispatcherSlotOutcome::Native(
                entered,
                native_started.map(|start| start.elapsed()),
                dispatcher.slot_steps(),
            );
        }
        // The original dispatcher and owner remain installed on decline. Let
        // ordinary dispatch execute the target entry, including any new cold
        // request it naturally reaches.
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the dispatcher, slot workspace, lexical flags and VM owner keep independent lifetimes"
)]
fn run_dispatcher_with_lazy_native_term_workspace<'ctx>(
    dispatcher: &mut Dispatcher<'_, 'ctx, '_>,
    executor: Option<&dyn crate::SelectedNativeExecutor>,
    initial_request: Option<dreamvm_interp::NativeLocalCallEntryRequest>,
    parked_native_callers: &mut Vec<crate::NativeExternalCallerControl>,
    epoch: &AtomicU64,
    trace_generation: &AtomicU64,
    workspace_slot: &'ctx mut Option<Box<[dreamvm_term::PreparedLexicalSemanticWorkspace; 1]>>,
    read_used_this_lease: &'ctx mut bool,
    zero_charge_lexical_root_admissions: &'ctx mut usize,
    identity_runtime_owner: &dreamvm_term::VmIdentityRuntimeOwner,
    quiet_refill: &mut crate::selected_native_execution::NativeQuietRefill<'_>,
    slot_timing_on: bool,
    out_error: &mut Option<InterpError>,
) -> DispatcherSlotOutcome {
    let Some(executor) = executor else {
        return DispatcherSlotOutcome::Interpreter(dispatcher.run_in_place_into(out_error));
    };
    let request = match initial_request {
        Some(request) => request,
        None => match dispatcher.run_for_native_term_entry_into(out_error) {
            Ok(word) => return DispatcherSlotOutcome::Interpreter(Ok(word)),
            Err(()) => match out_error.take() {
                Some(InterpError::NativeLocalCallEntryRequested(request)) => request,
                #[cfg(feature = "scoped-transaction-jit")]
                Some(InterpError::NativeTransactionEntryRequested(request)) => {
                    let native_started = slot_timing_on.then(std::time::Instant::now);
                    #[cfg(feature = "test-observability")]
                    let refuse_workspace = refuse_transaction_workspace(&request);
                    #[cfg(not(feature = "test-observability"))]
                    let refuse_workspace = false;
                    let workspace = match if refuse_workspace {
                        Err(dreamvm_term::PreparedLexicalSemanticWorkspaceRejection::Allocation)
                    } else {
                        Task::try_prepare_lexical_semantic_workspace_slot(workspace_slot)
                    } {
                        Ok(workspace) => workspace,
                        Err(_) => {
                            let fallback = dispatcher.fallback_native_transaction_head(&request);
                            return run_dispatcher_with_native_term_entry(
                                dispatcher,
                                Some(executor),
                                fallback,
                                parked_native_callers,
                                epoch,
                                trace_generation,
                                identity_runtime_owner,
                                quiet_refill,
                                slot_timing_on,
                                out_error,
                            );
                        }
                    };
                    return dispatcher.with_native_term_entry_lexical(
                        workspace,
                        read_used_this_lease,
                        zero_charge_lexical_root_admissions,
                        |dispatcher| {
                            if let Some(entered) = enter_transaction_offer_in_dispatcher(
                                dispatcher,
                                executor,
                                request,
                                parked_native_callers,
                                epoch,
                                trace_generation,
                                identity_runtime_owner,
                                quiet_refill,
                            ) {
                                DispatcherSlotOutcome::Native(
                                    entered,
                                    native_started.map(|start| start.elapsed()),
                                    dispatcher.slot_steps(),
                                )
                            } else {
                                run_dispatcher_with_native_term_entry(
                                    dispatcher,
                                    Some(executor),
                                    None,
                                    parked_native_callers,
                                    epoch,
                                    trace_generation,
                                    identity_runtime_owner,
                                    quiet_refill,
                                    slot_timing_on,
                                    out_error,
                                )
                            }
                        },
                    );
                }
                other => {
                    *out_error = other;
                    return DispatcherSlotOutcome::Interpreter(Err(()));
                }
            },
        },
    };
    if request.is_return_resume()
        && !matches!(
            request.entry_mode(),
            dreamvm_interp::NativeLocalCallEntryMode::TermControl
                | dreamvm_interp::NativeLocalCallEntryMode::Direct
        )
    {
        *out_error = Some(InterpError::NativeLocalCallEntryRequested(request));
        return DispatcherSlotOutcome::Interpreter(Err(()));
    }

    if request.entry_mode() == dreamvm_interp::NativeLocalCallEntryMode::Direct {
        let native_started = slot_timing_on.then(std::time::Instant::now);
        let entered = dispatcher.with_native_term_entry(|dispatcher| {
            executor.enter_in_scope(
                crate::SelectedNativeRunScope::with_dispatcher(
                    dispatcher,
                    epoch,
                    Some(identity_runtime_owner),
                    parked_native_callers,
                )
                .with_trace_generation(trace_generation)
                .with_quiet_refill(quiet_refill),
                request,
            )
        });
        return match entered {
            Some(entered) => DispatcherSlotOutcome::Native(
                entered,
                native_started.map(|start| start.elapsed()),
                dispatcher.slot_steps(),
            ),
            None => run_dispatcher_with_native_term_entry(
                dispatcher,
                Some(executor),
                None,
                parked_native_callers,
                epoch,
                trace_generation,
                identity_runtime_owner,
                quiet_refill,
                slot_timing_on,
                out_error,
            ),
        };
    }

    let native_started = slot_timing_on.then(std::time::Instant::now);
    let workspace = match Task::try_prepare_lexical_semantic_workspace_slot(workspace_slot) {
        Ok(workspace) => workspace,
        Err(_) => {
            // Admission failed before native entry. Keep the dispatcher at the
            // callee and let ordinary bytecode handle this call.
            return run_dispatcher_with_native_term_entry(
                dispatcher,
                Some(executor),
                None,
                parked_native_callers,
                epoch,
                trace_generation,
                identity_runtime_owner,
                quiet_refill,
                slot_timing_on,
                out_error,
            );
        }
    };

    dispatcher.with_native_term_entry_lexical(
        workspace,
        read_used_this_lease,
        zero_charge_lexical_root_admissions,
        |dispatcher| {
            if let Some(entered) = executor.enter_in_scope(
                crate::SelectedNativeRunScope::with_dispatcher(
                    dispatcher,
                    epoch,
                    Some(identity_runtime_owner),
                    parked_native_callers,
                )
                .with_trace_generation(trace_generation)
                .with_quiet_refill(quiet_refill),
                request,
            ) {
                return DispatcherSlotOutcome::Native(
                    entered,
                    native_started.map(|start| start.elapsed()),
                    dispatcher.slot_steps(),
                );
            }
            // The Task workspace stays attached for the remainder of this
            // ordinary dispatcher turn, so later cold requests reuse the same
            // lease-local read allowance and lender.
            run_dispatcher_with_native_term_entry(
                dispatcher,
                Some(executor),
                None,
                parked_native_callers,
                epoch,
                trace_generation,
                identity_runtime_owner,
                quiet_refill,
                slot_timing_on,
                out_error,
            )
        },
    )
}

fn selected_native_step_from_outcome(
    task: &mut crate::task::Task,
    outcome: crate::SelectedNativeOutcome,
) -> crate::process_kernel::NativeStepOutcome {
    match outcome {
        crate::SelectedNativeOutcome::Yield(continuation) => {
            task.pending_native_execution = Some(continuation);
            crate::process_kernel::NativeStepOutcome::Yield
        }
        crate::SelectedNativeOutcome::ParkExternal(control) => {
            assert!(task.parked_native_callers.len() < task.parked_native_callers.capacity());
            task.parked_native_callers.push(control);
            crate::process_kernel::NativeStepOutcome::ContinueBytecode
        }
        crate::SelectedNativeOutcome::Pending(error) => {
            crate::process_kernel::NativeStepOutcome::Pending(error)
        }
        #[cfg(feature = "scoped-transaction-jit")]
        crate::SelectedNativeOutcome::Transaction(outcome) => outcome.into_step(),
        crate::SelectedNativeOutcome::FrameworkPanic { payload, displaced } => {
            crate::process_kernel::NativeStepOutcome::FrameworkPanic { payload, displaced }
        }
        crate::SelectedNativeOutcome::Return(request) => {
            match task.interp.install_native_term_return(request) {
                Ok(()) => crate::process_kernel::NativeStepOutcome::ContinueBytecode,
                Err(_request) => {
                    crate::process_kernel::NativeStepOutcome::ProtocolFailure { displaced: None }
                }
            }
        }
        crate::SelectedNativeOutcome::ContinueBytecode => {
            crate::process_kernel::NativeStepOutcome::ContinueBytecode
        }
        crate::SelectedNativeOutcome::ProtocolFailure { displaced } => {
            crate::process_kernel::NativeStepOutcome::ProtocolFailure { displaced }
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
    identity_runtime_owner: &'slot dreamvm_term::VmIdentityRuntimeOwner,
    env: &'slot Arc<crate::Environment>,
    native_resource_domain: &'slot dreamvm_resources::NativeResourceDomain,
    on_load_terminal_effects:
        &'slot std::collections::VecDeque<crate::task::OnLoadCoordinatorTerminalEffect>,
    slot_context_cache: &'slot mut crate::SlotContextCache,
    io: &'slot mut crate::io::SchedulerIo,
    code_service: &'slot dreamvm_interp::CodeServiceHandle,
    id: crate::SchedulerId,
    logical_slot_clock: &'slot mut u64,

    sched_profile_active: &'slot mut bool,

    pending_profile_events: &'slot mut crate::PendingSelectedSystemProfiles,
    #[cfg(feature = "test-observability")]
    gc_root_observation: &'slot mut crate::gc_root_observation::RunningProcessGcRootCounters,
    #[cfg(feature = "test-observability")]
    work_observation: &'slot mut crate::work_observation::SchedulerWorkCounters,
    #[cfg(feature = "test-observability")]
    authority_observation: &'slot mut crate::authority_observation::SchedulerAuthorityCounters,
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
    system_logger: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,

    message: dreamvm_process::ResidentStagedMessage,
}

/// Complete selected emulator report source sealed before owner close.
///
/// The exit reason is the only graph role. Every key and every other value is
/// a scalar known before the dying process gives up its resident authority.
struct SelectedEmulatorErrorReportEncode {
    source: DreamPid,
    group_leader: DreamPid,
    reason: OwnedTerm,
    distributed: bool,
    timestamp_us: i64,
}

impl Encode for SelectedEmulatorErrorReportEncode {
    fn owned_role_count(&self) -> usize {
        1
    }

    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        // Atom-key source work includes each key's bytes and visit. The
        // canonical builder seals comparison and ordering work before sorting:
        // inner: 3 * 13^2 + 13 + 4; metadata: 11 * 25^2 + 25 + 12.
        const INNER_MAP_BUDGET: CanonicalMapBuildBudget =
            CanonicalMapBuildBudget::new(2, 4, 524, 1_024);
        const METADATA_MAP_BUDGET: CanonicalMapBuildBudget =
            CanonicalMapBuildBudget::new(4, 16, 6_912, 4_096);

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
        context.tuple(&[log, error_value, format_list, args, metadata])
    }
}

/// proc_lib:crash_report/4 suppresses only exit normal, shutdown and
/// {shutdown, _}. Inspect at most the root and a tuple's first field; the
/// shutdown detail graph is never visited. Allocation/projection refusal keeps
/// the existing best-effort report policy without replacing the exception.
fn native_exit_requires_crash_report(reason: &OwnedTerm) -> Result<bool, ()> {
    use dreamvm_term::{
        OwnedTermBoundedVisitEvent as Event, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
        OwnedTermVisitCursorRejection,
    };

    struct ExitReasonTag {
        tuple_tag: bool,
    }
    impl OwnedTermBoundedVisitor for ExitReasonTag {
        type Error = bool;

        fn visit(&mut self, event: Event) -> Result<(), bool> {
            match event {
                Event::BeginTuple { arity: 2 } if !self.tuple_tag => {
                    self.tuple_tag = true;
                    Ok(())
                }
                Event::Atom(atom) => Err(if self.tuple_tag {
                    atom.as_str() != "shutdown"
                } else {
                    !matches!(atom.as_str(), "normal" | "shutdown")
                }),
                _ => Err(true),
            }
        }
    }

    let mut cursor = OwnedTermVisitCursor::new_for_diagnostic_observation(reason.clone());
    cursor.reserve_work_capacity(4).map_err(|_| ())?;
    match cursor.resume(&mut ExitReasonTag { tuple_tag: false }, 8) {
        Err(failure) => match failure.rejection {
            OwnedTermVisitCursorRejection::Visitor(required) => Ok(required),
            _ => Err(()),
        },
        Ok(_) => Err(()),
    }
}

/// Native homes have no proc_lib wrapper frame. Preserve its diagnostic
/// core from the actual dying dictionary and original exception instead.
struct SelectedNativeCrashReportEncode {
    source: DreamPid,
    group_leader: DreamPid,
    initial_call: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
    ancestors: OwnedTerm,
    class: ExceptionClass,
    reason: OwnedTerm,
    stacktrace: OwnedTerm,
    timestamp_us: i64,
    neighbours: Vec<native_crash_report::NeighbourInfo>,
}

impl Drop for SelectedNativeCrashReportEncode {
    fn drop(&mut self) {
        for value in [
            std::mem::replace(&mut self.ancestors, OwnedTerm::portable_nil()),
            std::mem::replace(&mut self.reason, OwnedTerm::portable_nil()),
            std::mem::replace(&mut self.stacktrace, OwnedTerm::portable_nil()),
        ] {
            if let Some(incident) = crate::process_kernel::retire_selected_send_values(value) {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        for neighbour in self.neighbours.drain(..) {
            if let Some(incident) = crate::process_kernel::retire_selected_send_values(neighbour) {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }
}

impl SelectedNativeCrashReportEncode {
    fn snapshot(
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        task: &mut Task,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        class: ExceptionClass,
        reason: OwnedTerm,
        stacktrace: OwnedTerm,
        timestamp_us: i64,
    ) -> Result<Self, ()> {
        let mut initial_call = None;
        let mut ancestors = OwnedTerm::portable_nil();
        let mut detach_retirement = None;
        let dictionary = task.interp.process_dictionary_for_home();
        let mut pairs = Vec::new();
        pairs.try_reserve_exact(dictionary.len()).map_err(|_| ())?;
        heap.visit_process_dictionary_pairs(dictionary, |_, key, value| {
            pairs.push((key, value));
            Ok::<_, core::convert::Infallible>(())
        })
        .map_err(|_| ())?;
        for (key, value) in pairs {
            let name = heap
                .with_term_ref(key, |term| {
                    let Some(index) = term.atom_registry_index() else {
                        return Ok(None);
                    };
                    let entry = dreamvm_term::atom_registry::resolve(index).ok_or(
                        dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed,
                    )?;
                    Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(Some(entry.name()))
                })
                .map_err(|_| ())?
                .map_err(|_| ())?;
            match name {
                Some("$initial_call") => {
                    initial_call = heap
                        .with_term_ref(value, |term| {
                            let Some(parsed) = term.with_tuple(|tuple| {
                                if tuple.arity() != 3 {
                                    return Ok(None);
                                }
                                let module = tuple.with_element(0, |term| term.as_atom())??;
                                let function = tuple.with_element(1, |term| term.as_atom())??;
                                let arity = tuple
                                    .with_element(2, |term| term.as_small())?
                                    .and_then(|arity| u32::try_from(arity).ok())
                                    .filter(|arity| *arity <= 255);
                                Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(
                                    module.zip(function).zip(arity).map(|((m, f), a)| (m, f, a)),
                                )
                            })?
                            else {
                                return Ok(None);
                            };
                            parsed
                        })
                        .map_err(|_| ())?
                        .map_err(|_| ())?;
                }
                Some("$ancestors") => {
                    let class = heap
                        .with_term_ref(value, |term| term.class())
                        .map_err(|_| ())?
                        .map_err(|_| ())?;
                    if matches!(
                        class,
                        dreamvm_term::LexicalTermClass::Nil
                            | dreamvm_term::LexicalTermClass::ListCell
                    ) {
                        let detached = heap.detach_owned_term(
                            active.native_term_lease(),
                            value,
                            &mut detach_retirement,
                        );
                        if let Some(cancellation) = detach_retirement.take() {
                            task.interp.retain_resident_code_mutation_retirement(
                                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(
                                    cancellation,
                                ),
                            );
                        }
                        ancestors = detached.result.map_err(|_| ())?;
                    }
                }
                _ => {}
            }
        }
        let process = active.process();
        Ok(Self {
            source: process.pid.clone(),
            group_leader: process
                .group_leader
                .clone()
                .unwrap_or_else(|| process.pid.clone()),
            initial_call,
            ancestors,
            class,
            reason,
            stacktrace,
            timestamp_us,
            neighbours: Vec::new(),
        })
    }
}

impl Encode for SelectedNativeCrashReportEncode {
    fn owned_role_count(&self) -> usize {
        3 + self
            .neighbours
            .iter()
            .map(|info| {
                info.values.len()
                    + 1
                    + usize::from(
                        info.dictionary[2]
                            .as_portable_atom()
                            .is_none_or(|atom| atom.as_str() != "undefined"),
                    )
                    + usize::from(info.initial_call.is_some())
            })
            .sum::<usize>()
    }

    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let source = context.pid(self.source.clone())?;
        let gl = context.pid(self.group_leader.clone())?;
        let ancestors = context.owned_role(self.ancestors.clone())?;
        let class = context.atom(erly_symbols::Atom::known(self.class.as_str()))?;
        let reason = context.owned_role(self.reason.clone())?;
        let stacktrace = context.owned_role(self.stacktrace.clone())?;
        let error_info = context.tuple(&[class, reason, stacktrace])?;
        let nil = context.nil()?;
        let mut info = nil;
        for (key, value) in [
            ("ancestors", ancestors),
            ("error_info", error_info),
            ("pid", source),
        ] {
            let key = context.atom(erly_symbols::Atom::known(key))?;
            let pair = context.tuple(&[key, value])?;
            info = context.cons(pair, info)?;
        }
        if let Some((module, function, arity)) = &self.initial_call {
            let module = context.atom(module.clone())?;
            let function = context.atom(function.clone())?;
            let mut arguments = nil;
            for index in (1..=*arity).rev() {
                let argument =
                    context.atom(erly_symbols::Atom::known(&format!("Argument__{index}")))?;
                arguments = context.cons(argument, arguments)?;
            }
            let initial = context.tuple(&[module, function, arguments])?;
            let key = context.atom(erly_symbols::Atom::known("initial_call"))?;
            let pair = context.tuple(&[key, initial])?;
            info = context.cons(pair, info)?;
        }
        let mut neighbours = nil;
        for neighbour in self.neighbours.iter().rev() {
            let mut fields = nil;
            for key in [
                "pid",
                "registered_name",
                "process_label",
                "initial_call",
                "current_function",
                "ancestors",
                "message_queue_len",
                "links",
                "trap_exit",
                "status",
                "heap_size",
                "stack_size",
                "reductions",
                "current_stacktrace",
            ]
            .into_iter()
            .rev()
            {
                let value = match key {
                    "pid" => context.pid(neighbour.pid.clone())?,
                    "process_label" => context.owned_role(neighbour.dictionary[0].clone())?,
                    "ancestors" => {
                        let value = &neighbour.dictionary[2];
                        if value
                            .as_portable_atom()
                            .is_some_and(|atom| atom.as_str() == "undefined")
                        {
                            nil
                        } else {
                            context.owned_role(value.clone())?
                        }
                    }
                    "initial_call" if neighbour.initial_call.is_some() => {
                        let initial = neighbour
                            .initial_call
                            .as_ref()
                            .expect("selected initial call");
                        let module = context.owned_role(initial.module.clone())?;
                        let function = context.owned_role(initial.function.clone())?;
                        let mut arguments = nil;
                        for index in (1..=initial.arity).rev() {
                            let argument = context
                                .atom(erly_symbols::Atom::known(&format!("Argument__{index}")))?;
                            arguments = context.cons(argument, arguments)?;
                        }
                        context.tuple(&[module, function, arguments])?
                    }
                    _ => {
                        let index = native_crash_report::INFO_KEYS
                            .iter()
                            .position(|candidate| *candidate == key)
                            .expect("fixed process-info field");
                        context.owned_role(neighbour.values[index].clone())?
                    }
                };
                let key = context.atom(erly_symbols::Atom::known(key))?;
                let pair = context.tuple(&[key, value])?;
                fields = context.cons(pair, fields)?;
            }
            let tag = context.atom(erly_symbols::Atom::known("neighbour"))?;
            let info = context.tuple(&[tag, fields])?;
            neighbours = context.cons(info, neighbours)?;
        }
        let reports = context.cons(neighbours, nil)?;
        let reports = context.cons(info, reports)?;
        let proc_lib = context.atom(erly_symbols::Atom::known("proc_lib"))?;
        let crash = context.atom(erly_symbols::Atom::known("crash"))?;
        let label = context.tuple(&[proc_lib, crash])?;
        let report = context.ordered_atom_map(&[
            (erly_symbols::Atom::known("label"), label),
            (erly_symbols::Atom::known("report"), reports),
        ])?;
        let otp = context.atom(erly_symbols::Atom::known("otp"))?;
        let sasl = context.atom(erly_symbols::Atom::known("sasl"))?;
        let domain = context.cons(sasl, nil)?;
        let domain = context.cons(otp, domain)?;
        let tag = context.atom(erly_symbols::Atom::known("error_report"))?;
        let report_type = context.atom(erly_symbols::Atom::known("crash_report"))?;
        let error_logger = context.ordered_atom_map(&[
            (erly_symbols::Atom::known("tag"), tag),
            (erly_symbols::Atom::known("type"), report_type),
        ])?;
        let time = context.signed(self.timestamp_us)?;
        let metadata = context.ordered_atom_map(&[
            (erly_symbols::Atom::known("domain"), domain),
            (erly_symbols::Atom::known("error_logger"), error_logger),
            (erly_symbols::Atom::known("gl"), gl),
            (erly_symbols::Atom::known("pid"), source),
            (erly_symbols::Atom::known("time"), time),
        ])?;
        let log = context.atom(erly_symbols::Atom::known("log"))?;
        let error = context.atom(erly_symbols::Atom::known("error"))?;
        context.tuple(&[log, error, report, metadata])
    }
}

impl PendingEmulatorErrorReport {
    /// Prepare the complete selected emulator message before the dying owner
    /// closes. Only its rootless destination and original staged payload
    /// survive into post-close settlement.
    fn prepare(
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        system_logger: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
        reason: OwnedTerm,
        distributed: bool,
        timestamp_us: i64,
    ) -> Result<Self, ()> {
        let process = active.process();
        let source = process.pid.clone();
        let group_leader = process
            .group_leader
            .clone()
            .unwrap_or_else(|| process.pid.clone());
        let recipe = match EncodeRecipe::try_from_owned(SelectedEmulatorErrorReportEncode {
            source,
            group_leader,
            reason,
            distributed,
            timestamp_us,
        }) {
            Ok(recipe) => recipe,
            Err(failure) => {
                if let Some(incident) =
                    crate::process_kernel::retire_selected_send_values(failure.source.reason)
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(());
            }
        };
        Self::from_recipe(active, system_logger, recipe)
    }

    fn from_recipe(
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        system_logger: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
        recipe: EncodeRecipe,
    ) -> Result<Self, ()> {
        let message = active.prepare_emulator_report_message(recipe)?;
        Ok(Self {
            system_logger,
            message,
        })
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "post-slot exception transfer retains its original report and result owners without another allocation"
)]
pub(crate) enum PostBeamSlotEffect {
    None,
    CallbackApply {
        pid: DreamPid,
        request: dreamvm_process::SelectedProcessApply,
    },
    ApplyResult {
        pid: DreamPid,

        result: OwnedTerm,
    },
    ApplyException {
        pid: DreamPid,
        class: ExceptionClass,

        reason: OwnedTerm,

        stacktrace: OwnedTerm,

        caught_reason: OwnedTerm,
        log_if_undelivered: bool,

        emulator_report: Option<PendingEmulatorErrorReport>,
    },
    Autoload {
        pid: DreamPid,
        module: AtomIndex,
    },

    FiberEvalStart {
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberEval,
    },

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
pub(crate) struct PendingActiveBeamCompletion(Box<PendingActiveBeamCompletionInner>);

pub(crate) struct PendingActiveBeamCompletionInner {
    pid: DreamPid,
    outcome: PendingActiveBeamOutcome,
    pub(crate) post_effect: PostBeamSlotEffect,
    pub(crate) native_crash_report: Option<native_crash_report::PendingNativeCrashReport>,
}

const _: () = assert!(core::mem::size_of::<Option<PendingActiveBeamCompletion>>() <= 96);
const _: () = assert!(core::mem::size_of::<Option<PendingActiveBeamCompletionFlight>>() <= 96);

impl std::ops::Deref for PendingActiveBeamCompletion {
    type Target = PendingActiveBeamCompletionInner;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for PendingActiveBeamCompletion {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

enum PendingActiveBeamOutcome {
    Returned(OwnedTerm),
    Uncaught(dreamvm_interp::OwnedUncaughtException),
}

impl PendingActiveBeamCompletion {
    #[cfg(test)]
    pub(crate) fn retain_unanswered_native_report_for_test(
        &mut self,
        wait: dreamvm_resources::ResidentIntrospectReplyWait,
    ) {
        let source = SelectedNativeCrashReportEncode {
            source: self.pid.clone(),
            group_leader: self.pid.clone(),
            initial_call: None,
            ancestors: OwnedTerm::portable_nil(),
            class: ExceptionClass::Error,
            reason: OwnedTerm::portable_nil(),
            stacktrace: OwnedTerm::portable_nil(),
            timestamp_us: 0,
            neighbours: Vec::new(),
        };
        let mut pending = native_crash_report::PendingNativeCrashReport::new(
            source,
            dreamvm_bif_erlang::vm_registries::SystemLoggerDestination::Disabled,
            Vec::new(),
        )
        .expect("test report admission");
        pending
            .neighbours
            .accept_query(self.pid.clone(), native_crash_report::Query::Info, wait);
        self.native_crash_report = Some(pending);
    }

    pub(crate) fn new(pid: DreamPid, result: OwnedTerm, post_effect: PostBeamSlotEffect) -> Self {
        Self(Box::new(PendingActiveBeamCompletionInner {
            pid,
            outcome: PendingActiveBeamOutcome::Returned(result),
            post_effect,
            native_crash_report: None,
        }))
    }

    fn uncaught(
        pid: DreamPid,
        exception: dreamvm_interp::OwnedUncaughtException,
        post_effect: PostBeamSlotEffect,
    ) -> Self {
        Self(Box::new(PendingActiveBeamCompletionInner {
            pid,
            outcome: PendingActiveBeamOutcome::Uncaught(exception),
            post_effect,
            native_crash_report: None,
        }))
    }

    pub(crate) fn port_signal_exit(pid: DreamPid, reason: OwnedTerm) -> Self {
        // An incoming port exit selects a terminal without exception unwind.
        // Its exact reason is owned; no interpreter stack was raised.
        Self::uncaught(
            pid,
            dreamvm_interp::OwnedUncaughtException::new(
                dreamvm_error::Class::Exit,
                dreamvm_error::ExceptionFlags::signal_exit(),
                reason,
                OwnedTerm::portable_nil(),
            ),
            PostBeamSlotEffect::None,
        )
    }

    pub(crate) fn preserves_transient_route(&self) -> bool {
        matches!(
            self.post_effect,
            PostBeamSlotEffect::ApplyResult { .. } | PostBeamSlotEffect::ApplyException { .. }
        )
    }

    fn into_parts(self) -> (DreamPid, PendingActiveBeamOutcome, PostBeamSlotEffect) {
        let PendingActiveBeamCompletionInner {
            pid,
            outcome,
            post_effect,
            ..
        } = *self.0;
        (pid, outcome, post_effect)
    }
}

// Exact stopped post-slot source custody; no effect is published in flight.
pub(crate) struct PendingEmulatorErrorReportFlight {
    system_logger: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
    message: dreamvm_process::ResidentStagedMessage,
}
impl PendingEmulatorErrorReport {
    pub(crate) fn into_owner_transfer(self) -> PendingEmulatorErrorReportFlight {
        let Self {
            system_logger,
            message,
        } = self;
        PendingEmulatorErrorReportFlight {
            system_logger,
            message,
        }
    }
}
impl PendingEmulatorErrorReportFlight {
    pub(crate) fn restore(self) -> PendingEmulatorErrorReport {
        let Self {
            system_logger,
            message,
        } = self;
        PendingEmulatorErrorReport {
            system_logger,
            message,
        }
    }
}
pub(crate) struct PendingActiveBeamCompletionFlight(Box<PendingActiveBeamCompletionFlightInner>);

pub(crate) struct PendingActiveBeamCompletionFlightInner {
    pid: DreamPid,
    outcome: PendingActiveBeamOutcome,
    post_effect: PostBeamSlotEffectFlight,
    native_crash_report: Option<native_crash_report::PendingNativeCrashReport>,
}

impl PendingActiveBeamCompletion {
    pub(crate) fn into_owner_transfer(self) -> PendingActiveBeamCompletionFlight {
        let PendingActiveBeamCompletionInner {
            pid,
            outcome,
            post_effect,
            native_crash_report,
        } = *self.0;
        let post_effect = post_effect.into_owner_transfer();
        PendingActiveBeamCompletionFlight(Box::new(PendingActiveBeamCompletionFlightInner {
            pid,
            outcome,
            post_effect,
            native_crash_report,
        }))
    }
}
impl PendingActiveBeamCompletionFlight {
    pub(crate) fn restore(self) -> PendingActiveBeamCompletion {
        let PendingActiveBeamCompletionFlightInner {
            pid,
            outcome,
            post_effect,
            native_crash_report,
        } = *self.0;
        let post_effect = post_effect.restore();
        PendingActiveBeamCompletion(Box::new(PendingActiveBeamCompletionInner {
            pid,
            outcome,
            post_effect,
            native_crash_report,
        }))
    }
}
#[allow(
    clippy::large_enum_variant,
    reason = "the flight preserves the original complete post-slot effect and staged report"
)]
pub(crate) enum PostBeamSlotEffectFlight {
    None,
    CallbackApply {
        pid: DreamPid,
        request: dreamvm_process::SelectedProcessApply,
    },
    ApplyResult {
        pid: DreamPid,
        result: OwnedTerm,
    },
    ApplyException {
        pid: DreamPid,
        class: ExceptionClass,
        reason: OwnedTerm,
        stacktrace: OwnedTerm,
        caught_reason: OwnedTerm,
        log_if_undelivered: bool,
        emulator_report: Option<PendingEmulatorErrorReportFlight>,
    },
    Autoload {
        pid: DreamPid,
        module: AtomIndex,
    },
    FiberEvalStart {
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberEval,
    },
    FiberResolverStart {
        fiber: DreamPid,
        request: crate::task::PreparedResidentFiberResolver,
    },
}
impl PostBeamSlotEffect {
    pub(crate) fn into_owner_transfer(self) -> PostBeamSlotEffectFlight {
        match self {
            Self::None => PostBeamSlotEffectFlight::None,
            Self::CallbackApply { pid, request } => {
                PostBeamSlotEffectFlight::CallbackApply { pid, request }
            }
            Self::ApplyResult { pid, result } => {
                PostBeamSlotEffectFlight::ApplyResult { pid, result }
            }
            Self::ApplyException {
                pid,
                class,
                reason,
                stacktrace,
                caught_reason,
                log_if_undelivered,
                emulator_report,
            } => {
                let emulator_report =
                    emulator_report.map(PendingEmulatorErrorReport::into_owner_transfer);
                PostBeamSlotEffectFlight::ApplyException {
                    pid,
                    class,
                    reason,
                    stacktrace,
                    caught_reason,
                    log_if_undelivered,
                    emulator_report,
                }
            }
            Self::Autoload { pid, module } => PostBeamSlotEffectFlight::Autoload { pid, module },
            Self::FiberEvalStart { fiber, request } => {
                PostBeamSlotEffectFlight::FiberEvalStart { fiber, request }
            }
            Self::FiberResolverStart { fiber, request } => {
                PostBeamSlotEffectFlight::FiberResolverStart { fiber, request }
            }
        }
    }
}
impl PostBeamSlotEffectFlight {
    pub(crate) fn restore(self) -> PostBeamSlotEffect {
        match self {
            Self::None => PostBeamSlotEffect::None,
            Self::CallbackApply { pid, request } => {
                PostBeamSlotEffect::CallbackApply { pid, request }
            }
            Self::ApplyResult { pid, result } => PostBeamSlotEffect::ApplyResult { pid, result },
            Self::ApplyException {
                pid,
                class,
                reason,
                stacktrace,
                caught_reason,
                log_if_undelivered,
                emulator_report,
            } => {
                let emulator_report =
                    emulator_report.map(PendingEmulatorErrorReportFlight::restore);
                PostBeamSlotEffect::ApplyException {
                    pid,
                    class,
                    reason,
                    stacktrace,
                    caught_reason,
                    log_if_undelivered,
                    emulator_report,
                }
            }
            Self::Autoload { pid, module } => PostBeamSlotEffect::Autoload { pid, module },
            Self::FiberEvalStart { fiber, request } => {
                PostBeamSlotEffect::FiberEvalStart { fiber, request }
            }
            Self::FiberResolverStart { fiber, request } => {
                PostBeamSlotEffect::FiberResolverStart { fiber, request }
            }
        }
    }
}
impl BeamSlotDriver<'_> {
    fn retain_schedule_out(
        &mut self,
        active: &crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        task: &Task,
        containment_selected: bool,
    ) -> bool {
        use dreamvm_trace::registry::SelectedScheduleTraceOperation as Operation;
        let exiting = active.has_selected_terminal() || containment_selected;
        let operation = if exiting {
            Operation::OutExiting
        } else {
            Operation::Out
        };
        if active.process().flags.effective_trace_flags() & operation.flag() == 0 {
            return false;
        }
        let mfa = if exiting {
            None
        } else {
            selected_schedule_mfa(&task.interp, task.module.as_ref())
                .map(|mfa| (mfa.module, mfa.function, mfa.arity))
        };
        self.pending_profile_events.push_capture(
            crate::process_kernel::PendingSelectedScheduleCapture {
                tracee: active.process().pid.clone(),
                resume_generation: None,
                operation,
                mfa,
                scheduler_id: self.id.get(),
            },
        );
        true
    }

    fn take_default_message_wakes(&mut self) -> Vec<dreamvm_interp::Wake> {
        Vec::new()
    }

    fn restore_default_message_wakes(&mut self, wakes: Vec<dreamvm_interp::Wake>) {
        assert!(
            wakes.is_empty(),
            "selected resident callbacks publish no raw message wake"
        );
    }

    fn take_default_signal_wakes(&mut self) -> Vec<DreamPid> {
        Vec::new()
    }

    fn restore_default_signal_wakes(&mut self, wakes: Vec<DreamPid>) {
        assert!(
            wakes.is_empty(),
            "selected resident callbacks publish no raw signal wake"
        );
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the stopped interpreter, exact owner, and terminal operands join in one transaction"
    )]
    fn select_active_uncaught_exception(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        task: &mut Task,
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
        let mut first_incident = first_incident;
        let mut caught_reason = caught_reason;
        if task
            .process_apply_parent
            .as_ref()
            .map(|parent| &parent[0])
            .is_some_and(|parent| parent.caught)
            && first_incident.is_none()
            && !flags.is_panic()
        {
            let retired = std::mem::replace(&mut caught_reason, OwnedTerm::portable_nil());
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retired)))
            {
                first_incident = Some(incident);
            }
        }
        if let Some(parent) = task
            .process_apply_parent
            .as_mut()
            .map(|parent| &mut parent[0])
            .filter(|parent| parent.caught && first_incident.is_none() && !flags.is_panic())
        {
            let class = erly_symbols::Atom::known(match class {
                ExceptionClass::Error => "error",
                ExceptionClass::Exit => "exit",
                ExceptionClass::Throw => "throw",
            });
            parent.result = Some(crate::task::ProcessApplySettlement::Returned(Err(
                dreamvm_node_substrate::ProcessApplyError::Exception {
                    class,
                    reason: value,
                    stacktrace,
                },
            )));
            active.process_mut().status = ProcessStatus::Waiting;
            *post_effect = PostBeamSlotEffect::ApplyResult {
                pid: pid.clone(),
                result: OwnedTerm::portable_nil(),
            };
            return;
        }
        let original_rust = task.original_rust_apply_parent().is_some();
        let log_if_undelivered = if original_rust && class == ExceptionClass::Exit {
            native_exit_requires_crash_report(&value).unwrap_or(false)
        } else {
            matches!(class, ExceptionClass::Error | ExceptionClass::Throw)
        };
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
        let native_crash_report = if original_rust && log_if_undelivered {
            let source = SelectedNativeCrashReportEncode::snapshot(
                active,
                task,
                heap_scope,
                class,
                value.clone(),
                stacktrace.clone(),
                timestamp_us,
            );
            source
                .and_then(|source| {
                    let mut links = Vec::new();
                    if let Some(rare) = active.process().rare_opt() {
                        links.try_reserve_exact(rare.links.len()).map_err(|_| ())?;
                        links.extend(
                            rare.links
                                .iter()
                                .filter(|pid| !rare.links_unlinking.contains_key(pid))
                                .cloned(),
                        );
                        links.sort();
                    }
                    native_crash_report::PendingNativeCrashReport::new(
                        source,
                        system_logger.clone(),
                        links,
                    )
                })
                .ok()
        } else {
            None
        };
        let emulator_report = if original_rust {
            None
        } else {
            PendingEmulatorErrorReport::prepare(
                active,
                system_logger,
                caught_reason.clone(),
                distributed,
                timestamp_us,
            )
            .ok()
        };
        *post_effect = PostBeamSlotEffect::ApplyException {
            pid: pid.clone(),
            class,
            reason: value.clone(),
            stacktrace: stacktrace.clone(),
            caught_reason: caught_reason.clone(),
            log_if_undelivered,
            emulator_report,
        };
        let mut completion = PendingActiveBeamCompletion::uncaught(
            pid.clone(),
            dreamvm_interp::OwnedUncaughtException::new(class, flags, value, stacktrace),
            std::mem::replace(post_effect, PostBeamSlotEffect::None),
        );
        completion.native_crash_report = native_crash_report;
        // Native owners must receive their ordinary exit notification. Their
        // exact dictionary and original attachment return before that hook;
        // the suspended apply continuation never receives this settlement.
        if let Some(parent) = task
            .process_apply_parent
            .as_mut()
            .map(|parent| &mut parent[0])
            .filter(|_| original_rust)
        {
            parent.result = Some(crate::task::ProcessApplySettlement::Terminal {
                force_immediate: false,
                containment_retirement: None,
                reason: caught_reason,
                completion,
                incident: first_incident,
            });
            active.process_mut().status = ProcessStatus::Waiting;
            *post_effect = PostBeamSlotEffect::ApplyResult {
                pid: pid.clone(),
                result: OwnedTerm::portable_nil(),
            };
            return;
        }
        active
            .exit(
                task,
                heap_scope,
                crate::process_kernel::ActiveSelectedExitReason::from_owned(caught_reason),
                completion,
            )
            .expect("active BEAM terminal prevalidation must match its exact lease");
        if let Some(incident) = first_incident {
            active.retain_active_terminal_contained_incident(task, incident);
        }
    }
}

#[inline(never)]
fn settle_running_pending_send<'scope>(
    active_kernel: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'scope>,
    task: &mut Task,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
    slot: &mut BeamSlotDriver<'_>,
    pending: crate::task::PendingResidentSend,
) -> PendingResidentMaterializationAttempt {
    let _attribution = ProcessSlotAttributionGuard::install(
        slot.async_bif_vm_state,
        &active_kernel.process().pid,
    );
    match active_kernel.settle_running_selected_send(
        task,
        heap_scope,
        &mut slot.io.port_table,
        pending,
    ) {
        crate::process_kernel::RunningResidentSendSettlement::PortHome(pending) => {
            PendingResidentMaterializationAttempt::PortHomePostlease(pending)
        }
        crate::process_kernel::RunningResidentSendSettlement::PrimitivePortConnect(pending) => {
            PendingResidentMaterializationAttempt::PrimitiveConnectPostlease(pending)
        }
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::BeamContinue,
        ) => {
            #[cfg(feature = "scoped-transaction-jit")]
            {
                PendingResidentMaterializationAttempt::BeamSendContinue
            }
            #[cfg(not(feature = "scoped-transaction-jit"))]
            {
                PendingResidentMaterializationAttempt::Installed
            }
        }
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::RuntimeDebuggerContinue,
        ) => PendingResidentMaterializationAttempt::Installed,
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::BeamYield,
        ) => PendingResidentMaterializationAttempt::BeamYield,
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::NativeFiber(outcome),
        ) => PendingResidentMaterializationAttempt::NativeFiber(outcome),
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::NativeRequestComplete { reference },
        ) => PendingResidentMaterializationAttempt::NativeRequestComplete(reference),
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
            PendingResidentMaterialization::InetControl(crate::task::consume_inet_control_box(
                pending,
            )),
        ),
        crate::process_kernel::RunningResidentSendSettlement::Installed(
            crate::task::PendingResidentSendOutcome::MailboxAwaitStarted,
        ) => PendingResidentMaterializationAttempt::MailboxAwaitStarted,
        crate::process_kernel::RunningResidentSendSettlement::Retry(
            pending @ crate::task::PendingResidentSend::ClassicDatagram(_),
        ) if matches!(&pending, crate::task::PendingResidentSend::ClassicDatagram(command) if command.request.is_none()) => {
            PendingResidentMaterializationAttempt::ClassicDatagramSendPostlease(pending)
        }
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

#[inline(never)]
fn settle_running_pending_nif_init<'scope>(
    active_kernel: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'scope>,
    task: &mut Task,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
    slot: &mut BeamSlotDriver<'_>,
    request: dreamvm_interp::ResidentNifInitRequest,
) -> PendingResidentMaterializationAttempt {
    match active_kernel.settle_running_resident_nif_init(
        task,
        heap_scope,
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
            allocation_retry,
        } => PendingResidentMaterializationAttempt::NifInitRetry {
            request,
            allocation_retry,
        },
        crate::process_kernel::RunningResidentNifInitSettlement::Send(pending) => {
            PendingResidentMaterializationAttempt::Retry(PendingResidentMaterialization::Send(
                pending,
            ))
        }
        crate::process_kernel::RunningResidentNifInitSettlement::Fatal(failure) => {
            PendingResidentMaterializationAttempt::Fatal(
                InterpError::ResidentNifInitSettlementFailed(failure),
            )
        }
    }
}

#[inline(never)]
fn settle_running_pending_stateless_bif<'scope>(
    active_kernel: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'scope>,
    task: &mut Task,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
    slot: &mut BeamSlotDriver<'_>,
    request: dreamvm_interp::ResidentStatelessBifRequest,
) -> PendingResidentMaterializationAttempt {
    let materialization = {
        let _attribution = ProcessSlotAttributionGuard::install(
            slot.async_bif_vm_state,
            &active_kernel.process().pid,
        );
        active_kernel.install_running_resident_stateless_bif(
            task,
            heap_scope,
            slot.env.as_ref(),
            &slot.env.bifs.bif_table,
            request,
        )
    };
    match materialization {
        RunningResidentMaterialization::Installed => {
            PendingResidentMaterializationAttempt::Installed
        }
        RunningResidentMaterialization::Retry(request) => {
            PendingResidentMaterializationAttempt::Retry(
                PendingResidentMaterialization::StatelessBif(request),
            )
        }
        RunningResidentMaterialization::Fatal(failure) => {
            PendingResidentMaterializationAttempt::Fatal(InterpError::StatelessBifDispatchFailed(
                failure,
            ))
        }
    }
}

// Classify only the selected simple installer family.
fn selected_simple_materialization_request(error: InterpError) -> PendingResidentMaterialization {
    match error {
        InterpError::OperandMaterializationRequested { request } => {
            PendingResidentMaterialization::Operand(request)
        }
        InterpError::ListDeconstructionRequested { request } => {
            PendingResidentMaterialization::ListDeconstruction(request)
        }
        InterpError::TupleElementProjectionRequested { request } => {
            PendingResidentMaterialization::TupleElement(request)
        }
        InterpError::UpdateRecordMaterializationRequested { request } => {
            PendingResidentMaterialization::UpdateRecord(request)
        }
        InterpError::PersistentTermSettlementRequested { request } => {
            PendingResidentMaterialization::PersistentTerm(request)
        }
        InterpError::EtsSettlementRequested { request } => {
            PendingResidentMaterialization::Ets(request)
        }
        InterpError::SelectValMaterializationRequested { request } => {
            PendingResidentMaterialization::SelectVal(request)
        }
        InterpError::PutRecordMaterializationRequested { request } => {
            PendingResidentMaterialization::PutRecord(request)
        }
        InterpError::ModuleInfoMaterializationRequested { request } => {
            PendingResidentMaterialization::ModuleInfo(request)
        }
        _ => unreachable!("only simple materialization requests enter this classifier"),
    }
}

#[inline(never)]
fn settle_running_non_send_materialization<'scope>(
    active_kernel: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'scope>,
    task: &mut Task,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
    slot: &mut BeamSlotDriver<'_>,
    pending: PendingResidentMaterialization,
) -> PendingResidentMaterializationAttempt {
    match pending {
        PendingResidentMaterialization::Operand(request) => {
            match active_kernel.install_running_operand_materialization(task, heap_scope, request) {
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
            match active_kernel.install_running_list_deconstruction(task, heap_scope, request) {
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
            match active_kernel.install_running_tuple_element_projection(task, heap_scope, request)
            {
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
            match active_kernel
                .install_running_update_record_materialization(task, heap_scope, request)
            {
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
            match active_kernel
                .install_running_persistent_term_settlement(task, heap_scope, request)
            {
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
            match active_kernel.install_running_ets_settlement(task, heap_scope, request) {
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
        PendingResidentMaterialization::NifInit(_) => {
            unreachable!("NIF initialization settles outside the general materialization frame")
        }
        PendingResidentMaterialization::SelectVal(request) => {
            match active_kernel
                .install_running_select_val_materialization(task, heap_scope, request)
            {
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
            match active_kernel
                .install_running_put_record_materialization(task, heap_scope, request)
            {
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
            match active_kernel
                .install_running_module_info_materialization(task, heap_scope, request)
            {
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
                heap_scope,
                slot.env.as_ref(),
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
        PendingResidentMaterialization::ProcessInfoProbe(mut pending) => {
            use crate::process_kernel::RunningSelectedProcessBifSettlement as Settlement;
            use dreamvm_interp::ResidentStatelessBifFailure as Failure;
            match active_kernel.settle_running_process_info_probe(
                task,
                heap_scope,
                &slot.env.bifs.process_bif_table,
                &mut pending,
            ) {
                Ok(None) => {
                    PendingResidentMaterializationAttempt::ProcessInfoProbePostlease(pending)
                }
                Ok(Some(Settlement::Continue)) => PendingResidentMaterializationAttempt::Installed,
                Ok(Some(Settlement::DirectProcessBifYield { .. })) => {
                    PendingResidentMaterializationAttempt::ProcessInfoProbeSignalYield
                }
                Ok(Some(Settlement::PostpublicationIncident(containment))) => {
                    PendingResidentMaterializationAttempt::SpawnPostpublication(containment)
                }
                Ok(Some(_)) => {
                    unreachable!("a probe has only the original direct or signaled terminal")
                }
                Err(
                    Failure::HolderAllocation
                    | Failure::DestinationReservation
                    | Failure::RootInventory,
                ) if pending.call.is_some() => PendingResidentMaterializationAttempt::Retry(
                    PendingResidentMaterialization::ProcessInfoProbe(pending),
                ),
                Err(failure) => PendingResidentMaterializationAttempt::ProcessInfoProbeFatal {
                    pending,
                    failure,
                },
            }
        }
        PendingResidentMaterialization::PortHome(pending) => {
            match active_kernel.settle_running_port_home(
                task,
                heap_scope,
                &mut slot.io.port_table,
                pending,
            ) {
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::PortHomePostlease(pending)
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
                    )
                }
                RunningResidentMaterialization::Installed => {
                    unreachable!("original Home source retires postlease")
                }
            }
        }
        PendingResidentMaterialization::ClassicDatagram(pending) => {
            match active_kernel.settle_running_classic_datagram(task, heap_scope, pending) {
                RunningResidentMaterialization::Retry(pending) if pending.published.is_some() => {
                    PendingResidentMaterializationAttempt::ClassicDatagramPostlease(pending)
                }
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::ClassicDatagram(pending),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
                    )
                }
                RunningResidentMaterialization::Installed => {
                    unreachable!("UDP publication retains its original latch until postlease")
                }
            }
        }
        PendingResidentMaterialization::PrimitivePortConnect(pending) => {
            match active_kernel.settle_running_primitive_port_connect(
                task,
                heap_scope,
                &mut slot.io.port_table,
                pending,
            ) {
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::PrimitiveConnectPostlease(pending)
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
                    )
                }
                RunningResidentMaterialization::Installed => {
                    unreachable!("original primitive token remains until postlease")
                }
            }
        }
        PendingResidentMaterialization::ClassicBirth(pending) => {
            match active_kernel.settle_running_classic_birth(
                task,
                heap_scope,
                &mut slot.io.port_table,
                pending,
            ) {
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::ClassicBirthPostlease(pending)
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
                    )
                }
                RunningResidentMaterialization::Installed => {
                    unreachable!("classic publication restores before source retirement")
                }
            }
        }
        PendingResidentMaterialization::NativeSpawn(pending) => {
            match active_kernel.settle_running_selected_native_spawn(task, heap_scope, pending) {
                Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::NativeSpawn(
                    pending,
                )) => PendingResidentMaterializationAttempt::NativeSpawnPostlease(pending),
                Err(failure) => PendingResidentMaterializationAttempt::Fatal(
                    InterpError::StatelessBifDispatchFailed(failure),
                ),
                _ => unreachable!("native spawn keeps original task until postlease"),
            }
        }
        PendingResidentMaterialization::LocalSpawn(pending) => {
            use crate::process_kernel::RunningSelectedProcessBifSettlement as Settlement;
            match active_kernel.settle_running_selected_remote_spawn(
                task,
                heap_scope,
                &mut slot.io.port_table,
                &slot.env.bifs.process_bif_table,
                pending,
            ) {
                Ok(Settlement::Continue) => PendingResidentMaterializationAttempt::Installed,
                Ok(Settlement::LocalSpawn(pending)) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::LocalSpawn(pending),
                    )
                }
                Ok(Settlement::PostpublicationIncident(containment)) => {
                    PendingResidentMaterializationAttempt::SpawnPostpublication(containment)
                }
                Ok(_) => unreachable!("remote birth completion retains only its exact purpose"),
                Err(failure) => PendingResidentMaterializationAttempt::Fatal(
                    InterpError::StatelessBifDispatchFailed(failure),
                ),
            }
        }
        PendingResidentMaterialization::RootlessTrace(pending) => {
            match active_kernel.settle_running_selected_rootless_trace(task, heap_scope, pending) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::RootlessTrace(pending),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::SchedulerOnline(pending) => {
            match active_kernel.publish_running_selected_scheduler_online(task, heap_scope, pending)
            {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::SchedulerOnline(pending),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
                    )
                }
            }
        }
        PendingResidentMaterialization::NameRegistry(pending) => {
            match active_kernel.publish_running_selected_name_registry(
                task,
                heap_scope,
                &slot.env.bifs.process_bif_table,
                &mut slot.io.port_table,
                pending,
            ) {
                RunningResidentMaterialization::Installed => {
                    PendingResidentMaterializationAttempt::Installed
                }
                RunningResidentMaterialization::Retry(pending) => {
                    PendingResidentMaterializationAttempt::Retry(
                        PendingResidentMaterialization::NameRegistry(pending),
                    )
                }
                RunningResidentMaterialization::Fatal(failure) => {
                    PendingResidentMaterializationAttempt::Fatal(
                        InterpError::StatelessBifDispatchFailed(failure),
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
        PendingResidentMaterialization::FailedNativeBuild(pending) => {
            task.pending_resident_materialization.set(Some(
                PendingResidentMaterialization::FailedNativeBuild(pending),
            ));
            PendingResidentMaterializationAttempt::Fatal(InterpError::SelectedSendFailed(
                dreamvm_interp::SelectedSendFailure::Detach,
            ))
        }
        PendingResidentMaterialization::FiberEval(pending) => {
            match active_kernel.prepare_running_selected_fiber_eval(task, heap_scope, pending) {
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
            match active_kernel.prepare_running_selected_fiber_resolver(task, heap_scope, pending) {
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
            match active_kernel.settle_running_selected_fiber_exit(task, heap_scope, pending) {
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
            match active_kernel.prepare_running_selected_fiber_timer(task, heap_scope, pending) {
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
        PendingResidentMaterialization::CallbackResume(future) => {
            match active_kernel.install_pending_direct_process_bif_trap(&task.pid, future) {
                Ok(()) => PendingResidentMaterializationAttempt::CallbackTrapInstalled,
                Err(future) => PendingResidentMaterializationAttempt::Retry(
                    PendingResidentMaterialization::CallbackResume(future),
                ),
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
            match active_kernel.drive_running_selected_inet_control(
                task,
                heap_scope,
                &slot.io.port_table,
                pending,
            ) {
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
            match active_kernel.settle_running_resident_receive_removal(task, heap_scope, pending) {
                RunningResidentMaterialization::Installed => {
                    let _ = active_kernel.complete_receive_removal_service();
                    let observation = heap_scope.observation();
                    if active_kernel
                        .process()
                        .is_gc_desired(&observation, task.interp.stack_words)
                    {
                        task.interp.bump_leave_reductions(5);
                    }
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
            match active_kernel.settle_running_writable_construction(task, heap_scope, request) {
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
            match active_kernel
                .install_running_writable_construction_exception(task, heap_scope, request)
            {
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
            match active_kernel.install_running_writable_initialization(task, heap_scope, request) {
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
        PendingResidentMaterialization::StatelessBif(_) => {
            unreachable!("stateless BIFs settle outside the general materialization frame")
        }
        PendingResidentMaterialization::DistSpawn(pending) => {
            match active_kernel.install_running_selected_dist_spawn(task, heap_scope, pending) {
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

impl Scheduler {
    fn settle_active_beam_completion(
        &mut self,
        completion: (Option<RunResult>, PostBeamSlotEffect),
    ) -> RunResult {
        let (result, post_effect) = completion;
        match post_effect {
            PostBeamSlotEffect::None => {}
            PostBeamSlotEffect::CallbackApply { .. } => {
                unreachable!("an owner-exit completion cannot retain a callback application start")
            }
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
                if !delivered
                    && log_if_undelivered
                    && let Some(report) = emulator_report
                {
                    self.emit_selected_uncaught_error_report(report);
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
        task: &mut Task,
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
        task: &mut Task,

        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        continuation: HibernateContinuation,
    ) -> RunResult {
        let pid = active.process().pid.clone();

        if let Some(prepared) = task.pending_hibernate_collection {
            assert_eq!(
                prepared, continuation,
                "hibernate retry retains its prepared continuation"
            );
        } else {
            task.interp.prepare_hibernate_collection(continuation);
        }
        if !active.fetch_running_inbox_for_vm_operation() {
            task.pending_hibernate_collection = Some(continuation);
            active.process_mut().status = ProcessStatus::Waiting;
            return RunResult::Waiting(pid);
        }
        // OTP erts_hibernate tests the message count returned by
        // erts_proc_sig_fetch, not the presence of control signals. Service
        // those signals while retaining the hibernate continuation.
        if !active.process().inbox.message_is_empty() {
            task.pending_hibernate_collection = None;
            task.hibernated_continuation = None;
            active.process_mut().status = ProcessStatus::Runnable;
            return RunResult::Yielded(pid);
        }

        let plan = RootCountPlan::hibernate(
            active.process(),
            &task.interp,
            continuation,
            task.parked_apply_task(),
        );

        let capacity =
            crate::root_inventory::hibernate_collection_capacity(&task.interp, continuation);
        let hibernate_reductions = {
            let commit = active
                .with_hibernate_root_inventory(task, continuation, plan, |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let commit = heap_scope
                        .collect_with_region_root_inventory_and_max_heap_semantics(
                            term_lease,
                            dreamvm_term::RegionSetCollectionKind::Hibernate,
                            dreamvm_gc::INITIAL_HEAP_SIZE,
                            capacity,
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots, post_collection) =
                                    inventory.into_process_region_collection_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                    roots,
                                    post_collection,
                                    None,
                                ))
                            },
                        );
                    drop(retained_zero_roots);
                    commit
                })
                .expect("an active interpreter task has no native execution owner");
            let commit = match commit {
                Ok(commit) => commit,
                Err(dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                    dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                ))
                | Err(dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                    crate::root_inventory::RootInventoryAdmissionError::Allocation,
                )) => {
                    task.pending_hibernate_collection = Some(continuation);
                    active.process_mut().status = ProcessStatus::Runnable;
                    return RunResult::Yielded(pid);
                }
                Err(failure) => panic!("the exact hibernate inventory must collect: {failure:?}"),
            };
            task.pending_hibernate_collection = None;
            if commit.retirement_incident {
                panic!("hibernate collection retired a contained destructor panic");
            }
            task.hibernated_continuation = Some(continuation);
            commit.hibernate_reduction_cost(capacity)
        };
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

    /// Retire selected owner resources without recoverable collection-capacity
    /// refusal after VM halt.
    ///
    /// No BEAM process will run after `HaltCalled`, so monitor DOWN publication
    /// is suppressed. The port table instead removes one exact owner at a time
    /// and hands each displaced owner to the normal service/data retirement
    /// tail after its execution lease ends and before physical resident removal.
    fn shutdown_close_owned_ports(
        &mut self,
        kernel: &mut crate::process_kernel::ProcessKernel,
        pid: &DreamPid,
    ) {
        let incident = shutdown_retire_ports(
            &mut self.io.port_table,
            &self.env.vm_registries,
            &kernel.services,
            Some(pid),
        );
        if let Some(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
        }
        self.env.migration_override.remove(pid);
        self.env.inet_monitor_registry.remove_watcher(pid);
        let normal = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
        dreamvm_bif_inet::close_owned_sockets_for_owner_with_owned_reason(
            &self.env.tcp_registry,
            &self.env.inet_monitor_registry,
            pid,
            &normal,
        );
        dreamvm_bif_inet::close_owned_udp_for_owner_with_owned_reason(
            &self.env.udp_registry,
            &self.env.inet_monitor_registry,
            pid,
            &normal,
        );
        self.env.prim_socket_registry.close_owned_by(pid);
    }

    /// Close VM-owned external sources after the halting execution lease ends.
    fn finish_halt_cleanup(
        &mut self,
        kernel: &mut crate::process_kernel::ProcessKernel,
        pid: &DreamPid,
        selected: &mut crate::process_kernel::SelectedResidentHalt,
    ) {
        if let Err(incident) = selected.cancel_adopted_classic_birth(&mut self.io.port_table) {
            selected.retain_preclose_panic(Err(incident));
        }
        if let Err(incident) =
            kernel.cancel_running_classic_birth_before_close(pid, &mut self.io.port_table)
        {
            selected.retain_preclose_panic(Err(incident));
        }
        self.shutdown_close_owned_ports(kernel, pid);
        if let Some(incident) = self.io.port_table.shutdown_retire_monitor_downs() {
            crate::host_attachment::retire_panic_contained(incident);
        }
        self.shutdown_retire_owned_ets_tables(pid);
        self.cleanup_owned_resources(pid);
    }

    /// Retire selected ETS tables without heir publication after global halt.
    fn shutdown_retire_owned_ets_tables(&self, pid: &DreamPid) {
        let incident = self
            .env
            .resident_ets_registry
            .shutdown_owner_without_heir(pid, drop);
        if let Some(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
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

    /// Build one exact pending-work overflow reason under the running owner.
    ///
    /// A failure installs the reusable resident `system_limit` exception and
    /// leaves ordinary interpreter unwind to terminate the process. No partial
    /// overflow tuple becomes externally visible.
    fn build_pending_work_overflow_reason(
        &mut self,
        active: &mut crate::process_kernel::ActiveBeamKernelResidentScope<'_>,
        task: &mut Task,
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
        task: &Task,
        resume_ip: usize,
    ) -> bool {
        // A receive without clauses resumes at its wait opcode. Its queued
        // messages cannot match, so only signals can interrupt that park.
        // Match the interpreter's receive-start classification against the
        // exact retained dispatch module, including cross-module receives.
        let module = task
            .interp
            .current_dispatch_module()
            .unwrap_or_else(|| task.module.module());
        let scans_mailbox = module.instructions[resume_ip..]
            .iter()
            .find(|instruction| {
                !matches!(
                    instruction,
                    dreamvm_ir::Instruction::Label { .. }
                        | dreamvm_ir::Instruction::Line { .. }
                        | dreamvm_ir::Instruction::DebugLine { .. }
                )
            })
            .is_some_and(|instruction| {
                matches!(instruction, dreamvm_ir::Instruction::LoopRec { .. })
            });
        let has_work = active
            .with_process(pid, |process| {
                (scans_mailbox && process.inbox.has_unscanned_message())
                    || process.has_pending_signals()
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
        self.io.schedule_timer_wake(timeout_ms);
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

    fn request_global_halt(&self, code: i32, kind: crate::environment::HaltKind) -> bool {
        self.env.request_global_halt(code, kind)
    }
}

/// Declare the safe collector's current running-process roots.
///
/// This reads typed fields and immutable exact-count contracts only. It does
/// not open native-owner authority or call a mutable continuation visitor. A GC
/// start trace can deliver a message to the collecting process between this
/// prediction and collection, so callers refresh the plan after such a runtime
/// mutation.
fn plan_running_gc_roots(
    process: &Process,
    task: &Task,
    x_root_extent: usize,
    y_gc_extent: usize,
) -> RootCountPlan {
    RootCountPlan::running(
        process,
        &task.interp,
        x_root_extent,
        y_gc_extent,
        task.parked_apply_task(),
    )
}

/// Restore the caller's exact VM installations after nested scheduler entry.
///
/// The snapshots retain existing handles and attribution identities only.
/// They contain no resident word or lease and stay on the calling thread.
struct VmGlobalGuard {
    _accounting: dreamvm_alloc::AccountingScopeGuard,
    trace_lifecycle: Arc<dreamvm_resources::trace_lifecycle::TraceLifecycleControl>,
    msacc_phase: Option<dreamvm_bif_erlang::msacc::HomePhaseScope>,
    cpu_guard: Option<dreamvm_resources::runtime_metrics::UserCpuScope>,
    vm: Option<Arc<dreamvm_bif_erlang::vm_registries::VmRegistries>>,
    clock: Option<Arc<dreamvm_timer::VirtualClock>>,
    vm_clock: Option<Arc<dreamvm_timer::VmClock>>,
    socket: Option<Arc<socket_delivery::SocketDeliveryRegistry>>,
    resource: Option<resource_registry::ResourceOwnerContextSnapshot>,
    inbox: Option<Arc<native_message_inbox::NativeMessageInbox>>,
    udp: Option<Arc<dreamvm_bif_inet::UdpRegistry>>,
    tcp: Option<Arc<dreamvm_bif_inet::TcpRegistry>>,
    monitor: Option<Arc<dreamvm_bif_inet::InetMonitorRegistry>>,
    prim_socket: Option<Arc<dreamvm_bif_inet::PrimSocketRegistry>>,
    callback: Option<dreamvm_node_substrate::NativeCallbackHandle>,
    blocking: Option<Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>>,
    async_context: Option<async_bif::AsyncBifContextSnapshot>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Drive one scheduler on the current thread with its VM context installed.
///
/// Create this context after moving the scheduler to its dedicated OS thread.
/// Keep it around synchronous scheduler turns and service callbacks. Dropping
/// it restores the thread's previous VM context. It cannot move to another
/// thread or outlive its exclusive scheduler borrow.
#[must_use = "the drive context must remain alive while driving its scheduler"]
pub struct SchedulerDriveContext<'drive> {
    scheduler: &'drive mut Scheduler,
    _vm_global_guard: VmGlobalGuard,
}

impl SchedulerDriveContext<'_> {
    /// Drain admitted host operations without driving their nominated residents.
    /// Ownership tests use this production phase before inspecting bounded work.
    #[cfg(any(test, feature = "test-observability"))]
    #[doc(hidden)]
    pub fn drain_host_ops_for_test(&mut self) {
        self.scheduler
            .kernel
            .claim_resident_home()
            .expect("the test drain retains the ordinary scheduler home");
        self.scheduler.drain_host_ops();
    }

    /// Run one ordinary scheduler turn under the installed VM context.
    ///
    /// # Panics
    ///
    /// Panics if the scheduler encounters an implementation invariant violation.
    pub fn run_one(&mut self) -> RunResult {
        let result = self.scheduler.run_one_slot(true);
        if matches!(&result, RunResult::NodeTerminated(_))
            || matches!(&result, RunResult::HaltRequested(_))
                && !self.scheduler.env.halt_cell.has_stop_action()
        {
            self.scheduler.begin_vm_shutdown();
        }
        result
    }

    /// Drive resident cleanup before the owning loop seals VM publication.
    ///
    /// The caller owns terminal outcomes and must call `begin_vm_shutdown`
    /// before returning a node termination or immediate halt to its owner.
    pub(crate) fn run_one_before_vm_close(&mut self) -> RunResult {
        self.scheduler.run_one_slot(true)
    }

    /// Borrow the same scheduler for service callbacks or shutdown work.
    pub fn scheduler_mut(&mut self) -> &mut Scheduler {
        self.scheduler
    }
}

impl std::ops::Deref for SchedulerDriveContext<'_> {
    type Target = Scheduler;

    fn deref(&self) -> &Self::Target {
        self.scheduler
    }
}

impl std::ops::DerefMut for SchedulerDriveContext<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.scheduler
    }
}

impl VmGlobalGuard {
    fn snapshot(
        accounting: &dreamvm_alloc::VmAccounting,
        trace_lifecycle: Arc<dreamvm_resources::trace_lifecycle::TraceLifecycleControl>,
    ) -> Self {
        let accounting_guard = accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        Self {
            _accounting: accounting_guard,
            trace_lifecycle,
            msacc_phase: None,
            cpu_guard: None,
            vm: dreamvm_bif_erlang::vm_registries::snapshot_current_vm(),
            clock: dreamvm_timer::snapshot_virtual_clock(),
            vm_clock: dreamvm_timer::snapshot_vm_clock(),
            socket: socket_delivery::current_registry(),
            resource: Some(resource_registry::snapshot_current_context()),
            inbox: native_message_inbox::current_inbox(),
            udp: dreamvm_bif_inet::snapshot_current_udp_registry(),
            tcp: dreamvm_bif_inet::snapshot_current_tcp_registry(),
            monitor: dreamvm_bif_inet::snapshot_current_monitor_registry(),
            prim_socket: dreamvm_bif_inet::snapshot_current_prim_socket_registry(),
            callback: dreamvm_node_substrate::current_native_callback_handle(),
            blocking: dreamvm_resources::blocking_pool::current(),
            async_context: Some(async_bif::snapshot_current_context()),
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for VmGlobalGuard {
    fn drop(&mut self) {
        self.trace_lifecycle.flush_wake_after_restore();
        drop(self.cpu_guard.take());
        drop(self.msacc_phase.take());
        dreamvm_bif_erlang::vm_registries::restore_current_vm(self.vm.take());
        dreamvm_timer::restore_vm_clock(self.vm_clock.take());
        match self.clock.take() {
            Some(clock) => dreamvm_timer::set_virtual_clock(clock),
            None => dreamvm_timer::clear_virtual_clock(),
        }
        match self.socket.take() {
            Some(registry) => socket_delivery::set_current_registry(registry),
            None => socket_delivery::clear_current_registry(),
        }
        match self.inbox.take() {
            Some(inbox) => native_message_inbox::set_current_inbox(inbox),
            None => native_message_inbox::clear_current_inbox(),
        }
        match self.udp.take() {
            Some(registry) => dreamvm_bif_inet::set_current_udp_registry(registry),
            None => dreamvm_bif_inet::clear_current_udp_registry(),
        }
        match self.tcp.take() {
            Some(registry) => dreamvm_bif_inet::set_current_tcp_registry(registry),
            None => dreamvm_bif_inet::clear_current_tcp_registry(),
        }
        match self.monitor.take() {
            Some(registry) => dreamvm_bif_inet::set_current_monitor_registry(registry),
            None => dreamvm_bif_inet::clear_current_monitor_registry(),
        }
        match self.prim_socket.take() {
            Some(registry) => dreamvm_bif_inet::set_current_prim_socket_registry(registry),
            None => dreamvm_bif_inet::clear_current_prim_socket_registry(),
        }
        match self.callback.take() {
            Some(handle) => dreamvm_node_substrate::set_current_native_callback_handle(handle),
            None => dreamvm_node_substrate::clear_current_native_callback_handle(),
        }
        match self.blocking.take() {
            Some(accounting) => dreamvm_resources::blocking_pool::set_current(accounting),
            None => dreamvm_resources::blocking_pool::clear_current(),
        }
        if let Some(context) = self.resource.take() {
            resource_registry::restore_current_context(context);
        }
        if let Some(context) = self.async_context.take() {
            async_bif::restore_current_context(context);
        }
    }
}

/// One unwind-safe process attribution around scheduler-owned work which runs
/// outside the interpreter dispatcher.
///
/// The ordinary dispatcher installs these two thread-local process identities
/// around `Dispatcher::run`. Resident stateless BIF settlement and yielding
/// continuation resumption execute outside that dispatcher boundary, but still
/// belong to the same withdrawn process slot. They may create owned resources
/// or admit bounded native traps. Keep both under the same attribution contract
/// without retaining either identity in the continuation.
struct ProcessSlotAttributionGuard<'slot> {
    async_bif_vm_state: &'slot async_bif::AsyncBifVmState,
}

impl<'slot> ProcessSlotAttributionGuard<'slot> {
    fn install(async_bif_vm_state: &'slot async_bif::AsyncBifVmState, pid: &DreamPid) -> Self {
        debug_assert!(
            async_bif::owning_pid_attribution().is_none(),
            "a resident continuation starts outside another attributed process slot"
        );
        async_bif::set_slot_pid_only_ref(async_bif_vm_state, pid);
        let guard = Self { async_bif_vm_state };
        resource_registry::set_current_process_ref(pid);
        guard
    }
}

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
    fn drain_selected_profile_events(&mut self) -> bool {
        use dreamvm_bif_erlang::vm_registries::SelectedSystemProfileTarget;

        loop {
            if self.pending_profile_events.completed_slot_is_front() {
                return true;
            }
            if let Some(request) = self.pending_profile_events.capture_front() {
                if !self.kernel.schedule_retry_is_live(
                    &request.tracee,
                    request.resume_generation,
                    request.operation,
                ) {
                    self.pending_profile_events.pop();
                    continue;
                }
                match request.capture(&self.env.vm_registries) {
                    Err(()) => return false,
                    Ok(None) => self.pending_profile_events.pop(),
                    Ok(Some(event)) => self.pending_profile_events.replace_capture_front(event),
                }
                continue;
            }
            if let Some(event) = self.pending_profile_events.schedule_front_mut() {
                if !self.kernel.schedule_retry_is_live(
                    &event.tracee,
                    event.resume_generation,
                    event.operation,
                ) {
                    self.pending_profile_events.pop();
                    continue;
                }
                let published = self
                    .kernel
                    .publish_schedule_trace(&mut self.io.port_table, event);
                let Ok((work, incident)) = published else {
                    return false;
                };
                self.env
                    .vm_registries
                    .runtime_metrics
                    .add_reductions(work as u64);
                self.kernel.finish_schedule_in_retry(event);
                self.pending_profile_events.pop();
                if let Err(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                continue;
            }
            if let Some(event) = self.pending_profile_events.gc_front_mut() {
                let Ok((work, incident)) =
                    self.kernel.publish_gc_trace(&mut self.io.port_table, event)
                else {
                    return false;
                };
                self.env
                    .vm_registries
                    .runtime_metrics
                    .add_reductions(work as u64);
                self.pending_profile_events.pop();
                if let Err(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                continue;
            }
            let port_edge = self.io.port_table.selected_port_profile_front();
            let port_first = match (self.pending_profile_events.front(), port_edge.as_ref()) {
                (None, None) => break,
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (Some(local), Some(port)) => port.sequence < local.sequence,
            };
            let port_event = port_first.then(|| {
                let edge = port_edge.expect("one selected port profile front was observed");
                dreamvm_bif_erlang::system_profile::SelectedProfileEvent {
                    kind: dreamvm_bif_erlang::system_profile::SelectedProfileKind::RunnablePort {
                        port: edge.port,
                        active: edge.active,
                    },
                    sequence: edge.sequence,
                    timestamp: edge.timestamp,
                }
            });
            let event = port_event
                .as_ref()
                .or_else(|| self.pending_profile_events.front())
                .expect("one selected profile front was observed");
            let sequence = event.sequence;
            if !self
                .env
                .vm_registries
                .selected_system_profile_may_deliver(sequence)
            {
                return false;
            }
            let Some(receiver) = event.receiver(&self.env.vm_registries) else {
                drop(port_event);
                if port_first {
                    self.io.port_table.selected_port_profile_pop();
                } else {
                    self.pending_profile_events.pop();
                }
                self.env
                    .vm_registries
                    .commit_selected_system_profile_delivery(sequence);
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
                    if self
                        .kernel
                        .publish_selected_system_message(&pid, plan)
                        .is_err()
                    {
                        return false;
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
                    let batch = match self
                        .io
                        .port_table
                        .prepare_selected_trace_port_batch(payloads)
                    {
                        Ok(batch) => batch,
                        Err(_) => return false,
                    };
                    batch.commit(&mut self.io.port_table);
                }
            }
            drop(port_event);
            if port_first {
                self.io.port_table.selected_port_profile_pop();
            } else {
                self.pending_profile_events.pop();
            }
            self.env
                .vm_registries
                .commit_selected_system_profile_delivery(sequence);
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
            trace_lifecycle_owner: _,
            native_resource_domain,
            _native_resource_scheduler: _,
            slot_context_cache,
            runtime_helper_pid: _,
            boot_parent_pid: _,
            shutdown_controller_pid: _,
            io,
            crashdump: _,
            code_service,
            code_operations: _,
            id,
            logical_slot_clock,

            sched_profile_active,

            pending_profile_events,
            #[cfg(debug_assertions)]
                wedge_detections: _,
            #[cfg(feature = "test-observability")]
            gc_root_observation,
            #[cfg(feature = "test-observability")]
            work_observation,
            #[cfg(feature = "test-observability")]
            authority_observation,
            async_bif_vm_state,
            pending_fiber_bootstraps,
            drive_ledger: _,
            _identity_runtime_owner,
            on_load_terminal_effects,
            process_capacity_notifies: _,
            process_capacity_notified_epoch: _,
        } = self;
        (
            kernel,
            BeamSlotDriver {
                identity_runtime_owner: _identity_runtime_owner,
                env,
                native_resource_domain,
                on_load_terminal_effects,
                slot_context_cache,
                io,
                code_service,
                id: *id,
                logical_slot_clock,

                sched_profile_active,

                pending_profile_events,
                #[cfg(feature = "test-observability")]
                gc_root_observation,
                #[cfg(feature = "test-observability")]
                work_observation,
                #[cfg(feature = "test-observability")]
                authority_observation,
                async_bif_vm_state,
                pending_fiber_bootstraps,
            },
        )
    }

    fn resolve_selected_system_logger_destination(
        &mut self,
        destination: dreamvm_bif_erlang::vm_registries::SystemLoggerDestination,
    ) -> Option<DreamPid> {
        let atom_table = &self.env.atom_table;
        let system_flags = &self.env.vm_registries.system_flags;
        self.kernel.with_resident_ops(|residents| {
            let registered_logger = |residents: &ResidentOps<'_, '_>| -> Option<DreamPid> {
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

    /// Publish one allocation-complete selected emulator report after physical
    /// owner close. Destination resolution is the only remaining observation;
    /// message construction and the exact reason role were sealed pre-close.
    fn emit_selected_uncaught_error_report(&mut self, report: PendingEmulatorErrorReport) {
        let PendingEmulatorErrorReport {
            system_logger,
            message,
        } = report;
        let message = match self.resolve_selected_system_logger_destination(system_logger) {
            Some(target) => match self
                .kernel
                .publish_emulator_report_message(&target, message)
            {
                Ok(()) => return,
                Err(message) => message,
            },
            None => message,
        };
        if let Some(incident) = crate::process_kernel::retire_selected_send_values(message) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    /// Compile portable ETF arguments into canonical owners for one direct
    /// selected entry. No process word or heap scope crosses this boundary.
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
        let atom_table = self.kernel.state().atom_table();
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

    /// Admit one startup entry with its registered boot group leader.
    ///
    /// The group leader and initial-call metadata are installed while the
    /// candidate is private, through the same preparation used by boot scripts.
    ///
    /// # Errors
    ///
    /// Returns [`DirectSpawnError`] before publication if entry admission fails.
    #[doc(hidden)]
    pub fn try_spawn_activated_boot_driver(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
    ) -> Result<DreamPid, DirectSpawnError> {
        let callable = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_current_module(module.module().module_name())
            .filter(|lease| std::ptr::eq(lease.module(), module.as_ref()));
        let entry_owner = callable.as_ref().map(|_| Arc::clone(&module));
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
        )?;
        reserved.prepare_boot_driver(preparation);
        if let Some(callable) = callable {
            reserved
                .task
                .interp
                .seed_callable_dispatch_module(
                    entry_owner.expect("the admitted callable retains its original module"),
                    callable,
                )
                .expect("fresh boot entry uses the exact admitted generation");
        }
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::BeforePublication,
            Some(reserved.process.pid()),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }
        reserved.publish(&mut self.kernel)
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
    ///
    /// # Panics
    ///
    /// Panics if a freshly reserved entry rejects its exact admitted callable
    /// generation, which violates the activated entry ownership invariant.
    pub fn try_spawn_activated_module(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> Result<DreamPid, DirectSpawnError> {
        let callable = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_current_module(module.module().module_name())
            .filter(|lease| std::ptr::eq(lease.module(), module.as_ref()));
        let entry_owner = callable.as_ref().map(|_| Arc::clone(&module));
        let scheduler_count = self.scheduler_count() as usize;
        let mut reserved = Self::reserve_direct_beam_process(
            &mut self.kernel,
            &self.env.migration_override,
            scheduler_count,
            module,
            entry,
            opts,
        )?;
        if let Some(callable) = callable {
            reserved
                .task
                .interp
                .seed_callable_dispatch_module(
                    entry_owner.expect("the admitted callable retains its original module"),
                    callable,
                )
                .expect("fresh entry uses the exact admitted generation");
        }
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
        candidate: Option<Arc<dreamvm_code_server::StagedModuleToken>>,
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
            reserved.task.interp.install_on_load_coordinator(
                target_module,
                candidate.expect("hook coordinator owns its original candidate"),
            );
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

    /// Admit one selected hidden fiber entry without constructing a legacy
    /// `Term` argument vector.
    ///
    /// The private process and placement seat are retained first. Its exact
    /// fresh heap scope then creates the interpreter nil bank and installs the
    /// one immediate deposit token into `X[0]`; only the complete Task and
    /// process publish together.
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
                .ok_or_else(|| DirectSpawnError::ForeignModule {
                    module: portable.module_name().clone(),
                })?;
        let entry_ip = portable
            .resolve_function(function.atom(), ARITY)
            .ok_or_else(|| DirectSpawnError::UndefinedFunction {
                module: module_name.clone(),
                function: function.clone(),
                arity: ARITY,
            })?;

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
            && crate::scheduler_set::home_index(
                &pid,
                kernel.state().identity_domain(),
                scheduler_count,
            ) != Some(home)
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
                ProcessImpl::new_selected_fiber_bootstrap_in_term_scope(pid.clone(), scope, token)
            })
            .map_err(|_| DirectSpawnError::SystemLimit)?
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        let mut interp = interp;
        interp.ip = entry_ip;
        Ok(ReservedBeamProcess {
            process,
            placement,
            argument_count: 1,
            task: dreamvm_alloc::with_current_category(
                dreamvm_alloc::AllocationCategory::Processes,
                || {
                    let accounting = kernel.process_accounting_context();
                    let _scope = accounting
                        .as_ref()
                        .map(dreamvm_alloc::AccountingContext::enter);
                    Task::new(pid, interp, module)
                },
            ),
        })
    }

    fn reserve_direct_beam_process<'placement>(
        kernel: &mut crate::ProcessKernel,
        placement_directory: &'placement dreamvm_resources::cross_sched::MigrationOverride,
        scheduler_count: usize,
        module: Arc<ActivatedExecutionModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> Result<ReservedBeamProcess<'placement>, DirectSpawnError> {
        use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as ImportFailure;

        if opts.scheduler_binding.is_some_and(|binding| {
            binding.get() > scheduler_count
                || binding.get() != kernel.state().resident_home().unwrap_or(0) + 1
        }) {
            return Err(DirectSpawnError::SystemLimit);
        }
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
                .ok_or_else(|| DirectSpawnError::ForeignModule {
                    module: portable.module_name().clone(),
                })?;
        let entry_ip = portable
            .resolve_function(function.atom(), arity)
            .ok_or_else(|| DirectSpawnError::UndefinedFunction {
                module: module_name.clone(),
                function: function.clone(),
                arity,
            })?;
        let initial_module = module_name.clone();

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
            && crate::scheduler_set::home_index(
                &pid,
                kernel.state().identity_domain(),
                scheduler_count,
            ) != Some(home)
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
                ProcessImpl::prepare_selected_spawn_in_term_scope(
                    pid.clone(),
                    &scope,
                    argument_count,
                )
            })
            .ok_or(DirectSpawnError::SystemLimit)?;
        let mut arguments = Some(args);
        if argument_count != 0 {
            let atom_table = kernel.state().atom_table();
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
                                | ImportFailure::RootScratchAllocationFailure
                                | ImportFailure::EncodeFenced,
                            ) => return Err(SelectedFreshChildImport::Retry),
                            Err(
                                ImportFailure::TermDomain(_)
                                | ImportFailure::OwnedTerm(_)
                                | ImportFailure::OutputArity { .. },
                            ) => return Err(SelectedFreshChildImport::Fatal),
                        };
                        installer
                            .install_import_batch()
                            .map_err(|_| SelectedFreshChildImport::Fatal)
                    })
                    .expect("a validated BEAM arity fits the reserved X bank")
            });
            match import {
                Ok(Ok(commit)) if !commit.retirement_incident => {}
                Ok(Ok(_commit)) => return Err(DirectSpawnError::SystemLimit),
                Ok(Err(SelectedFreshChildImport::Retry | SelectedFreshChildImport::Fatal))
                | Err(_) => return Err(DirectSpawnError::SystemLimit),
            }
        }
        // An admitted literal import can leave the guarded originals in place:
        // the private reservation already owns their source claims before this
        // local input carrier is retired.
        drop(arguments);
        process.prepare_beam_entry_initial_call(initial_module, function, arity);
        interp.ip = entry_ip;
        let task = dreamvm_alloc::with_current_category(
            dreamvm_alloc::AllocationCategory::Processes,
            || {
                let accounting = kernel.process_accounting_context();
                let _scope = accounting
                    .as_ref()
                    .map(dreamvm_alloc::AccountingContext::enter);
                Task::new(pid, interp, module)
            },
        );
        Ok(ReservedBeamProcess {
            process,
            placement,
            task,
            argument_count,
        })
    }

    /// Admit one private selected Fiber Eval child from canonical argument
    /// owners, then publish it only after every fallible import step completes.
    fn spawn_selected_fiber_eval_runner(
        &mut self,
        request: crate::task::PreparedResidentFiberEval,
    ) -> SelectedFiberEvalAdmission {
        match self.spawn_selected_fiber_eval_runner_after_join(request, (), |_, _, _, ()| {}) {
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

    /// Prepare one selected Fiber Eval child, then join its pre-reserved local
    /// result route before the owning scheduler can dispatch it.
    fn spawn_selected_fiber_eval_runner_after_join<P>(
        &mut self,
        request: crate::task::PreparedResidentFiberEval,
        payload: P,
        join: impl FnOnce(&mut crate::io::SchedulerIo, &DreamPid, &dreamvm_term::VmIdentityDomain, P),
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
        let (activated, entry_ip) = if let Some((module, entry_ip)) =
            self.env.native_entry(&module, &function, arity)
        {
            (module, entry_ip)
        } else {
            let module_idx = AtomIndex::pack(module.clone(), 0, 0);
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
            let Some(entry_ip) = module_owner.module().resolve_function(&function, arity) else {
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
            (module_owner, entry_ip)
        };
        if !activated.belongs_to_vm(self.kernel.state().identity_domain()) {
            drop(arguments);
            return SelectedFiberEvalJoinedAdmission::Fatal(payload);
        }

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
        // Host eval has no BEAM parent from which to inherit I/O routing.
        // Use the same canonical registered leader as direct boot admission,
        // before the private runner becomes visible. A missing I/O bootstrap
        // retains the ordinary self-leader behavior.
        let atom_table = self.kernel.state().atom_table();
        let resolve = |name: &str| {
            atom_table.intern(name).ok().and_then(|name| {
                match self.kernel.services.whereis_name(&name) {
                    Some(RegName::Pid(pid)) => Some(pid),
                    _ => None,
                }
            })
        };
        let group_leader = resolve("user").or_else(|| resolve("init"));
        process.prepare_boot_driver(None, group_leader);
        let pid = process.pid().clone();
        let placement = if let Some(home) = admission_home
            && crate::scheduler_set::home_index(
                &pid,
                self.kernel.state().identity_domain(),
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

        let mut interp = process
            .with_initial_term_scope(|scope| ProcessImpl::new_in_term_scope(pid.clone(), scope));
        let mut arguments = Some(arguments);
        if argument_count != 0 {
            let atom_table = self.kernel.state().atom_table();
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
                                | ImportFailure::RootScratchAllocationFailure
                                | ImportFailure::EncodeFenced,
                            ) => return Err(SelectedFreshChildImport::Retry),
                            Err(
                                ImportFailure::TermDomain(_)
                                | ImportFailure::OwnedTerm(_)
                                | ImportFailure::OutputArity { .. },
                            ) => return Err(SelectedFreshChildImport::Fatal),
                        };
                        installer
                            .install_import_batch()
                            .map_err(|_| SelectedFreshChildImport::Fatal)
                    })
                    .expect("a validated BEAM arity fits the resident X bank")
            });
            match import {
                Ok(Ok(commit)) if !commit.retirement_incident => {}
                Ok(Ok(_commit)) => {
                    return SelectedFiberEvalJoinedAdmission::Fatal(payload);
                }
                Ok(Err(SelectedFreshChildImport::Retry)) => {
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
                Ok(Err(SelectedFreshChildImport::Fatal)) | Err(_) => {
                    return SelectedFiberEvalJoinedAdmission::Fatal(payload);
                }
            }
        }
        interp.ip = entry_ip;
        let reserved = ReservedBeamProcess {
            process,
            placement,
            argument_count,
            task: dreamvm_alloc::with_current_category(
                dreamvm_alloc::AllocationCategory::Processes,
                || {
                    let accounting = Some(
                        self.env
                            .vm_registries
                            .memory_accounting
                            .context(dreamvm_alloc::AllocationCategory::Processes),
                    );
                    let _scope = accounting
                        .as_ref()
                        .map(dreamvm_alloc::AccountingContext::enter);
                    Task::new(pid, interp, activated)
                },
            ),
        };
        let publication = reserved.publish(&mut self.kernel);
        // The guarded importer borrowed these originals. The reservation
        // holds its own source claims through publication or rollback.
        drop(arguments);
        match publication {
            Ok(pid) => {
                // The child is queued on this same exclusively borrowed
                // scheduler. Its pre-reserved result route is installed before
                // this call returns or another local dispatch can run it.
                join(
                    &mut self.io,
                    &pid,
                    self.kernel.state().identity_domain(),
                    payload,
                );
                SelectedFiberEvalJoinedAdmission::Ready(pid)
            }
            Err(_error) => SelectedFiberEvalJoinedAdmission::Fatal(payload),
        }
    }

    /// Apply queued sibling ingress without dispatching a resident process.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_drain_scheduler_inbox(&mut self) -> bool {
        self.kernel
            .claim_resident_home()
            .expect("test resident operations run on the scheduler home thread");
        self.drain_scheduler_inbox()
    }

    /// Drain one resident Action frontier and one GeneralService pass.
    ///
    /// This is the no-bytecode owner-service boundary used by one ordinary
    /// scheduler slot, without its later dispatch or another immediate pass.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_drain_resident_actions_and_services(&mut self) {
        self.kernel
            .claim_resident_home()
            .expect("test resident operations run on the scheduler home thread");
        let _vm_global_guard = self.install_vm_globals();
        self.drain_resident_signal_wakeups();
        self.drain_pending_resident_services();
    }

    /// Apply one distribution FIFO front without dispatching a resident.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_drain_dist_inbox(&mut self) {
        self.kernel
            .claim_resident_home()
            .expect("test resident operations run on the scheduler home thread");
        let _vm_global_guard = self.install_vm_globals();
        self.drain_dist_inbox();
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
    ///   carry a `SpawnIntent`. A `Task` is created for each and enqueued.
    /// - **Wakeups**: PIDs of processes that received a message this slot. Each
    ///   `Waiting` process is woken by re-enqueueing it on the run queue.
    pub fn run_one(&mut self) -> RunResult {
        let result = self.run_one_slot(false);
        if matches!(&result, RunResult::NodeTerminated(_))
            || matches!(&result, RunResult::HaltRequested(_))
                && !self.env.halt_cell.has_stop_action()
        {
            self.begin_vm_shutdown();
        }
        result
    }

    /// Install this scheduler's VM context for a synchronous drive loop.
    ///
    /// Call this after moving the scheduler onto its dedicated OS thread. Keep
    /// the returned context through turns and callbacks, then drop it before
    /// driving another VM on that thread. Process attribution still clears at
    /// each slot boundary.
    pub fn drive_context(&mut self) -> SchedulerDriveContext<'_> {
        let guard = self.install_vm_globals();
        SchedulerDriveContext {
            scheduler: self,
            _vm_global_guard: guard,
        }
    }

    /// Install all VM-global thread-local registries and return a guard that
    /// restores the previous installations on drop.
    ///
    /// Called once by the outer scheduler loops (`run`, `run_entry`) so the
    /// per-slot `run_one_slot` does not pay the
    /// registry set/clear cycle on every process slot. The test path
    /// (`run_one`) installs its own guard internally.
    fn install_vm_globals(&self) -> VmGlobalGuard {
        let mut guard = VmGlobalGuard::snapshot(
            &self.env.vm_registries.memory_accounting,
            Arc::clone(&self.env.trace_lifecycle),
        );
        dreamvm_bif_erlang::set_current_vm(Arc::clone(&self.env.vm_registries));
        dreamvm_timer::set_vm_clock(Arc::clone(&self.env.vm_registries.clock));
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
        } else {
            dreamvm_timer::clear_virtual_clock();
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
                Arc::clone(&self.io.native_apply_token),
            ),
        );
        self.env.vm_registries.blocking_pool.install_cpu_observer(
            Arc::clone(&self.env.vm_registries.runtime_metrics),
            thread_user_cpu_us,
        );
        dreamvm_resources::blocking_pool::set_current(Arc::clone(
            &self.env.vm_registries.blocking_pool,
        ));
        async_bif::set_current_vm_state(Arc::clone(&self.async_bif_vm_state));
        guard.msacc_phase = Some(dreamvm_bif_erlang::msacc::HomePhaseScope::enter(
            &self.env.vm_registries,
            self.id.get(),
            dreamvm_bif_erlang::msacc::MsaccState::Other,
        ));
        guard.cpu_guard = Some(dreamvm_resources::runtime_metrics::UserCpuScope::enter(
            &self.env.vm_registries.runtime_metrics,
            thread_user_cpu_us,
        ));
        guard
    }

    fn finish_empty_run_queue(&mut self, process_dispatch_allowed: bool) -> Option<RunResult> {
        self.drain_spawn_intents();
        // A completed spawn-intent load can activate and front-enqueue its
        // child during this drain. In the ordinary dispatch path that means
        // the queue is no longer empty, so continue this `run_one` rather than
        // publishing a stale `Drained` snapshot to a runtime owner that may
        // park until a distant timer. An Immediate halt deliberately keeps
        // process dispatch disabled even when the drain seats a child.
        if process_dispatch_allowed
            && self
                .kernel
                .has_online_runnable_resident(self.online_scheduler_count())
        {
            return None;
        }
        // A capacity release can race the slot-entry recovery attempt. Re-read
        // the shared epoch before reporting an empty queue and consume that
        // retry opportunity now. An unchanged epoch retains the exact effect
        // for the lost-wake-safe capacity wait below.
        if self.has_runnable_on_load_terminal_effect() {
            self.drive_runnable_on_load_terminal_effect();
            return None;
        };

        {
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

        // A bounded Service pass may consume a control prefix and retain its
        // already accepted message suffix for another immediate pass. That is
        // runnable system work, even while no BEAM body is eligible. Redrive
        // its existing owner before an outer driver interprets ActionWait or
        // Drained as permission to park. Genuine refusal retains a future
        // retry deadline and therefore keeps its normal backoff.
        if self
            .kernel
            .residents
            .pending_service_earliest_deadline()
            .is_some_and(|deadline| deadline <= dreamvm_timer::now_ms())
        {
            return None;
        }
        if let Some(pid) = self.kernel.pending_resident_action_front() {
            return Some(RunResult::ResidentActionWait(pid));
        }
        self.kernel.finish_quiescence_fences();
        if self.native_resource_domain.has_pending_finalizers() {
            return None;
        }
        if self.kernel.has_pending_owner_transfer() {
            return Some(RunResult::Drained);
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

    fn drive_selected_name_trace_callback(&mut self, pid: &DreamPid) {
        if let Some(progress) = self.kernel.advance_selected_port_name(pid) {
            match progress {
                Ok(true) => self.nominate_selected_lexical_semantic_service(pid, 0),
                Ok(false) => {}
                Err(incident) => self.terminate_process_immediately_with_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                ),
            }
            return;
        }
        use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
        match self.kernel.retire_stale_selected_name_traces(pid) {
            Ok(true) => {
                self.nominate_selected_resident_service(pid, 0);
                return;
            }
            Ok(false) => {}
            Err(incident) => {
                self.terminate_process_immediately_with_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                );
                return;
            }
        }
        let Some(outcome) = self
            .kernel
            .advance_selected_name_trace(pid, &mut self.io.port_table)
        else {
            return;
        };
        match outcome {
            Err(incident) => self.terminate_process_immediately_with_incident(
                pid,
                ExitReason::SystemLimit,
                incident,
            ),
            Ok(Err(_)) => self.terminate_process(pid, ExitReason::SystemLimit),
            Ok(Ok(Progress::Pending { .. } | Progress::Complete { .. })) => {
                self.nominate_selected_resident_service(pid, 0)
            }
        }
    }

    /// Advance the retained event after its resident lease has been restored.
    fn drive_selected_call_trace_callback(&mut self, pid: &DreamPid) {
        use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
        let Some((context, scheduler_id)) = self.kernel.selected_tracer_runtime() else {
            return;
        };
        let mut event = match self
            .kernel
            .take_selected_call_trace_event(pid, scheduler_id)
        {
            Ok(Some(event)) => event,
            Ok(None) => return,
            Err((_, event)) => {
                if let Some(event) = event
                    && let Err(incident) = event.retire()
                {
                    self.terminate_process_immediately_with_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return;
                }
                self.terminate_process(pid, ExitReason::SystemLimit);
                return;
            }
        };
        let outcome = {
            let mut environment = crate::SchedulerResourceCallbackEnv::new(&mut self.kernel);
            event.advance(&context, &mut environment, 256)
        };
        let work = match &outcome {
            Ok(Ok(Progress::Pending { work } | Progress::Complete { work })) => *work,
            _ => 0,
        };
        let complete = !matches!(outcome, Ok(Ok(Progress::Pending { .. })));
        let restoration = self
            .kernel
            .restore_selected_call_trace_event(pid, event, complete, work);
        let failed = matches!(outcome, Ok(Err(_))) || restoration.is_err();
        let retired = match restoration {
            Ok(event) | Err((_, event)) => event,
        };
        let mut incident = outcome.err();
        if let Some(event) = retired
            && let Err(retirement) = event.retire()
        {
            if incident.is_none() {
                incident = Some(retirement);
            } else {
                crate::host_attachment::retire_panic_contained(retirement);
            }
        }
        if let Some(incident) = incident {
            self.terminate_process_immediately_with_incident(
                pid,
                ExitReason::SystemLimit,
                incident,
            );
        } else if failed {
            self.terminate_process(pid, ExitReason::SystemLimit);
        } else {
            self.nominate_selected_resident_service(pid, 0);
        }
    }

    /// Prepare or advance one exact send route with every resident lease restored.
    fn drive_selected_send_trace_callback(&mut self, pid: &DreamPid) {
        if self.kernel.cancel_unpublished_fiber_request_send(pid) {
            return;
        }
        let consumers = match self.kernel.selected_send_side_consumers(pid) {
            Ok(consumers) => consumers,
            Err(incident) => {
                self.terminate_process_immediately_with_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                );
                return;
            }
        };
        if consumers.channel_reply {
            match self.kernel.drive_selected_send_channel_reply(pid) {
                Ok(true) => {
                    self.nominate_selected_resident_service(pid, 0);
                    return;
                }
                Ok(false) => {}
                Err(incident) => {
                    self.terminate_process_immediately_with_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return;
                }
            }
        }
        if consumers.port_trace {
            match self
                .kernel
                .drive_selected_send_port_trace(pid, &mut self.io.port_table)
            {
                Ok(true) => {
                    self.nominate_selected_resident_service(pid, 0);
                    return;
                }
                Ok(false) => {}
                Err(incident) => {
                    self.terminate_process_immediately_with_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return;
                }
            }
        }
        if !consumers.custom_trace {
            return;
        }
        use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
        let Some((context, scheduler_id)) = self.kernel.selected_tracer_runtime() else {
            return;
        };
        let (index, callback, mut event) = match self
            .kernel
            .take_selected_send_trace_event(pid, scheduler_id)
        {
            Ok(Some(event)) => event,
            Ok(None) => return,
            Err((_, event)) => {
                if let Some(event) = event
                    && let Err(incident) = event.retire()
                {
                    self.terminate_process_immediately_with_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return;
                }
                self.terminate_process(pid, ExitReason::SystemLimit);
                return;
            }
        };
        let outcome = if callback {
            self.kernel.record_process_request_send_publication(pid);
            let mut environment = crate::SchedulerResourceCallbackEnv::new(&mut self.kernel);
            event.advance(&context, &mut environment, 256)
        } else {
            Ok(event.prepare(256))
        };
        let (complete, work, failed) = match &outcome {
            Ok(Ok(Progress::Pending { work })) => (false, *work, false),
            Ok(Ok(Progress::Complete { work })) => (true, *work, false),
            _ => (true, 0, true),
        };
        let restoration = self.kernel.restore_selected_send_trace_event(
            pid,
            event,
            crate::task::SelectedSendTraceEventDisposition {
                index,
                callback: callback || failed,
                complete,
                work,
            },
        );
        let failed = failed || restoration.is_err();
        let retired = match restoration {
            Ok(event) | Err((_, event)) => event,
        };
        let mut incident = outcome.err();
        if let Some(event) = retired
            && let Err(retirement) = event.retire()
        {
            if incident.is_none() {
                incident = Some(retirement);
            } else {
                crate::host_attachment::retire_panic_contained(retirement);
            }
        }
        if let Some(incident) = incident {
            self.terminate_process_immediately_with_incident(
                pid,
                ExitReason::SystemLimit,
                incident,
            );
        } else if failed {
            self.terminate_process(pid, ExitReason::SystemLimit);
        } else {
            self.nominate_selected_resident_service(pid, 0);
        }
    }

    fn run_one_slot(&mut self, outer_drive_loop: bool) -> RunResult {
        struct ResetHomePhaseOnExit;
        impl Drop for ResetHomePhaseOnExit {
            fn drop(&mut self) {
                dreamvm_bif_erlang::msacc::HomePhaseScope::set_current_phase(
                    dreamvm_bif_erlang::msacc::MsaccState::Other,
                );
            }
        }
        let _vm_global_guard = if !outer_drive_loop {
            Some(self.install_vm_globals())
        } else {
            None
        };
        let _reset_msacc_phase = ResetHomePhaseOnExit;
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        let result = self.run_one_slot_body(outer_drive_loop);
        self.env.trace_lifecycle.flush_wake_after_restore();
        result
    }

    fn run_one_slot_body(&mut self, outer_drive_loop: bool) -> RunResult {
        self.kernel
            .claim_resident_home()
            .expect("a scheduler run entry keeps its fixed Store home");

        // A refused correction leaves the original offset unchanged. Its due
        // owner remains eligible on the next scheduler turn. Batch host-clock
        // polling across 64 outer-loop fast slots so steady message turns skip
        // the RwLock read + clock_gettime syscall.
        if (!outer_drive_loop || (self.logical_slot_clock & 63) == 0)
            && !self.env.vm_registries.virtual_clock.is_enabled()
        {
            let _ = self.kernel.service_vm_clock_correction();
        }

        // A retry restored during this external scheduler call must cross a
        // real scheduling boundary before it is polled again. Retain only its
        // PID across inner stale-lane retries; the process owns the exact
        // future and the pending index owns its publication.
        let mut selected_trap_retry_exclusions = Vec::new();
        let mut same_slot: Option<Box<SameSlotContinuation>> = None;
        let mut same_slot_incident: Option<Box<crate::PendingSelectedSlotIncident>> = None;
        let mut same_slot_native_settlement: Option<Box<crate::process_kernel::NativeStepOutcome>> =
            None;
        #[cfg(feature = "scoped-transaction-jit")]
        let mut same_slot_completed_source = None;

        loop {
            if same_slot.is_none() {
                // Complete the already accepted slot's source-free system FIFO
                // and terminal custody before acknowledging lifecycle exclusion.
                // Ordinary arrivals and queued inheritance remain below the pause.
                if !self.drain_selected_profile_events() {
                    return RunResult::ProfileDeliveryWait;
                }
                if let Some(slot) = self.pending_profile_events.take_completed_slot() {
                    return self.finish_selected_system_slot(slot);
                }
                let head_trace_request = self.env.trace_lifecycle.request();
                if head_trace_request.is_none() && self.io.doorbell.has_pending() {
                    // Consume old prompts before checking their work sources.
                    // Doorbell-driven service can otherwise leave a stored
                    // permit that buys an empty turn at the next park. A new
                    // publication after these polls keeps its own prompt.
                    // Lifecycle exclusion has a separate wake and owner.
                    use futures_util::FutureExt;
                    let _ = self.io.port_table.data_notify().notified().now_or_never();
                    let _ = self.io.sched_inbox_notify.notified().now_or_never();
                    let _ = self.io.socket_delivery_notify.notified().now_or_never();
                    let _ = self.kernel.external_ingress_notify().notified().now_or_never();
                    let _ = self.io.dist_inbox_notify.notified().now_or_never();
                }
                if let Err(incident) = self
                    .kernel
                    .retire_stale_exclusive_trace_probe(head_trace_request.as_ref())
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.kernel.service_offline_owner_transfers(
                    head_trace_request.is_none() && !self.env.halt_cell.is_pending(),
                    &self.env.halt_cell,
                );
                // Once prior publication permits drain, pause before ordinary
                // arrival service as well as before opcodes. Queued inheritance
                // remains in its original seat until control releases this home.
                if let Some(request) = head_trace_request
                    && !request.needs_accepted_progress()
                {
                    let live_ports = self.port_table_mut().vm_port_count();
                    if let Some(owner) = &mut self.trace_lifecycle_owner {
                        let _ = owner.acknowledge(&request);
                    }
                    if let Some(owner) = &mut self.trace_lifecycle_owner {
                        match self.kernel.advance_exclusive_trace_process_visits(
                            owner,
                            &request,
                            32,
                            live_ports,
                            Some(&self.io.port_table),
                        ) {
                            Ok(Ok(_)) => {}
                            Ok(Err(incident)) => {
                                let _ = owner.fail_process_visit(&request);
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            Err(_) => {
                                let _ = owner.fail_process_visit(&request);
                            }
                        }
                    }
                    return RunResult::TraceLifecycleWait;
                }

                // Claim the notice before any external drain. A producer that
                // publishes after this exchange leaves the bit set for the
                // running process's quiet-boundary poll or the next slot.
                let external_work = self.io.doorbell.take();
                self.io.begin_trace_delivered_ingress_pass();

                if dreamvm_bif_erlang::trace::drain_selected_trace_session_retirements_on(
                    &self.env.vm_registries,
                    64,
                ) == 64
                {
                    // A full batch may leave queued finalizers. Keep the idle
                    // driver armed for another scheduler entry.
                    self.io.doorbell.ring();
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

                self.flush_busy_port_suspends();

                // Advance this worker's clock once per logical slot so reduction
                // accounting advances at slot granularity.
                // A plain increment on this scheduler's own thread; no atomics.
                self.logical_slot_clock = self.logical_slot_clock.wrapping_add(1);

                dreamvm_bif_erlang::msacc::HomePhaseScope::set_current_phase(
                    dreamvm_bif_erlang::msacc::MsaccState::Aux,
                );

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

                    if let Some(completion) = self.drain_pending_selected_owner_exits() {
                        if external_work {
                            self.io.doorbell.ring();
                        }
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
                        self.kernel.has_pending_selected_timer_delivery()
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

                    self.stage_selected_inet_control_quiescence();

                    self.begin_selected_inet_control_delivery_barrier();
                    self.deliver_async_io_messages();

                    self.finish_selected_inet_control_delivery_barrier();

                    self.settle_selected_inet_control_quiescence();
                    // Serve purge live-frame scans for tasks parked in a trapping BIF before
                    // polling trap completions. Forced and busy-target introspection
                    // retains its ordered target Service.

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

                    self.resume_completed_traps(&mut selected_trap_retry_exclusions);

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
                    // The shared notice turns on the feature drains when an
                    // off-thread producer actually publishes. A one-shot call
                    // and an empty run queue still drain unconditionally.
                    let drive_native_services = !outer_drive_loop
                        || self.kernel.runnable_resident_count() == 0
                        || external_work
                        || self.selected_native_continuation_pending();
                    if drive_native_services {
                        // Module preparation is off-thread. Apply its typed
                        // completions before dequeue so staging, hooks,
                        // publication, and wakeups remain scheduler-owned. The
                        // empty-channel Acquire load shares this active-work
                        // throttle with the other feature-specific drains.
                        self.drain_autoload_preparations();
                        self.drain_dist_inbox();
                        // A retained host send precedes later HostOps. Finish
                        // its local phases before selecting that FIFO head.
                        let host_pending = self.kernel.selected_rust_host_operation_pending();
                        if host_pending {
                            self.drive_rust_hosts();
                        }
                        let host_retry =
                            host_pending && self.kernel.selected_rust_host_operation_pending();
                        self.drain_host_ops();
                        if !host_retry {
                            let host_cutoff = self.kernel.selected_rust_host_operation_pending();
                            self.drive_rust_hosts();
                            if host_cutoff && !self.kernel.selected_rust_host_operation_pending() {
                                // Completing the original host operation can
                                // expose a distinct deferred relationship head.
                                self.drain_host_ops();
                                self.drive_rust_hosts();
                            }
                        }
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
                        self.resume_completed_traps(&mut selected_trap_retry_exclusions);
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
                    let drive_file_devices = drive_native_services
                        || self.kernel.pending_resident_action_len() != 0
                        || self.kernel.pending_resident_service_len() != 0;
                    self.drain_resident_signal_wakeups();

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

                    // File devices are taskless residents. Their accepted
                    // arrivals become mailbox messages during the Service
                    // drain above, so the device consumer must run afterward.
                    if drive_file_devices {
                        self.drive_file_devices();
                    }

                    if !self.io.has_active_trace_delivered_participants()
                        || !self.kernel.trace_delivered_source_prefix_pending()
                    {
                        self.io.finish_trace_delivered_ingress_pass();
                    }

                    // Each cross-home lane takes a bounded FIFO prefix. Keep
                    // a remaining suffix visible to the next quiet poll and
                    // ordinary slot even when its producers have gone idle.
                    if (external_work || drive_native_services)
                        && (self.io.has_queued_external_work() || self.has_queued_host_work())
                    {
                        self.io.doorbell.ring();
                    }

                    // Store dequeue validates the lane token, resident generation,
                    // and active BEAM execution together. A stale token is therefore
                    // rejected at the authority boundary instead of becoming a
                    // separate ghost-pid recovery path.
                    dreamvm_bif_erlang::msacc::HomePhaseScope::set_current_phase(
                        dreamvm_bif_erlang::msacc::MsaccState::Other,
                    );
                    if let Some(reason) = self.io.pending_node_termination.take() {
                        return RunResult::NodeTerminated(reason);
                    }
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

            if dispatch_halted && same_slot.is_none() {
                // Every original table retires its own actual Live seats,
                // including homes without a local process. Sealed ordinary
                // ingress and connected-owner snapshots are not halt authority.
                if let Some(incident) = shutdown_retire_ports(
                    &mut self.io.port_table,
                    &self.env.vm_registries,
                    &self.kernel.services,
                    None,
                ) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if let Some(result) = self.finish_empty_run_queue(false) {
                    return result;
                }
                continue;
            }

            let trace_lifecycle_request = same_slot
                .is_none()
                .then(|| self.env.trace_lifecycle.request())
                .flatten();
            if let Some(request) = &trace_lifecycle_request
                && !request.needs_accepted_progress()
            {
                if let Some(owner) = &mut self.trace_lifecycle_owner {
                    let _ = owner.acknowledge(request);
                }
                return RunResult::TraceLifecycleWait;
            }
            let trace_lifecycle_progress = trace_lifecycle_request.is_some();
            let process_accounting = self
                .env
                .vm_registries
                .memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Processes);
            let (kernel, slot) = self.split_beam_slot_driver();

            let selected_fitting_send_retirement = std::cell::RefCell::new(None);
            let cold_effects: std::cell::RefCell<Option<Box<ColdPostSlotEffects>>> =
                std::cell::RefCell::new(None);
            let selected_schedule_out_retained = std::cell::Cell::new(false);
            let selected_gc_start_trace = std::cell::Cell::new(false);
            let selected_turn_completion = std::cell::Cell::new(crate::BeamTurnCompletion::Service);
            let query_environment = slot.env;
            let resuming_slot = same_slot.take();
            #[cfg(feature = "scoped-transaction-jit")]
            let restored_completed_source = same_slot_completed_source.take();
            #[cfg(feature = "scoped-transaction-jit")]
            let retiring_completed_source = std::cell::Cell::new(None);
            let mut native_settlement = same_slot_native_settlement.take().map(|b| *b);
            let resuming_incident = same_slot_incident.is_some();
            let restore_origin = std::cell::Cell::new(false);
            let identity_runtime_owner = slot.identity_runtime_owner;
            let slot = std::cell::RefCell::new(slot);
            let halt_cleanup =
                |kernel: &mut crate::process_kernel::ProcessKernel,
                 pid: &DreamPid,
                 selected: &mut crate::process_kernel::SelectedResidentHalt| {
                    slot.borrow_mut().finish_halt_cleanup(kernel, pid, selected);
                };
            let run_slice = |scope: crate::process_kernel::ActiveBeamKernelScope<'_>| {
                let mut slot_guard = slot.borrow_mut();
                let slot = &mut *slot_guard;
                let (task, mut heap_scope, mut active_kernel, gc_scratch) = scope.into_parts();

                // Timer expiry can publish Store membership directly without
                // a mailbox wakeup. Consume its continuation under this exact
                // resident lease before any opcode can re-arm the receive.
                // The saved execution module remains the one that parked.
                if let Some(timeout_ip) = active_kernel.process_mut().receive_timed_out.take() {
                    task.interp.ip = timeout_ip;
                }
                let erl_pid = active_kernel.process().pid.clone();
                let _call_time_slot = dreamvm_bif_erlang::trace::SelectedCallTimeSlot::try_enter(
                    &slot.env.vm_registries,
                    &erl_pid,
                );
                let long_schedule_timing_on =
                    dreamvm_bif_erlang::trace::system_monitor_long_schedule_on(
                        &slot.env.vm_registries,
                    );
                let pre_long_schedule_mfa = resuming_slot
                    .as_ref()
                    .and_then(|state| state.6.clone())
                    .or_else(|| {
                        long_schedule_timing_on.then(|| {
                            let module = task
                                .interp
                                .current_dispatch_activated_module()
                                .unwrap_or(task.module.as_ref());
                            selected_system_monitor_mfa_at_ip(module, task.interp.ip)
                        })
                    });
                if resuming_slot.is_none() {
                    slot.apply_autoload_completion(&active_kernel, task, &erl_pid);
                }
                let mut post_effect = PostBeamSlotEffect::None;
                let mut on_load_returned = false;
                let mut schedule_trace_armed = resuming_slot.as_ref().is_some_and(|state| state.2);
                let mut gc_retry_seat: Option<GcRetrySeat> = None;
                macro_rules! fold_slot_reductions {
                    () => {{
                        task.reduction_accounting.fold(
                            task.interp.current_slot_reductions(),
                            &slot.env.vm_registries.runtime_metrics,
                            |spent| {
                                let process = active_kernel.process_mut();
                                process.reductions = process.reductions.saturating_add(spent);
                                true
                            },
                        );
                    }};
                }
                macro_rules! finish_turn_classification {
                    () => {{
                        if task.interp.resident_detach_needs_schedule_out()
                            || active_kernel.process().pending_trap.is_some()
                            || matches!(
                                &post_effect,
                                PostBeamSlotEffect::ApplyResult { .. }
                                    | PostBeamSlotEffect::ApplyException { .. }
                                    | PostBeamSlotEffect::Autoload { .. }
                                    | PostBeamSlotEffect::FiberEvalStart { .. }
                                    | PostBeamSlotEffect::FiberResolverStart { .. }
                            )
                        {
                            selected_turn_completion.set(crate::BeamTurnCompletion::ScheduleOut);
                        }
                    }};
                }
                let mut run_epilogue = true;
                let slot_result: RunResult = 'slot_body: {
                macro_rules! finish_slot {
                    ($result:expr) => {{
                        break 'slot_body $result;
                    }};
                }

                // A close callback can publish global halt while the lease is
                // released. Finish the existing slot edges and reductions, but
                // do not execute another instruction after that publication.
                if (dispatch_halted || resuming_incident)
                    && let Some(resuming_state) = resuming_slot.as_ref()
                {
                    // No signal or opcode producer runs after cleanup selected
                    // containment or immediate halt. Preserve the ordinary
                    // terminal profile edge and accumulated slot timing first.
                    if resuming_incident && task.profile_runnable {
                        task.profile_runnable = false;
                        if let Some(event) =
                            dreamvm_bif_erlang::system_profile::selected_runnable_process_event(
                                &slot.env.vm_registries,
                                false,
                                || {
                                    let module = task
                                        .interp
                                        .current_dispatch_activated_module()
                                        .unwrap_or(task.module.as_ref());
                                    let mfa = selected_profile_mfa_at_ip(module, task.interp.ip);
                                    (erl_pid.clone(), mfa)
                                },
                            )
                        {
                            slot.pending_profile_events.push(event);
                        }
                    }
                    if long_schedule_timing_on {
                        let module = task
                            .interp
                            .current_dispatch_activated_module()
                            .unwrap_or(task.module.as_ref());
                        let mfa = Some(selected_system_monitor_mfa_at_ip(module, task.interp.ip));
                        emit_slot_long_schedule(
                            &slot.env.vm_registries,
                            active_kernel.identity_domain(),
                            active_kernel.system_monitor_sender(),
                            &erl_pid,
                            resuming_state.3,
                            &pre_long_schedule_mfa,
                            &mfa,
                        );
                    }
                    finish_slot!(if resuming_incident {
                        RunResult::Waiting(erl_pid)
                    } else {
                        RunResult::Yielded(erl_pid)
                    });
                }

                // The process selected for this slot is held by this scheduler's
                // exact Store lease. Derive its packed local identity once and
                // retain it across scheduler entry, accounting, and common result
                // paths. The interpreter receives the same key below; no separate
                // process borrow or lifecycle authority escapes dispatch.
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
                let sig_limit = active_kernel
                    .effective_pending_work_limit(dreamvm_process::PendingWorkKind::PendingSignals);
                let sig_cap = sig_limit
                    .map(dreamvm_process::PendingWorkLimit::get)
                    .unwrap_or(0);
                let mut signal_queue_len = 0usize;
                let mut sigq_over_cap = false;
                let mut running_slot = RunningSlotContext::default();
                // A stale ordinary nomination cannot consume a canonical hold or
                // enter the retained task. Service still owns queued controls.
                if active_kernel.process().has_suspend_hold() {
                    active_kernel.process_mut().status = ProcessStatus::Suspended;
                    stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                    finish_slot!(RunResult::Waiting(erl_pid));
                }
                if task.process_apply_parent.as_ref().is_some_and(|parent| {
                    matches!(&parent[0].home, crate::task::ProcessApplyHome::Fiber { .. })
                        && matches!(
                            &parent[0].result,
                            Some(crate::task::ProcessApplySettlement::Returned(_))
                        )
                }) {
                    // An arrival may have queued the settled child while its
                    // original conversion Service retries. Its return is
                    // already owned by the parent; no bytecode may run again.
                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                    stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                    finish_slot!(RunResult::Waiting(erl_pid));
                }
                // Admit the unique empty terminal cohort before any instruction or
                // slot service can construct an escaping completion. Refusal leaves
                // the producer-entry IP and all sources intact. Scalar wake/autoload
                // resume folds already committed above remain committed.
                if task
                    .pending_resident_materialization
                    .try_admit_from_spare(slot.slot_context_cache.materialization_spare())
                    .is_err()
                {
                    active_kernel.process_mut().status = ProcessStatus::Runnable;
                    finish_slot!(RunResult::Yielded(erl_pid));
                }
                if task.try_prepare_terminal_cleanup().is_err() {
                    active_kernel.process_mut().status = ProcessStatus::Runnable;
                    finish_slot!(RunResult::Yielded(erl_pid));
                }
                {
                    let proc = active_kernel.process_mut();
                    proc.status = ProcessStatus::Running;
                    proc.synchronous_port_call = false;
                    if sig_cap > 0 {
                        signal_queue_len = proc.pending_signal_len();
                        sigq_over_cap = (signal_queue_len as u64) >= sig_cap;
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
                    task.interp
                        .sync_saved_call_recording(if proc.flags.sensitive {
                            None
                        } else {
                            proc.flags.save_calls_depth
                        });
                }

                if sigq_over_cap {
                    tracing::warn!(
                        pid = %erl_pid,
                        signal_queue_len = signal_queue_len,
                        cap = sig_cap,
                        "signal-queue hard cap (max_signal_queue_len) breached; terminating \
                         process with {{signal_queue_overflow, N}}"
                    );

                    let limit = i64::from(sig_limit.expect("positive cap has a checked limit"));
                    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
                        let tag =
                            builder.atom(erly_symbols::Atom::known("signal_queue_overflow"))?;
                        let limit = builder.small(limit)?;
                        let reason = builder.tuple(&[tag, limit])?;
                        builder.select_result(reason)
                    });
                    let reason = plan.ok().and_then(|plan| {
                        active_kernel
                            .build_running_owned_terminal(task, &mut heap_scope, plan)
                            .ok()
                    });
                    if let Some(reason) = reason {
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
                                    crate::process_kernel::ActiveSelectedExitReason::from_owned(
                                        reason,
                                    ),
                                    completion,
                                )
                                .expect(
                                    "active BEAM terminal prevalidation must match its exact lease",
                                );
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                    }
                    active_kernel.process_mut().status = ProcessStatus::Runnable;
                    finish_slot!(RunResult::Yielded(erl_pid));
                }

                {
                    let terminal_signal_pending = {
                        let process = active_kernel.process();
                        process.has_high_priority_signal()
                            || process.has_staged_arrival_high_priority_signal()
                            || process.has_pending_fatal_exit()
                    };
                    if terminal_signal_pending
                        && let Some(pending) = active_kernel
                            .gc_seat_mut()
                            .as_mut()
                            .and_then(|seat| seat[0].as_mut())
                    {
                        pending.cancel_source_for_terminal();
                    }
                    running_slot.drain_high_priority_signals_before_dispatch =
                        terminal_signal_pending;
                    let gc_source_frozen = active_kernel
                        .gc_seat()
                        .as_ref()
                        .and_then(|seat| seat[0].as_ref())
                        .is_some_and(PendingGc::freezes_source);
                    if gc_source_frozen
                        && !terminal_signal_pending
                        && active_kernel
                            .gc_seat()
                            .as_ref()
                            .and_then(|seat| seat[0].as_ref())
                            .is_some_and(|pending| matches!(pending, PendingGc::SystemTask(_)))
                    {
                        let process = active_kernel.process_mut();
                        process.status = ProcessStatus::Waiting;
                        process.synchronous_port_call = true;
                        stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }

                    let service_retry_pending = active_kernel.has_pending_resident_service();
                    let literal_dependency_generation = task
                        .interp
                        .resident_persistent_term_generation()
                        .filter(|generation| {
                            active_kernel
                                .process()
                                .persistent_literal_release_waits_for(*generation)
                        });
                    let literal_dependency_can_run = literal_dependency_generation.is_some();
                    let retained_load_binary_barrier =
                        task.interp.has_retained_load_binary_signal_barrier()
                            || active_kernel
                                .process()
                                .rare_opt()
                                .and_then(|rare| rare.pending_purge_scan.as_ref())
                                .is_some_and(|scan| {
                                    scan.is_hard && scan.purpose
                                == dreamvm_process::PendingPurgePurpose::ResumeLoadBinary
                                });
                    // Action intake may already have moved the accepted prefix
                    // into the resident Inbox, or a posted notice may still own it.
                    // General Service folds either FIFO before user execution.
                    // Suspension remains arrival ordered, never high priority.
                    // A retained receive coordinate must settle before an
                    // ordinary prefix can mutate its Inbox generation. Terminal
                    // signals still preempt that original task.
                    // A native external escape has published only its original
                    // unpaid source. Finish one admission attempt before an
                    // ordinary suspension can acknowledge that intermediate
                    // state. Retained source/provider phases end the deferral;
                    // terminal controls keep their original precedence. An
                    // accepted literal release can wait for this exact
                    // persistent-term holder to publish its result. Let that
                    // one original instruction run while its prefix marker
                    // stays installed; its postlude returns to signal service.
                    // Postlease continuations resume this same logical slot.
                    // Ordinary arrivals wait for the next real signal boundary;
                    // terminal signals and an explicitly required prefix do not.
                    if !retained_load_binary_barrier
                        && (resuming_slot.is_none()
                            || terminal_signal_pending
                            || active_kernel.has_required_inbox_prefix())
                        && (terminal_signal_pending
                            || (!literal_dependency_can_run
                                && !active_kernel.required_inbox_prefix_ready()))
                        && (!gc_source_frozen || terminal_signal_pending)
                        && (terminal_signal_pending
                            || active_kernel.has_required_inbox_prefix()
                            || !task.interp.has_active_resident_receive_candidate())
                        && (terminal_signal_pending
                            || !task.interp.has_unadmitted_native_external_call())
                        && ((if heap_scope.is_encode_fenced() {
                            active_kernel.process().has_pending_control_signals()
                        } else {
                            active_kernel.process().has_pending_signals()
                        }) || active_kernel.has_current_staged_arrival()
                            || active_kernel.has_required_inbox_prefix())
                    {
                        let process = active_kernel.process_mut();
                        process.status = ProcessStatus::Waiting;
                        process.synchronous_port_call = true;
                        stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    let gc_purpose_live = active_kernel
                        .gc_seat()
                        .as_ref()
                        .is_some_and(|seat| seat[0].is_some());
                    if gc_purpose_live && terminal_signal_pending {
                        let process = active_kernel.process_mut();
                        process.status = ProcessStatus::Waiting;
                        process.synchronous_port_call = true;
                        stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    if !heap_scope.is_encode_fenced()
                        && active_kernel.process().has_pending_owned_system_task_ids()
                    {
                        let process = active_kernel.process_mut();
                        process.status = ProcessStatus::Waiting;
                        process.synchronous_port_call = true;
                        stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    let completed_gc_waiting = {
                        let process = active_kernel.process();
                        process.has_pending_system_gc() && process.flags.gc_request.is_none()
                    };
                    if !heap_scope.is_encode_fenced()
                        && completed_gc_waiting
                        && !gc_purpose_live
                        && !terminal_signal_pending
                        && !service_retry_pending
                        && active_kernel
                            .complete_running_selected_system_gc(task, &mut heap_scope)
                            .is_err()
                    {
                        stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
                    }
                    if !heap_scope.is_encode_fenced()
                        && !gc_purpose_live
                        && !terminal_signal_pending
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
                                    let process = active_kernel.process_mut();
                                    process.status = ProcessStatus::Waiting;
                                    process.synchronous_port_call = true;
                                    cold_effects
                                        .borrow_mut()
                                        .get_or_insert_with(ColdPostSlotEffects::alloc_boxed)
                                        .system_task_containment = Some((erl_pid.clone(), incident));
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                            }
                            Err(()) => {
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                        }
                    }
                    if !heap_scope.is_encode_fenced()
                        && !gc_purpose_live
                        && service_retry_pending
                        && !literal_dependency_can_run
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
                        } else if active_kernel.process().has_pending_system_gc() {
                            // General service owns the accepted GC reply while
                            // this task is parked. Unlike introspection, GC has
                            // no observed-status snapshot to restore. Keeping
                            // Running here would veto its saved continuation wake.
                            active_kernel.process_mut().status = ProcessStatus::Waiting;
                        }
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                    if !heap_scope.is_encode_fenced()
                        && !gc_purpose_live
                        && !terminal_signal_pending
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
                        let current_slot_spent = task
                            .reduction_accounting
                            .current_spent(task.interp.current_slot_reductions());
                        match active_kernel.complete_running_selected_introspect(
                                &slot.env.bifs.process_bif_table,
                                task,
                                &mut heap_scope,
                                Some(&slot.io.port_table),
                                current_slot_spent,
                            )
                    {
                        Ok(Some(completion)) => {
                            cold_effects
                                .borrow_mut()
                                .get_or_insert_with(ColdPostSlotEffects::alloc_boxed)
                                .introspect_retirement = Some((erl_pid.clone(), completion));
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
                            // The snapshot's observed wait cannot replace the
                            // original opcode's completed prefix receipt. Its
                            // existing Service wakes that same Task after reply
                            // publication, without consuming the receipt here.
                            if active_kernel.required_inbox_prefix_ready()
                                || !active_kernel.process().pending_introspect_is_empty()
                            {
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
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
                            stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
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
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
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
                if task.process_apply_parent.as_ref().and_then(|parent| parent[0].result.as_ref())
                    .is_some_and(|result| matches!(result, crate::task::ProcessApplySettlement::Terminal { completion, .. } if completion.native_crash_report.is_some()))
                {
                    // A late ordinary wake cannot re-enter the failed body.
                    // Its original Service owns diagnostic query progress.
                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                    finish_slot!(RunResult::Waiting(erl_pid));
                }
                // The trace-flag and save-calls caches were synced in the entry
                // exact resident borrow above, next to the Running transition and
                // signal-cap check.

                #[cfg(feature = "scoped-transaction-jit")]
                let queued_service_resume = resuming_slot.is_none()
                    && task.reduction_accounting.open
                    && task.pending_resident_materialization.is_none()
                    && task.pending_native_execution.is_none()
                    && active_kernel
                        .gc_seat()
                        .as_ref()
                        .and_then(|seat| seat[0].as_ref())
                        .is_none_or(|pending| pending.post_dispatch().is_none());
                if resuming_slot.is_none() {
                    // Service resumes the original logical allowance. A retained
                    // post-dispatch GC finishes that original outcome before any
                    // later executable entry can open another turn.
                    let completing_gc = active_kernel
                        .gc_seat()
                        .as_ref()
                        .and_then(|seat| seat[0].as_ref())
                        .and_then(PendingGc::post_dispatch)
                        .is_some();
                    if !task.reduction_accounting.open && !completing_gc {
                        task.reduction_accounting
                            .begin_turn(&mut task.interp, &slot.env.vm_registries.runtime_metrics);
                    }

                    // Admission of the in edge gates the body, even when the tracer
                    // destination needs a later capacity retry. A published exact
                    // generation marker prevents another in on that resumed slot.
                    let schedule_generation = active_kernel.schedule_directory_generation();
                    let schedule_in_published =
                        task.pending_schedule_in.take() == Some(schedule_generation);
                    if !slot.pending_profile_events.schedule_pair_fits() {
                        active_kernel.process_mut().status = ProcessStatus::Runnable;
                        finish_slot!(RunResult::Yielded(erl_pid));
                    }
                    if !schedule_in_published
                        && active_kernel.process().flags.effective_trace_flags()
                            & dreamvm_trace::registry::SelectedScheduleTraceOperation::In.flag()
                            != 0
                    {
                        let request = crate::process_kernel::PendingSelectedScheduleCapture {
                            tracee: erl_pid.clone(),
                            resume_generation: Some(schedule_generation),
                            operation: dreamvm_trace::registry::SelectedScheduleTraceOperation::In,
                            mfa: selected_schedule_mfa(&task.interp, task.module.as_ref())
                                .map(|mfa| (mfa.module, mfa.function, mfa.arity)),
                            scheduler_id: slot.id.get(),
                        };
                        let event = match request.capture(&slot.env.vm_registries) {
                            Err(()) => {
                                slot.pending_profile_events.push_capture(request);
                                active_kernel.process_mut().status = ProcessStatus::Runnable;
                                finish_slot!(RunResult::Yielded(erl_pid));
                            }
                            Ok(event) => event,
                        };
                        if let Some(mut event) = event {
                            match active_kernel
                                .publish_running_schedule_trace(&mut slot.io.port_table, &mut event)
                            {
                                Err(()) => {
                                    slot.pending_profile_events.push_schedule(event);
                                    active_kernel.process_mut().status = ProcessStatus::Runnable;
                                    finish_slot!(RunResult::Yielded(erl_pid));
                                }
                                Ok((work, incident)) => {
                                    task.interp.fcalls = task
                                        .interp
                                        .fcalls
                                        .saturating_sub(i32::try_from(work).unwrap_or(i32::MAX));
                                    if let Err(incident) = incident {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                }
                            }
                        }
                    }
                    schedule_trace_armed = true;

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

                    if !task.profile_runnable {
                if let Some(event) =
                    dreamvm_bif_erlang::system_profile::selected_runnable_process_event(
                        &slot.env.vm_registries,
                        true,
                        || {
                            let module = task
                                .interp
                                .current_dispatch_activated_module()
                                .unwrap_or(task.module.as_ref());
                            let mfa = selected_profile_mfa_at_ip(module, task.interp.ip);
                            (erl_pid.clone(), mfa)
                        },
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
            ;

                    if !*slot.sched_profile_active {
                        let no_scheds = slot
                            .env
                            .active_scheduler_count
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                            + 1;
                        if let Some(event) =
                            dreamvm_bif_erlang::system_profile::selected_scheduler_event(
                                &slot.env.vm_registries,
                                slot.id.get(),
                                true,
                                no_scheds,
                            )
                        {
                            slot.pending_profile_events.push(event);
                        }
                        *slot.sched_profile_active = true;
                    }
                }
                // Install the running process's young cons Region as this scheduler
                // thread's current arena. Every Term::cons built during the slot then
                // belongs to that process. The unbound guard is an explicitly unsafe
                // scheduler capability: a lexical heap borrow cannot span the slot
                // because BIFs reach this process through scoped resident operations.
                // Its Drop still guarantees context-out on early return or unwind.

                // Restoration capacity refusal requeues this exact completed
                // child. Retry its parent publication without another opcode.
                if task
                    .process_apply_parent
                    .as_ref()
                    .map(|parent| &parent[0])
                    .is_some_and(|parent| parent.result.is_some())
                {
                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                    post_effect = PostBeamSlotEffect::ApplyResult {
                        pid: erl_pid.clone(),
                        result: OwnedTerm::portable_nil(),
                    };
                    finish_slot!(RunResult::Waiting(erl_pid));
                }
                let _alloc_pressure_guard = {
                    let (young_limit, young_len) = heap_scope.young_allocation_pressure_base();
                    dreamvm_gc::arm_alloc_pressure_cap(young_limit, young_len);
                    SlotAllocPressureGuard
                };
                dreamvm_gc::set_stack_words(task.interp.stack_words);

                let mut slot_timing_on;

                // Drive the process for one slot via the dispatcher.
                #[cfg(feature = "test-observability")]
                slot.work_observation.record_normal_process_slot();
                // Wire the ProcessBifCtx so that spawn/send/self BIFs can reach the
                // resident callback backend. The block scope ensures `proc_ctx` is
                // dropped before the subsequent
                // owner-aware process-exit calls below.

                let mut operand_materialization_elapsed = std::time::Duration::ZERO;
                // Consecutive yielded BIF slices that charged no reduction.
                let mut uncharged_yielded_slices = 0_u32;

                gc_retry_seat = Some(match active_kernel.gc_seat_mut().take() {
                    Some(seat) => seat,
                    None => match slot.pending_profile_events.take_gc_retry_seat() {
                        Ok(seat) => seat,
                        Err(()) => {
                            active_kernel.process_mut().status = ProcessStatus::Runnable;
                            finish_slot!(RunResult::Yielded(erl_pid));
                        }
                    },
                });
                let resuming_gc = gc_retry_seat.as_ref().expect("an admitted GC seat")[0].is_some();
                if let Some(pending) = gc_retry_seat.as_mut().expect("an admitted GC seat")[0]
                    .as_mut()
                    .and_then(PendingGc::post_dispatch_mut)
                {
                    assert_eq!(
                        pending.generation,
                        active_kernel.schedule_directory_generation(),
                        "a GC continuation remains in its exact resident task"
                    );
                    post_effect =
                        std::mem::replace(&mut pending.post_effect, PostBeamSlotEffect::None);
                    on_load_returned = pending.on_load_returned;
                }
                let mut owned_return_value = gc_retry_seat.as_mut().expect("an admitted GC seat")
                    [0]
                .as_mut()
                .and_then(PendingGc::post_dispatch_mut)
                .and_then(|pending| pending.owned_return_value.take());

                let mut lexical_semantic_read_used = false;
                let mut zero_charge_lexical_root_admissions =
                    resuming_slot.as_ref().map_or(0, |state| state.5);

                let mut selected_native_fiber_wait =
                    gc_retry_seat.as_ref().expect("an admitted GC seat")[0]
                        .as_ref()
                        .and_then(PendingGc::post_dispatch)
                        .is_some_and(|pending| pending.selected_native_fiber_wait);

                let mut saved_gc_state = None;
                #[cfg(feature = "scoped-transaction-jit")]
                let completed_source = std::cell::Cell::new(
                    restored_completed_source
                        .map(|source| (source, false))
                        .or_else(|| {
                            queued_service_resume
                                .then(|| task.interp.completed_transaction_source())
                                .flatten()
                                .map(|source| (source, true))
                        }),
                );
                let slot_steps =
                    std::cell::Cell::new(resuming_slot.as_ref().map_or(0, |state| state.4));
                #[cfg(feature = "scoped-transaction-jit")]
                let mut transaction_timing = false;
                let (result, wakeups, signal_wakeups, slot_elapsed) = if let Some(pending) =
                    gc_retry_seat.as_mut().expect("an admitted GC seat")[0]
                        .as_mut()
                        .and_then(PendingGc::post_dispatch_mut)
                {
                    saved_gc_state = pending.state.take();
                    let result = pending
                        .result
                        .take()
                        .expect("a GC purpose retains one original outcome");
                    clear_consumed_gc_seat(gc_retry_seat.as_mut().expect("an admitted GC seat"));
                    (
                        result,
                        slot.take_default_message_wakes(),
                        slot.take_default_signal_wakes(),
                        None,
                    )
                } else {
                    let (result, wakeups, signal_wakeups, slot_elapsed) = loop {
                        // A source-bearing native escape must first enter its
                        // ordinary holder or retirement path. ContinueBytecode
                        // owns no source and can reach the budget gate now.
                        if matches!(
                            native_settlement,
                            Some(crate::process_kernel::NativeStepOutcome::ContinueBytecode)
                        ) {
                            native_settlement.take();
                        }
                        // Ordinary bytecode reaches its authored call/return
                        // checkpoint after GC, including zero-cost preparation.
                        // Retained bodies already have an admitted source and
                        // must not resume on an exhausted allowance.
                        if task.reduction_accounting.open
                            && task.interp.fcalls <= 0
                            && native_settlement.is_none()
                            && (task.interp.has_resident_yielding_bif()
                                || task.pending_native_execution.is_some()
                                || task.pending_resident_materialization.as_ref().is_some_and(
                                    |pending| match pending {
                                        PendingResidentMaterialization::StatelessBif(request) => {
                                            task.interp.resident_stateless_bif_needs_call_allowance(
                                                request,
                                            )
                                        }
                                        PendingResidentMaterialization::NifInit(_) => true,
                                        _ => false,
                                    },
                                ))
                        {
                            selected_turn_completion.set(crate::BeamTurnCompletion::ScheduleOut);
                            active_kernel.process_mut().status = ProcessStatus::Runnable;
                            finish_slot!(RunResult::Yielded(erl_pid));
                        }
                        if task.pending_native_execution.is_none() {
                            task.interp.reconcile_completed_native_pending_source();
                        }
                        if task.interp.hibernate_park.is_none() {
                            task.hibernated_continuation = None;
                        }
                        if task.pending_hibernate_collection.is_some()
                            && ((active_kernel.has_required_inbox_prefix()
                                && !active_kernel.required_inbox_prefix_ready())
                                || (!active_kernel.has_required_inbox_prefix()
                                    && active_kernel.process().has_pending_signals()))
                        {
                            // Retain the prepared hibernate continuation while its
                            // exact owner folds the arrival prefix, including fatal exits.
                            active_kernel.process_mut().status = ProcessStatus::Waiting;
                            stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        if let Some(continuation) = task.pending_hibernate_collection {
                            break (
                                Err(InterpError::Hibernate { continuation }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                None,
                            );
                        }

                        dreamvm_bif_erlang::msacc::HomePhaseScope::set_current_phase(
                            dreamvm_bif_erlang::msacc::MsaccState::Emulator,
                        );
                        slot_timing_on = long_schedule_timing_on;

                        if let Some(pending) = task.pending_fiber_relationship.take() {
                            let (pending, shell) = pending.into_parts();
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
                                resume_start.map(|start| start.elapsed()),
                            );
                        }
                        crate::process_kernel::RunningResidentFiberRelationshipSettlement::Retry(
                            pending,
                        ) => {
                            task.pending_fiber_relationship =
                                Some(crate::task::ColdTaskBox::from_parts(pending, shell));
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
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
                                resume_start.map(|start| start.elapsed()),
                            );
                        }
                    }
                        }

                        if let Some(pending) = task.pending_resident_materialization.take() {
                            let lifecycle_completion = trace_lifecycle_progress
                                && pending.needs_trace_lifecycle_progress();
                            let resume_start = slot_timing_on.then(std::time::Instant::now);
                            // Keep send, NIF initialization, and stateless BIF settlement
                            // out of the large general materialization frame. Each can
                            // synchronously import a structured value into this process.
                            let attempt = match pending {
                                PendingResidentMaterialization::Send(pending) => {
                                    settle_running_pending_send(
                                        &mut active_kernel,
                                        task,
                                        &mut heap_scope,
                                        slot,
                                        pending,
                                    )
                                }
                                PendingResidentMaterialization::NifInit(request) => {
                                    settle_running_pending_nif_init(
                                        &mut active_kernel,
                                        task,
                                        &mut heap_scope,
                                        slot,
                                        request,
                                    )
                                }
                                PendingResidentMaterialization::StatelessBif(request) => {
                                    settle_running_pending_stateless_bif(
                                        &mut active_kernel,
                                        task,
                                        &mut heap_scope,
                                        slot,
                                        request,
                                    )
                                }
                                pending => settle_running_non_send_materialization(
                                    &mut active_kernel,
                                    task,
                                    &mut heap_scope,
                                    slot,
                                    pending,
                                ),
                            };
                            if let Some(elapsed) = resume_start.map(|start| start.elapsed()) {
                                operand_materialization_elapsed += elapsed;
                            }
                            match attempt {
                                #[cfg(feature = "scoped-transaction-jit")]
                                PendingResidentMaterializationAttempt::BeamSendContinue => {
                                    if lifecycle_completion {
                                        finish_slot!(RunResult::Yielded(erl_pid));
                                    }
                                    if !active_kernel.process().is_gc_desired(&heap_scope.observation(), task.interp.stack_words) {
                                        completed_source.set(task.interp.completed_transaction_source().map(|source| (source, false)));
                                    }
                                    continue;
                                }
                                PendingResidentMaterializationAttempt::Installed => {
                                    if lifecycle_completion {
                                        finish_slot!(RunResult::Yielded(erl_pid));
                                    }
                                    continue;
                                },
                                PendingResidentMaterializationAttempt::MailboxAwaitStarted => {
                                    selected_turn_completion.set(crate::BeamTurnCompletion::ScheduleOut);
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::BeamYield => {
                                    if active_kernel.process().status == ProcessStatus::TrapWaiting
                                        && active_kernel.process().pending_trap.is_some()
                                    {
                                        finish_slot!(RunResult::Waiting(erl_pid));
                                    }
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::RustlerNifComplete => {
                                    debug_assert!(active_kernel.process().pending_trap.is_some());
                                    active_kernel.process_mut().status = ProcessStatus::TrapWaiting;
                                    active_kernel.with_resident_ops(&mut heap_scope, |residents| {
                                        residents.publish_pending_trap(&erl_pid);
                                    });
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
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::NativeRequestComplete(reference) => {
                                    task.pending_process_requests.as_mut().expect("published request retains its Fiber group")[0].sent(&reference);
                                    active_kernel.process_mut().set_fiber_park(dreamvm_process::FiberPark::RequestPending);
                                    active_kernel.process_mut().status = ProcessStatus::TrapWaiting;
                                    active_kernel.process_mut().trap_wants_mailbox = true;
                                    active_kernel.with_resident_ops(&mut heap_scope, |residents| { residents.publish_pending_trap(&erl_pid); });
                                    selected_native_fiber_wait = true;
                                    break (
                                        Err(InterpError::Yielded { resume_ip: task.interp.ip }),
                                        slot.take_default_message_wakes(), slot.take_default_signal_wakes(),
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::NativeFiber(outcome) => {
                                    match outcome {
                                crate::task::PendingNativeFiberSendSuccess::DistPending { receipt } => {
                                    active_kernel.process_mut().set_fiber_park(
                                        dreamvm_process::FiberPark::DistSendPending { receipt },
                                    );
                                }
                                crate::task::PendingNativeFiberSendSuccess::EffectDone => {
                                    active_kernel.process_mut().set_fiber_park(
                                        dreamvm_process::FiberPark::Deliver(
                                            dreamvm_process::FiberDeliver::EffectDone,
                                        ),
                                    );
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
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::FiberDeliver(deliver) => {
                                    active_kernel.process_mut().set_fiber_park(
                                        dreamvm_process::FiberPark::Deliver(deliver),
                                    );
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
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::InetWaitInstalled => {
                                    debug_assert_eq!(
                                        active_kernel.process().status,
                                        ProcessStatus::TrapWaiting
                                    );
                                    debug_assert!(active_kernel.process().pending_trap.is_some());
                                    // The final ack waiter replaces the consumed I/O trap.
                                    // Parking does not nominate it for completion polling.
                                    active_kernel.with_resident_ops(&mut heap_scope, |residents| {
                                assert!(
                                    residents.publish_pending_trap(&erl_pid),
                                    "the retained inet ack wait has prepared trap publication"
                                );
                            });
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::InetSignalFirst(pending) => {
                                    assert!(
                                        task.pending_resident_materialization
                                            .replace(PendingResidentMaterialization::InetControl(
                                                pending
                                            ))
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
                                        .retain_active_terminal_contained_incident(task, incident);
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
                                PendingResidentMaterializationAttempt::NifInitRetry {
                                    request,
                                    allocation_retry,
                                } => {
                                    task.pending_resident_materialization.set(Some(
                                        PendingResidentMaterialization::NifInit(request),
                                    ));
                                    if allocation_retry {
                                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                                        stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::NifInitRetry, &erl_pid);
                                        finish_slot!(RunResult::Waiting(erl_pid));
                                    }
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::ClassicDatagramSendPostlease(pending) => {
                                    task.pending_resident_materialization.set(Some(PendingResidentMaterialization::Send(pending)));
                                    let process = active_kernel.process_mut();
                                    process.status = ProcessStatus::Waiting;
                                    process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                    stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::Datagram(erl_pid.clone()));
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::ClassicDatagramPostlease(pending) => {
                                    task.pending_resident_materialization.set(Some(PendingResidentMaterialization::ClassicDatagram(pending)));
                                    let process = active_kernel.process_mut();
                                    process.status = ProcessStatus::Waiting;
                                    process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                    stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::Datagram(erl_pid.clone()));
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::PrimitiveConnectPostlease(pending) => {
                                    task.pending_resident_materialization.set(Some(PendingResidentMaterialization::PrimitivePortConnect(pending)));
                                    let process = active_kernel.process_mut();
                                    process.status = ProcessStatus::Waiting;
                                    process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                    stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::Primitive(erl_pid.clone()));
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::ProcessInfoProbePostlease(pending) => {
                                    task.pending_resident_materialization.set(Some(PendingResidentMaterialization::ProcessInfoProbe(pending)));
                                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                                    stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::ProcessInfoProbe, &erl_pid);
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::ProcessInfoProbeSignalYield => {
                                    selected_turn_completion.set(crate::BeamTurnCompletion::ScheduleOut);
                                    break (
                                        Err(InterpError::Yielded { resume_ip: task.interp.ip }),
                                        slot.take_default_message_wakes(), slot.take_default_signal_wakes(),
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::ProcessInfoProbeFatal { pending, failure } => {
                                    cold_effects
                                        .borrow_mut()
                                        .get_or_insert_with(ColdPostSlotEffects::alloc_boxed)
                                        .process_info_probe_retirement = Some((erl_pid.clone(), pending));
                                    break (
                                        Err(InterpError::StatelessBifDispatchFailed(failure)),
                                        slot.take_default_message_wakes(), slot.take_default_signal_wakes(),
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::PortHomePostlease(pending) => {
                                    task.pending_resident_materialization.set(Some(
                                        PendingResidentMaterialization::PortHome(pending)));
                                    let process = active_kernel.process_mut();
                                    process.status = if process.pending_trap.is_some() {
                                        ProcessStatus::TrapWaiting
                                    } else {
                                        ProcessStatus::Waiting
                                    };
                                    process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                    stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::PortHome(erl_pid.clone()));
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::NativeSpawnPostlease(pending) => {
                                    task.pending_resident_materialization.set(Some(PendingResidentMaterialization::NativeSpawn(pending)));
                                    active_kernel.process_mut().status = ProcessStatus::Waiting;
                                    stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::RootlessTraceCallback, &erl_pid);
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::ClassicBirthPostlease(pending) => {
                                    task.pending_resident_materialization.set(Some(
                                        PendingResidentMaterialization::ClassicBirth(pending)));
                                    let process = active_kernel.process_mut();
                                    process.status = ProcessStatus::Waiting;
                                    process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                    stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::Birth(erl_pid.clone()));
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::SpawnPostpublication(containment) => {
                                    let completion = PendingActiveBeamCompletion::new(
                                        erl_pid.clone(), OwnedTerm::portable_nil(), PostBeamSlotEffect::None);
                                    active_kernel.contain_running_process_bif_postpublication(
                                        task, &mut heap_scope, containment, completion);
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::CallbackTrapInstalled => {
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                PendingResidentMaterializationAttempt::Retry(request) => {
                                    if matches!(&request, PendingResidentMaterialization::LocalSpawn(_)) {
                                        stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::RootlessTraceCallback, &erl_pid);
                                    }
                                    if matches!(
                                        &request,
                                        PendingResidentMaterialization::ReceiveRemoval(_)
                                    ) {
                                        let attempt = active_kernel
                                            .receive_removal_service_attempt()
                                            .unwrap_or(0)
                                            .saturating_add(1)
                                            .max(1);
                                        stage_cold_retry_effect(&cold_effects, true, &erl_pid, attempt);
                                    }
                                    let awaiting_online = matches!(
                                        &request,
                                        PendingResidentMaterialization::SchedulerOnline(_)
                                    );
                                    task.pending_resident_materialization.set(Some(request));
                                    if awaiting_online {
                                        // The original completion control, not a
                                        // runnable Retry, resumes this stopped call.
                                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                                        finish_slot!(RunResult::Waiting(erl_pid));
                                    }
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                PendingResidentMaterializationAttempt::Fatal(error) => {
                                    if matches!(
                                        task.pending_resident_materialization.as_ref(),
                                        Some(PendingResidentMaterialization::FailedNativeBuild(_))
                                    ) {
                                        // The failed recipe is cleanup-only. Select the
                                        // same native system-limit terminal without
                                        // replaying it or retiring sources under this lease.
                                        let reason = OwnedTerm::portable_atom(
                                            erly_symbols::Atom::known("system_limit"),
                                        );
                                        let completion = PendingActiveBeamCompletion::uncaught(
                                            erl_pid.clone(),
                                            dreamvm_interp::OwnedUncaughtException::new(
                                                dreamvm_error::Class::Exit,
                                                dreamvm_error::ExceptionFlags::signal_exit(),
                                                reason.clone(),
                                                OwnedTerm::portable_nil(),
                                            ),
                                            PostBeamSlotEffect::None,
                                        );
                                        active_kernel.exit(task, &mut heap_scope,
                                    crate::process_kernel::ActiveSelectedExitReason::from_owned(reason),
                                    completion).expect("a failed native build retains its exact terminal owner");
                                        finish_slot!(RunResult::Waiting(erl_pid));
                                    }
                                    break (
                                        Err(error),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        resume_start.map(|_| operand_materialization_elapsed),
                                    );
                                }
                            }
                        }

                        if task.interp.has_resident_yielding_bif()
                            && (if heap_scope.is_encode_fenced() {
                                active_kernel.process().has_pending_control_signals()
                            } else {
                                active_kernel.process().has_pending_signals()
                                    || active_kernel.process().has_pending_owned_system_task_ids()
                            })
                        {
                            // A yielding waiter may depend on an arrival-ordered
                            // reply fence. Its continuation cannot complete that cell
                            // before the exact caller owner folds the signal prefix.
                            // The same Service retains fatal priority and the sealed
                            // arrival frontier; the yielding roots remain untouched.
                            let process = active_kernel.process_mut();
                            process.status = ProcessStatus::Waiting;
                            process.synchronous_port_call = true;
                            stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        if task.interp.has_resident_yielding_bif() {
                            let resume_start = slot_timing_on.then(std::time::Instant::now);
                            let fcalls_before_slice = task.interp.fcalls;
                            let yielding_slice = {
                                let _attribution = ProcessSlotAttributionGuard::install(
                                    slot.async_bif_vm_state,
                                    &erl_pid,
                                );
                                active_kernel.resume_running_yielding_bif(
                                    task,
                                    &mut heap_scope,
                                    slot.env,
                                )
                            };
                            if !matches!(
                                yielding_slice,
                                Ok(crate::process_kernel::RunningYieldingSlice::Yielded)
                            ) {
                                // The streak belongs to one continuation.
                                uncharged_yielded_slices = 0;
                            }
                            match yielding_slice {
                                Ok(crate::process_kernel::RunningYieldingSlice::Yielded) => {
                                    let elapsed = resume_start.map(|start| start.elapsed());
                                    if task.interp.fcalls == fcalls_before_slice
                                        && task
                                            .interp
                                            .resident_yielding_uses_otp_encode_accounting()
                                    {
                                        // Host/output retention is not another codec
                                        // work slice. Preserve its original allowance
                                        // and let other owners and controls run.
                                        if let Some(elapsed) = elapsed {
                                            operand_materialization_elapsed += elapsed;
                                        }
                                        finish_slot!(RunResult::Yielded(erl_pid));
                                    }
                                    // A slice may report no work (a hash that
                                    // decides before its first event). One such
                                    // slice is free, as in OTP; every further
                                    // consecutive one spends a reduction, so a
                                    // continuation that makes no charged progress
                                    // cannot spin the slot.
                                    if task.interp.fcalls < fcalls_before_slice {
                                        uncharged_yielded_slices = 0;
                                    } else {
                                        uncharged_yielded_slices += 1;
                                        if uncharged_yielded_slices > 1 {
                                            // This floor limits physical scheduling work,
                                            // not the BIF's public reduction receipt.
                                            task.interp.bump_leave_reductions(
                                                task.interp.fcalls.saturating_sub(1),
                                            );
                                        }
                                    }
                                    // A refused heap reservation is a collection request:
                                    // end the slot so the boundary collector runs. Resuming
                                    // would refuse the same request again, once per slice
                                    // until the reduction budget ran out.
                                    if task.interp.fcalls > 0
                                        && !surrender_slot_per_yielded_slice()
                                        && !dreamvm_gc::young_alloc_pressure()
                                    {
                                        // One bounded slice is done, not the slot:
                                        // a yielding BIF traps only when it runs
                                        // out of reductions. Signals are serviced
                                        // by the check at the top of this loop.
                                        if let Some(elapsed) = elapsed {
                                            operand_materialization_elapsed += elapsed;
                                        }
                                        continue;
                                    }
                                    if task.interp.fcalls <= 0 {
                                        selected_turn_completion
                                            .set(crate::BeamTurnCompletion::ScheduleOut);
                                    }
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        elapsed,
                                    );
                                }
                                Ok(crate::process_kernel::RunningYieldingSlice::TrapInstalled) => {
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                Ok(crate::process_kernel::RunningYieldingSlice::BeamEntered) => {
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        resume_start.map(|start| start.elapsed()),
                                    );
                                }
                                Ok(crate::process_kernel::RunningYieldingSlice::Complete {
                                    dist_spawn,
                                }) => {
                                    if let Some(dist_spawn) = dist_spawn {
                                        match dist_spawn {
                                    dreamvm_process::SelectedDistSpawnTicketOutcome::Ready(
                                        publication,
                                    ) => {
                                        task.pending_resident_materialization.set(Some(
                                            PendingResidentMaterialization::DistSpawn(
                                                crate::task::PendingResidentDistSpawn::new(
                                                    publication,
                                                ),
                                            ),
                                        ));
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
                        if native_settlement.is_none()
                            && task
                                .pending_native_execution
                                .as_ref()
                                .is_some_and(|continuation| {
                                    !continuation.requires_process_term_context()
                                })
                        {
                            let continuation = task
                                .pending_native_execution
                                .take()
                                .expect("the admitted integer continuation remains pending");
                            let native_started = slot_timing_on.then(std::time::Instant::now);
                            let (outcome, retirement) = task
                                .with_optional_lexical_semantic_workspace(
                                    |process, workspace, _home| {
                                        continuation
                                            .resume_in_scope(crate::SelectedNativeRunScope::new(
                                                process,
                                                &mut heap_scope,
                                                workspace,
                                                &mut lexical_semantic_read_used,
                                                &mut zero_charge_lexical_root_admissions,
                                                active_kernel.native_term_lease(),
                                                active_kernel.identity_domain(),
                                                slot.env.code_load_epoch.as_atomic(),
                                            ))
                                            .into_parts()
                                    },
                                );
                            if let Some(start) = native_started {
                                operand_materialization_elapsed += start.elapsed();
                            }
                            let step = selected_native_step_from_outcome(task, outcome);
                            native_settlement = Some(step);
                            if retirement.is_some()
                                || matches!(
                                    native_settlement,
                                    Some(
                                        crate::process_kernel::NativeStepOutcome::FrameworkPanic {
                                            ..
                                        } | crate::process_kernel::NativeStepOutcome::ProtocolFailure {
                                            displaced: Some(_)
                                        }
                                    )
                                )
                            {
                                cold_effects
                                    .borrow_mut()
                                    .get_or_insert_with(ColdPostSlotEffects::alloc_boxed)
                                    .native_retirement = Some((
                                    retirement,
                                    native_settlement.take().expect("published native outcome"),
                                    resuming_slot
                                        .as_ref()
                                        .map_or(0, |state| state.4),
                                ));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    slot_timing_on.then_some(operand_materialization_elapsed),
                                );
                            }
                        }
                        let mut context_native_continuation =
                            if native_settlement.is_none()
                                && task.pending_native_execution.as_ref().is_some_and(
                                    |continuation| continuation.requires_process_term_context(),
                                )
                            {
                                task.pending_native_execution.take()
                            } else {
                                None
                            };
                        let mut context_native_result = None;
                        if matches!(
                            native_settlement,
                            Some(crate::process_kernel::NativeStepOutcome::ProtocolFailure { .. })
                        ) {
                            native_settlement.take();
                            active_kernel.install_running_resident_transaction_failure(
                                task,
                                &mut heap_scope,
                            );
                        }
                        #[cfg(feature = "scoped-transaction-jit")]
                        let transaction_finished = matches!(
                            native_settlement,
                            Some(crate::process_kernel::NativeStepOutcome::TransactionFinished)
                        );
                        #[cfg(not(feature = "scoped-transaction-jit"))]
                        let transaction_finished = false;
                        if matches!(
                            native_settlement,
                            Some(crate::process_kernel::NativeStepOutcome::Yield)
                        ) {
                            selected_turn_completion.set(crate::BeamTurnCompletion::ScheduleOut);
                            break (
                                Err(InterpError::Yielded {
                                    resume_ip: task.interp.ip,
                                }),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                slot_timing_on.then_some(operand_materialization_elapsed),
                            );
                        }
                        // A generated escape is the original dispatch outcome.
                        // Feed it through the same request settlement below instead
                        // of bypassing Task materialization at the slot terminal.
                        let native_pending = if matches!(
                            native_settlement,
                            Some(crate::process_kernel::NativeStepOutcome::Pending(_))
                        ) {
                            let Some(crate::process_kernel::NativeStepOutcome::Pending(error)) =
                                native_settlement.take()
                            else {
                                unreachable!("matched original native pending request");
                            };
                            Some(error)
                        } else {
                            None
                        };
                        let (mut initial_native_request, native_pending) = match native_pending {
                            #[cfg(feature = "scoped-transaction-jit")]
                            Some(InterpError::NativeTransactionEntryRequested(_)) => {
                                // A transaction offer that reached this owner boundary
                                // no longer belongs to its original Dispatcher loan.
                                // Continue the already-published source in bytecode.
                                (None, None)
                            }
                            Some(InterpError::NativeLocalCallEntryRequested(request))
                                if request.entry_mode()
                                    == dreamvm_interp::NativeLocalCallEntryMode::Direct =>
                            {
                                (Some(request), None)
                            }
                            other => (None, other),
                        };
                        let pre_iteration_fcalls = task.interp.fcalls;
                        #[cfg(feature = "beam")]
                        slot.slot_context_cache.refill_cleanup_spare();
                        let mut fitting_send_containment = None;
                        let (
                            iteration_result,
                            iteration_wakeups,
                            iteration_signal_wakeups,
                            iteration_elapsed,
                        ) = if transaction_finished {
                            #[cfg(feature = "scoped-transaction-jit")]
                            {
                                native_settlement.take();
                                (
                                    Ok(task.interp.native_transaction_terminal_word()),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    transaction_timing.then_some(std::time::Duration::ZERO),
                                )
                            }
                            #[cfg(not(feature = "scoped-transaction-jit"))]
                            unreachable!("transaction completion is feature-gated")
                        } else if let Some(error) = native_pending {
                            (
                                Err(error),
                                slot.take_default_message_wakes(),
                                slot.take_default_signal_wakes(),
                                {
                                    #[cfg(feature = "scoped-transaction-jit")]
                                    {
                                        transaction_timing.then_some(std::time::Duration::ZERO)
                                    }
                                    #[cfg(not(feature = "scoped-transaction-jit"))]
                                    {
                                        None
                                    }
                                },
                            )
                        } else {
                            // Settlement or an inline native continuation may
                            // have spent the last allowance in this iteration.
                            // An admitted native body needs a fresh allowance.
                            // Ordinary bytecode still owns its next checkpoint;
                            // an already paid Direct admission remains intact.
                            if task.reduction_accounting.open
                                && task.interp.fcalls <= 0
                                && initial_native_request.is_none()
                                && context_native_continuation.is_some()
                            {
                                selected_turn_completion
                                    .set(crate::BeamTurnCompletion::ScheduleOut);
                                if let Some(continuation) = context_native_continuation.take() {
                                    assert!(task.pending_native_execution.is_none());
                                    task.pending_native_execution = Some(continuation);
                                }
                                active_kernel.process_mut().status = ProcessStatus::Runnable;
                                finish_slot!(RunResult::Yielded(erl_pid));
                            }
                            // Refresh init arguments before splitting the cache loans.
                            // One immutable module guard belongs to this dispatcher
                            // entry and is released before owning settlement.
                            slot.slot_context_cache.refresh_init_args(slot.env);
                            let (init_args, cleanup_spare) =
                                slot.slot_context_cache.dispatch_parts();
                            let module_snapshot =
                                slot.env.modules.borrow_current_dispatch_snapshot();
                            // Snapshot the runtime scheduler count for this slot's
                            // `system_info` replies (Relaxed: set once at boot, never races a
                            // reader). Bound before `proc_ctx` so the `&mut slot.io`/`&mut
                            // active resident borrows below do not conflict with the `&slot.env`
                            // read.
                            let scheduler_count = slot
                                .env
                                .scheduler_count
                                .load(std::sync::atomic::Ordering::Relaxed);
                            let process_services = active_kernel.services();

                            {
                                let mut slot_stop_error: Option<InterpError> = None;
                                let (outcome_word, wakeups, signal_wakeups, slot_elapsed) =
                                    task.with_lexical_semantic_workspace_slot(
                                    |interp, workspace_slot, home_module, parked_native_callers, reduction_accounting| {
                                        // Every resident view is created below the Task's
                                        // higher-ranked loan. `ProcessBifCtx` is invariant
                                        // over this lifetime because it holds mutable
                                        // capabilities, so constructing it outside this
                                        // callback would let the lexical workspace borrow
                                        // escape its one scheduler slot.
                                        // Recheck the exact holder against the current resident
                                        // immediately before its callback loan. Earlier signal
                                        // service may have changed either side of this relation.
                                        let literal_dependency_generation = interp
                                            .resident_persistent_term_generation()
                                            .filter(|generation| {
                                                active_kernel
                                                    .process()
                                                    .persistent_literal_release_waits_for(*generation)
                                            });
                                        let (resident_context, hosts, fibers, send_vm, pending, slot_requests) =
                                            active_kernel.fitting_send_callback_parts();
                                        let mut fitting_effect = crate::process_kernel::SelectedFittingEffects::new(
                                            hosts,
                                            fibers,
                                            send_vm,
                                            cleanup_spare,
                                            &mut fitting_send_containment,
                                            &selected_fitting_send_retirement,
                                            pending,
                                        );
                                        assert_eq!(interp.pid, erl_pid, "the interpreter and active resident have one pid");
                                        let (state, process, metadata, current_disposition, pending_selected_timer_delivery) =
                                            resident_context.split_current();
                                        let current = CurrentResident::new(
                                            &erl_pid, &current_pid_key, state.identity_domain(), process,
                                        );
                                        let mut split_context = crate::process_kernel::ResidentCallbackContext {
                                            state,
                                            residents: crate::process_kernel::ResidentAccess::CurrentMetadata { metadata },
                                            current_disposition,
                                            pending_selected_timer_delivery,
                                        };
                                        let mut resident_backend = dreamvm_process::ResidentCallbackBackend::with_fitting_effects(
                                            &mut split_context, &crate::process_kernel::ResidentCallbackContext::CALLBACKS, &mut fitting_effect,
                                        );
                                        let term_context = dreamvm_process::ProcessTermContext::new(
                                            &mut heap_scope,
                                        );
                                        let resident_ops =
                                            ResidentOps::bind_callbacks_with_current_heap(
                                                &mut resident_backend,
                                                current,
                                                &term_context,
                                                slot_requests,
                                            );
                                        let (port_table, pending_halt, quiet_io) =
                                            slot.io.split_native_quiet();
                                        let quiet_vm = &slot.env.vm_registries;
                                        let quiet_native_message_inbox = &slot.env.native_message_inbox;
                                        let quiet_halt_cell = &slot.env.halt_cell;
                                        let quiet_lifecycle = &slot.env.trace_lifecycle;
                                        let quiet_code_pending = &slot.env.code_operation_pending;
                                        let quiet_profile_events = &*slot.pending_profile_events;
                                        let quiet_fiber_bootstraps = &*slot.pending_fiber_bootstraps;
                                        let quiet_logical_clock = &mut *slot.logical_slot_clock;
                                        let quiet_resource_domain = slot.native_resource_domain;
                                        let quiet_on_load_effects = slot.on_load_terminal_effects;
                                        let mut proc_ctx = ProcessBifCtx {
                                            resident_ops,
                                            term_context: Some(&term_context),
                                            lexical_semantics: None,
                                            services: process_services.into(),
                                            vm_registries: Some(slot.env.vm_registries.as_ref()),
                                            current_process: Some(CurrentProcessSlot {
                                                pid: &erl_pid,
                                                key: &current_pid_key,
                                            }),
                                            process_bif_table: &slot.env.bifs.process_bif_table,
                                            native_entry_lookup: Some(slot.env.as_ref()),
                                            native_local_entry_probe: slot
                                                .env
                                                .native_executor
                                                .as_deref()
                                                .map(|executor| {
                                                    executor as &dyn dreamvm_interp::NativeLocalCallEntryProbe
                                                }),
                                            atom_table: &slot.env.atom_table,
                                            prepared_code: &slot.env.vm_registries.prepared_code,
                                            code_load_epoch: &slot.env.code_load_epoch,
                                            resident_ets_registry: Some(&slot.env.resident_ets_registry),
                                            module_table: Some(module_snapshot.dispatch()),
                                            code_server: Some(&slot.env.code_server),
                                            code_path: Some(&slot.env.code_path),
                                            code_service: Some(slot.code_service),
                                            init_args: Some(init_args),
                                            init_started_gate: &slot.env.init_started_gate,
                                            port_table: Some(port_table),
                                            halt_request: Some(pending_halt),
                                            halt_caller: false,
                                            persistent_term_table: Some(&slot.env.persistent_term_table),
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
                                        let mut quiet_refill = |process: &mut ProcessImpl,
                                                                context: &mut ProcessBifCtx<'_, '_>,
                                                                heap: dreamvm_gc::ProcessHeapObservation,
                                                                stack_words: usize,
                                                                remaining: i32| {
                                            let port_table = context.port_table.as_deref_mut()?;
                                            if quiet_io.has_pending()
                                                || !quiet_native_message_inbox.is_empty()
                                                || quiet_vm.os_signal_inbox.has_pending()
                                                || port_table.has_pending_messages()
                                                || port_table.selected_port_profile_front().is_some()
                                                || !port_table.guard_monitor_downs().is_empty()
                                                || port_table.guard_busy_suspends().front().is_some()
                                                || context.halt_request.as_ref().is_some_and(|halt| halt.is_some())
                                                || quiet_halt_cell.is_pending()
                                                || quiet_lifecycle.request().is_some()
                                                || quiet_code_pending.load(Ordering::Acquire)
                                                || quiet_profile_events.has_pending()
                                                || !quiet_fiber_bootstraps.is_empty()
                                                || !quiet_on_load_effects.is_empty()
                                                || quiet_resource_domain.has_pending_finalizers()
                                                || dreamvm_bif_erlang::trace::system_profile_is_active_on(quiet_vm)
                                                || dreamvm_bif_erlang::trace::system_monitor_any_on(quiet_vm)
                                                || dreamvm_bif_erlang::msacc::is_enabled_on(quiet_vm)
                                                || dreamvm_gc::young_alloc_pressure()
                                                || (!quiet_vm.virtual_clock.is_enabled()
                                                    && !quiet_vm.clock.time_until_update().is_ok_and(|until| !until.is_zero()))
                                            {
                                                return None;
                                            }
                                            let now_ms = dreamvm_timer::now_ms();
                                            if !context.resident_ops.native_quiet_ready(now_ms, stack_words, heap) {
                                                return None;
                                            }
                                            reduction_accounting.quiet_refill(
                                                process,
                                                &mut context.resident_ops,
                                                &quiet_vm.runtime_metrics,
                                                quiet_logical_clock,
                                                remaining,
                                            )
                                        };
                                        if let Some(continuation) =
                                            context_native_continuation.take()
                                        {
                                            // The dispatcher takes only the process's existing
                                            // dispatch owner. Its native-resume boundary validates
                                            // against that retained owner and restores it before
                                            // the scheduler settles any native outcome.
                                            let native_started =
                                                slot_timing_on.then(std::time::Instant::now);
                                            let _attribution = ProcessSlotAttributionGuard::install(
                                                slot.async_bif_vm_state,
                                                &erl_pid,
                                            );
                                            let result = match workspace_slot
                                                .as_deref_mut()
                                                .map(|workspace| &mut workspace[0])
                                            {
                                                Some(workspace) => proc_ctx.with_lexical_semantics(
                                                    workspace,
                                                    &mut lexical_semantic_read_used,
                                                    &mut zero_charge_lexical_root_admissions,
                                                    |proc_ctx| {
                                                        let mut dispatcher = Dispatcher::new(
                                                            interp,
                                                            home_module.as_ref(),
                                                            &slot.env.bifs.bif_table,
                                                            Some(proc_ctx),
                                                        )
                                                        .with_slot_steps(slot_steps.get());
                                                        let result = dispatcher.with_native_resume(
                                                            |dispatcher| {
                                                                continuation.resume_in_scope(
                                                                    crate::SelectedNativeRunScope::with_dispatcher(
                                                                        dispatcher,
                                                                        slot.env.code_load_epoch.as_atomic(),
                                                                        Some(slot.identity_runtime_owner),
                                                                        parked_native_callers,
                                                                    ).with_quiet_refill(&mut quiet_refill),
                                                                )
                                                            },
                                                        );
                                                        (result, dispatcher.slot_steps())
                                                    },
                                                ),
                                                None => {
                                                    let mut dispatcher = Dispatcher::new(
                                                        interp,
                                                        home_module.as_ref(),
                                                        &slot.env.bifs.bif_table,
                                                        Some(&mut proc_ctx),
                                                    )
                                                    .with_slot_steps(slot_steps.get());
                                                    let result = dispatcher.with_native_resume(|dispatcher| {
                                                        continuation.resume_in_scope(
                                                            crate::SelectedNativeRunScope::with_dispatcher(
                                                                dispatcher,
                                                                slot.env.code_load_epoch.as_atomic(),
                                                                Some(slot.identity_runtime_owner),
                                                                parked_native_callers,
                                                            ).with_quiet_refill(&mut quiet_refill),
                                                        )
                                                    });
                                                    (result, dispatcher.slot_steps())
                                                }
                                            };
                                            slot_steps.set(result.1);
                                            context_native_result = Some((
                                                result.0,
                                                native_started.map(|start| start.elapsed()),
                                                result.1,
                                            ));
                                            slot_stop_error = Some(InterpError::Yielded {
                                                resume_ip: interp.ip,
                                            });
                                            return (
                                                Err(()),
                                                Vec::new(),
                                                Vec::new(),
                                                None,
                                            );
                                        }
                                        let slot_start =
                                            slot_timing_on.then(std::time::Instant::now);
                                        async_bif::set_slot_pid_only_ref(
                                            slot.async_bif_vm_state,
                                            &erl_pid,
                                        );
                                        resource_registry::set_current_process_ref(&erl_pid);
                                        interp.seed_activated_dispatch_module(home_module);
                                        if interp.bif_table.is_none() {
                                            interp.bif_table =
                                                Some(Arc::clone(&slot.env.bifs.bif_table));
                                        }
                                        // Preserve the completed interpreter handoff without
                                        // allocating after an effect or refusal.
                                        let outcome_word = if workspace_slot.is_some() {
                                            let workspace = &mut workspace_slot
                                                .as_deref_mut()
                                                .expect("the checked workspace slot remains present")[0];
                                            proc_ctx.with_lexical_semantics(
                                                workspace,
                                                &mut lexical_semantic_read_used,
                                                &mut zero_charge_lexical_root_admissions,
                                                |proc_ctx| {
                                                    let mut dispatcher = Dispatcher::new(
                                                        interp,
                                                        home_module.as_ref(),
                                                        &slot.env.bifs.bif_table,
                                                        Some(proc_ctx),
                                                    )
                                                    .with_slot_steps(slot_steps.get())
                                                        .with_persistent_term_release_dependency(literal_dependency_generation);
                                                    #[cfg(feature = "scoped-transaction-jit")]
                                                    if let Some((source, ready_only)) = completed_source.take() {
                                                        if ready_only {
                                                            dispatcher.prepare_scheduled_transaction_source(source);
                                                        } else {
                                                            dispatcher.prepare_completed_transaction_source(source);
                                                        }
                                                    }
                                                    #[cfg(all(feature = "beam", feature = "test-observability"))]
                                                    crate::effect_counters::record_dispatcher_run();
                                                    let dispatch_result = run_dispatcher_with_native_term_entry(
                                                        &mut dispatcher,
                                                        slot.env.native_executor.as_deref(),
                                                        initial_native_request.take(),
                                                        parked_native_callers,
                                                        slot.env.code_load_epoch.as_atomic(),
                                                        &slot.env.vm_registries
                                                            .selected_trace_pattern_generation,
                                                        slot.identity_runtime_owner,
                                                        &mut quiet_refill,
                                                        slot_timing_on,
                                                        &mut slot_stop_error,
                                                    );
                                                    slot_steps.set(dispatcher.slot_steps());
                                                    #[cfg(feature = "scoped-transaction-jit")]
                                                    if matches!(&dispatch_result, DispatcherSlotOutcome::Interpreter(Err(())))
                                                        && matches!(
                                                            slot_stop_error.as_ref(),
                                                            Some(InterpError::ResidentSourceRetirementRequired { .. })
                                                        )
                                                        && let Some(source) = dispatcher.take_retiring_completed_transaction_source()
                                                    {
                                                        completed_source.set(Some((source, false)));
                                                    }
                                                    match dispatch_result {
                                                        DispatcherSlotOutcome::Interpreter(
                                                            outcome,
                                                        ) => outcome,
                                                        DispatcherSlotOutcome::Native(
                                                            result,
                                                            native_elapsed,
                                                            slot_steps,
                                                        ) => {
                                                            context_native_result = Some((
                                                                result,
                                                                native_elapsed,
                                                                slot_steps,
                                                            ));
                                                            slot_stop_error = Some(InterpError::Yielded {
                                                                resume_ip: interp.ip,
                                                            });
                                                            Err(())
                                                        }
                                                    }
                                                },
                                            )
                                        } else {
                                            let mut dispatcher = Dispatcher::new(
                                                interp,
                                                home_module.as_ref(),
                                                &slot.env.bifs.bif_table,
                                                Some(&mut proc_ctx),
                                            )
                                            .with_slot_steps(slot_steps.get())
                                                .with_persistent_term_release_dependency(literal_dependency_generation);
                                            #[cfg(feature = "scoped-transaction-jit")]
                                            if let Some((source, ready_only)) = completed_source.take() {
                                                if ready_only {
                                                    dispatcher.prepare_scheduled_transaction_source(source);
                                                } else {
                                                    dispatcher.prepare_completed_transaction_source(source);
                                                }
                                            }
                                            #[cfg(all(feature = "beam", feature = "test-observability"))]
                                            crate::effect_counters::record_dispatcher_run();
                                            let dispatch_result = run_dispatcher_with_lazy_native_term_workspace(
                                                &mut dispatcher,
                                                slot.env.native_executor.as_deref(),
                                                initial_native_request.take(),
                                                parked_native_callers,
                                                slot.env.code_load_epoch.as_atomic(),
                                                &slot.env.vm_registries
                                                    .selected_trace_pattern_generation,
                                                workspace_slot,
                                                &mut lexical_semantic_read_used,
                                                &mut zero_charge_lexical_root_admissions,
                                                slot.identity_runtime_owner,
                                                &mut quiet_refill,
                                                slot_timing_on,
                                                &mut slot_stop_error,
                                            );
                                            slot_steps.set(dispatcher.slot_steps());
                                            #[cfg(feature = "scoped-transaction-jit")]
                                            if matches!(&dispatch_result, DispatcherSlotOutcome::Interpreter(Err(())))
                                                && matches!(
                                                    slot_stop_error.as_ref(),
                                                    Some(InterpError::ResidentSourceRetirementRequired { .. })
                                                )
                                                && let Some(source) = dispatcher.take_retiring_completed_transaction_source()
                                            {
                                                completed_source.set(Some((source, false)));
                                            }
                                            match dispatch_result {
                                                DispatcherSlotOutcome::Interpreter(outcome) => {
                                                    outcome
                                                }
                                                DispatcherSlotOutcome::Native(
                                                    result,
                                                    native_elapsed,
                                                    slot_steps,
                                                ) => {
                                                    context_native_result = Some((
                                                        result,
                                                        native_elapsed,
                                                        slot_steps,
                                                    ));
                                                    slot_stop_error = Some(InterpError::Yielded {
                                                        resume_ip: interp.ip,
                                                    });
                                                    Err(())
                                                }
                                            }
                                        };
                                        resource_registry::clear_current_process();
                                        async_bif::clear_slot_pid_only(slot.async_bif_vm_state);
                                        let slot_elapsed = slot_start.map(|start| start.elapsed());
                                        let wakeups = Vec::new();
                                        let signal_wakeups = Vec::new();

                                        (
                                            outcome_word,
                                            wakeups,
                                            signal_wakeups,
                                            slot_elapsed,
                                        )
                                    },
                                );
                                let outcome = outcome_word.map_err(|()| {
                                    slot_stop_error
                                        .take()
                                        .expect("dispatcher stop installed its error")
                                });
                                (outcome, wakeups, signal_wakeups, slot_elapsed)
                            }
                        };

                        // Retire clean preparation before owning settlement can
                        // change attachments. A completed terminal's typed refusal
                        // or panic consumes the same receipt without replay.
                        match fitting_send_containment.take() {
                            Some(
                                crate::process_kernel::DispatcherEffectContainment::TerminalRequired(
                                    containment,
                                ),
                            ) => {
                                let completion = PendingActiveBeamCompletion::new(
                                    erl_pid.clone(),
                                    OwnedTerm::portable_small(0)
                                        .expect("zero is a portable small"),
                                    PostBeamSlotEffect::None,
                                );
                                active_kernel.contain_running_process_bif_postpublication(
                                    task,
                                    &mut heap_scope,
                                    containment,
                                    completion,
                                );
                            }
                            Some(
                                crate::process_kernel::DispatcherEffectContainment::Prepared(
                                    containment,
                                ),
                            ) => {
                                let cleanup_spare =
                                    containment.into_dispatcher_cleanup_spare();
                                let spare = slot.slot_context_cache.cleanup_spare();
                                assert!(spare.is_none());
                                *spare = Some(cleanup_spare);
                            }
                            None => {}
                        }

                        if let Some((result, native_elapsed, slot_steps)) =
                            context_native_result.take()
                        {
                            if let Some(elapsed) = native_elapsed {
                                operand_materialization_elapsed += elapsed;
                            }
                            let (outcome, retirement) = result.into_parts();
                            let retained_control = matches!(
                                &outcome,
                                crate::SelectedNativeOutcome::Yield(_)
                                    | crate::SelectedNativeOutcome::ParkExternal(_)
                            );
                            #[cfg(feature = "scoped-transaction-jit")]
                            let transaction =
                                matches!(&outcome, crate::SelectedNativeOutcome::Transaction(_));
                            #[cfg(not(feature = "scoped-transaction-jit"))]
                            let transaction = false;
                            #[cfg(feature = "scoped-transaction-jit")]
                            if transaction && let Some(elapsed) = iteration_elapsed {
                                operand_materialization_elapsed +=
                                    elapsed.saturating_sub(native_elapsed.unwrap_or_default());
                                transaction_timing = true;
                            }
                            let step = selected_native_step_from_outcome(task, outcome);
                            debug_assert!(
                                retirement.is_some() || retained_control || transaction,
                                "scoped native control moves to Task or retires"
                            );
                            native_settlement = Some(step);
                            if retirement.is_some()
                                || matches!(
                                    native_settlement,
                                    Some(
                                        crate::process_kernel::NativeStepOutcome::FrameworkPanic {
                                            ..
                                        } | crate::process_kernel::NativeStepOutcome::ProtocolFailure {
                                            displaced: Some(_)
                                        }
                                    )
                                )
                            {
                                cold_effects
                                    .borrow_mut()
                                    .get_or_insert_with(ColdPostSlotEffects::alloc_boxed)
                                    .native_retirement = Some((
                                    retirement,
                                    native_settlement
                                        .take()
                                        .expect("published native context outcome"),
                                    slot_steps,
                                ));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    slot_timing_on.then_some(operand_materialization_elapsed),
                                );
                            }
                            if matches!(
                                native_settlement,
                                Some(crate::process_kernel::NativeStepOutcome::Yield)
                            ) {
                                selected_turn_completion
                                    .set(crate::BeamTurnCompletion::ScheduleOut);
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    slot_timing_on.then_some(operand_materialization_elapsed),
                                );
                            }
                            if transaction {
                                // The Yielded value only transports the scoped result
                                // out of the Dispatcher. Settle its actual transaction
                                // outcome at the top of this loop, before dispatch or
                                // scheduling can observe a synthetic stop.
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                continue;
                            }
                        }

                        // Only the original execution outcome can establish a
                        // reduction checkpoint. Later Service settlement and GC
                        // may spend the allowance without admitting that stop.
                        if task.interp.fcalls <= 0
                            && matches!(&iteration_result, Err(InterpError::Yielded { .. }))
                        {
                            selected_turn_completion.set(crate::BeamTurnCompletion::ScheduleOut);
                        }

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
                            stage_cold_retry_effect(&cold_effects, true, &erl_pid, 0);
                        } else if !task.interp.has_active_resident_receive_candidate() {
                            let _ = active_kernel.complete_receive_removal_service();
                        }

                        #[cfg(all(feature = "beam", feature = "test-observability"))]
                        crate::effect_counters::record_stop(&iteration_result);
                        match iteration_result {
                            Err(
                                error @ (InterpError::OperandMaterializationRequested { .. }
                                | InterpError::ListDeconstructionRequested { .. }
                                | InterpError::TupleElementProjectionRequested { .. }
                                | InterpError::UpdateRecordMaterializationRequested {
                                    ..
                                }
                                | InterpError::PersistentTermSettlementRequested { .. }
                                | InterpError::EtsSettlementRequested { .. }
                                | InterpError::SelectValMaterializationRequested { .. }
                                | InterpError::PutRecordMaterializationRequested { .. }
                                | InterpError::ModuleInfoMaterializationRequested { .. }),
                            ) => {
                                let request = selected_simple_materialization_request(error);
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                match settle_running_non_send_materialization(
                                    &mut active_kernel,
                                    task,
                                    &mut heap_scope,
                                    slot,
                                    request,
                                ) {
                                    #[cfg(feature = "scoped-transaction-jit")]
                                    PendingResidentMaterializationAttempt::BeamSendContinue => {
                                        unreachable!("this materialization is not a BEAM send")
                                    }
                                    PendingResidentMaterializationAttempt::Installed => {
                                        continue;
                                    }
                                    PendingResidentMaterializationAttempt::Retry(request) => {
                                        task.pending_resident_materialization.set(Some(request));
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    PendingResidentMaterializationAttempt::Fatal(error) => {
                                        break (
                                            Err(error),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    _ => unreachable!(
                                        "simple materialization retains its original install outcomes"
                                    ),
                                }
                            }
                            Err(InterpError::LexicalSemanticWorkspaceRequested {
                                resume_ip: _,
                            }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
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
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_retry_effect(&cold_effects, false, &erl_pid, attempt);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(InterpError::LexicalSemanticRootRequested {
                                resume_ip: _,
                                mut admission,
                            }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let fulfilled = active_kernel
                                    .fulfill_running_lexical_semantic_root(
                                        task,
                                        &heap_scope,
                                        &mut admission,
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
                                // The read loan ended and this exact root committed.
                                // A zero-charge admission still binds a new semantic
                                // role. Bound those transitions across this invocation
                                // while preserving the canonical reduction budget.
                                if !allocation_retry && task.interp.fcalls > 0 {
                                    if task.interp.fcalls < pre_iteration_fcalls {
                                        lexical_semantic_read_used = false;
                                        continue;
                                    }
                                    if task.interp.fcalls == pre_iteration_fcalls
                                        && zero_charge_lexical_root_admissions < 128
                                    {
                                        zero_charge_lexical_root_admissions += 1;
                                        lexical_semantic_read_used = false;
                                        continue;
                                    }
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
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_retry_effect(&cold_effects, false, &erl_pid, attempt);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(InterpError::LexicalSemanticService {
                                resume_ip: _,
                                allocation_retry,
                            }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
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
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_retry_effect(&cold_effects, false, &erl_pid, attempt);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(InterpError::SelectedTraceSemanticService {
                                resume_ip: _,
                                allocation_retry,
                            }) => {
                                if task.interp.has_retained_native_callers() {
                                    task.materialize_native_frames(&mut heap_scope);
                                    slot.restore_default_message_wakes(iteration_wakeups);
                                    slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                    if let Some(elapsed) = iteration_elapsed {
                                        operand_materialization_elapsed += elapsed;
                                    }
                                    continue;
                                }
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let allocation_retry = if let Some(request) =
                                    task.interp.selected_call_trace_source_request()
                                {
                                    match active_kernel.settle_running_selected_call_trace_source(
                                        task,
                                        &mut heap_scope,
                                        &request,
                                    ) {
                                        Ok(None) => continue,
                                        Ok(Some(allocation_retry)) => allocation_retry,
                                        Err(failure) => {
                                            break (
                                                Err(InterpError::SelectedCallTraceEmissionFailed(
                                                    failure,
                                                )),
                                                slot.take_default_message_wakes(),
                                                slot.take_default_signal_wakes(),
                                                iteration_elapsed
                                                    .map(|_| operand_materialization_elapsed),
                                            );
                                        }
                                    }
                                } else if let Some(request) =
                                    task.interp.selected_match_spec_source_request()
                                {
                                    match active_kernel.settle_running_selected_match_spec_source(
                                        task,
                                        &mut heap_scope,
                                        &request,
                                    ) {
                                        Ok(None) => continue,
                                        Ok(Some(allocation_retry)) => allocation_retry,
                                        Err(failure) => {
                                            break (
                                                Err(InterpError::SelectedMatchSpecSourceFailed(
                                                    failure,
                                                )),
                                                slot.take_default_message_wakes(),
                                                slot.take_default_signal_wakes(),
                                                iteration_elapsed
                                                    .map(|_| operand_materialization_elapsed),
                                            );
                                        }
                                    }
                                } else {
                                    allocation_retry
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
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_retry_effect(&cold_effects, false, &erl_pid, attempt);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(InterpError::LexicalSemanticFailure(_)) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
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
                                stage_cold_retry_effect(&cold_effects, true, &erl_pid, attempt);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(return_value) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                match active_kernel.advance_running_completed_return(
                                    task,
                                    &mut heap_scope,
                                    return_value,
                                ) {
                                    Ok(Some(detached)) => {
                                        owned_return_value = Some(detached);
                                        break (
                                            Ok(return_value),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    Ok(None) => {
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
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
                            Err(InterpError::GetMapElementsSettlementRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                match active_kernel.install_running_get_map_elements_settlement(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            crate::process_kernel::RunningGetMapElementsSettlement::Installed => {
                                // Root admission can make progress without a debit.
                                // Bound those reentries within this physical slice.
                                if zero_charge_lexical_root_admissions < 128 {
                                    zero_charge_lexical_root_admissions += 1;
                                    continue;
                                }
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningGetMapElementsSettlement::Retry => {
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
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
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                            }
                            Err(InterpError::MapUpdateSettlementRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                match active_kernel.settle_running_map_update(
                            task,
                            &mut heap_scope,
                            request,
                        ) {
                            crate::process_kernel::RunningMapUpdateSettlement::Continue
                                if zero_charge_lexical_root_admissions < 128 =>
                            {
                                zero_charge_lexical_root_admissions += 1;
                                continue;
                            }
                            crate::process_kernel::RunningMapUpdateSettlement::Completed => {
                                task.finish_lexical_semantic_instruction();
                                let _ = active_kernel.complete_lexical_semantic_service();
                                continue;
                            }
                            result @ (crate::process_kernel::RunningMapUpdateSettlement::Continue
                            | crate::process_kernel::RunningMapUpdateSettlement::Retry { .. }) => {
                                let allocation_retry = matches!(result,
                                    crate::process_kernel::RunningMapUpdateSettlement::Retry {
                                        allocation_retry: true,
                                    });
                                let attempt = if allocation_retry {
                                    active_kernel
                                        .lexical_semantic_service_attempt()
                                        .unwrap_or(0)
                                        .saturating_add(1)
                                        .max(1)
                                } else {
                                    0
                                };
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_retry_effect(&cold_effects, false, &erl_pid, attempt);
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
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                            }
                            Err(InterpError::WritableConstructionSettlementRequested {
                                request,
                            }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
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
                                task.pending_resident_materialization.set(Some(
                                    PendingResidentMaterialization::WritableConstruction(request),
                                ));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningWritableConstructionSettlement::RetryException(request) => {
                                task.pending_resident_materialization.set(Some(
                                    PendingResidentMaterialization::WritableConstructionException(
                                        request,
                                    ),
                                ));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningWritableConstructionSettlement::Fatal(failure) => {
                                break (
                                    Err(failure),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                            }
                            Err(InterpError::WritableInitializationRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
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
                                task.pending_resident_materialization.set(Some(
                                    PendingResidentMaterialization::WritableInitialization(request),
                                ));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningWritableInitialization::Fatal(failure) => {
                                break (
                                    Err(failure),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                            }
                            Err(InterpError::ResidentNifInitSettlementRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let attempt = settle_running_pending_nif_init(
                                    &mut active_kernel,
                                    task,
                                    &mut heap_scope,
                                    slot,
                                    request,
                                );
                                let attempt = match attempt {
                                    PendingResidentMaterializationAttempt::Retry(
                                        PendingResidentMaterialization::StatelessBif(request),
                                    ) => settle_running_pending_stateless_bif(
                                        &mut active_kernel,
                                        task,
                                        &mut heap_scope,
                                        slot,
                                        request,
                                    ),
                                    attempt => attempt,
                                };
                                match attempt {
                                    #[cfg(feature = "scoped-transaction-jit")]
                                    PendingResidentMaterializationAttempt::BeamSendContinue => {
                                        unreachable!("this materialization is not a BEAM send")
                                    }
                                    PendingResidentMaterializationAttempt::Installed => continue,
                                    PendingResidentMaterializationAttempt::Retry(request) => {
                                        task.pending_resident_materialization.set(Some(request));
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    PendingResidentMaterializationAttempt::NifInitRetry {
                                        request,
                                        allocation_retry,
                                    } => {
                                        task.pending_resident_materialization.set(Some(
                                            PendingResidentMaterialization::NifInit(request),
                                        ));
                                        if allocation_retry {
                                            active_kernel.process_mut().status =
                                                ProcessStatus::Waiting;
                                            stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::NifInitRetry, &erl_pid);
                                            finish_slot!(RunResult::Waiting(erl_pid));
                                        }
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    PendingResidentMaterializationAttempt::Fatal(error) => {
                                        break (
                                            Err(error),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    _ => unreachable!(
                                        "fresh NIF init retains its original settlement purposes"
                                    ),
                                }
                            }
                            Err(InterpError::SelectedTracePatternSourceRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                match active_kernel.install_running_selected_trace_pattern_source(
                                    task,
                                    &mut heap_scope,
                                    slot.env.as_ref(),
                                    request,
                                ) {
                                    RunningResidentMaterialization::Installed => continue,
                                    RunningResidentMaterialization::Retry(request) => {
                                        task.pending_resident_materialization.set(Some(
                                            PendingResidentMaterialization::TracePatternSource(
                                                request,
                                            ),
                                        ));
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    RunningResidentMaterialization::Fatal(failure) => {
                                        break (
                                            Err(InterpError::SelectedTracePatternSourceFailed(
                                                failure,
                                            )),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                }
                            }
                            Err(InterpError::SelectedCallTraceEmissionRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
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
                                        task.pending_resident_materialization.set(Some(
                                            PendingResidentMaterialization::CallTrace(request),
                                        ));
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    RunningResidentMaterialization::Fatal(failure) => {
                                        break (
                                            Err(InterpError::SelectedCallTraceEmissionFailed(
                                                failure,
                                            )),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                }
                            }
                            Err(InterpError::SelectedSendRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let pending =
                                    crate::task::PendingResidentSend::BeamUnprepared { request };
                                let settlement = {
                                    let _attribution = ProcessSlotAttributionGuard::install(
                                        slot.async_bif_vm_state,
                                        &erl_pid,
                                    );
                                    active_kernel.settle_running_selected_send(
                                        task,
                                        &mut heap_scope,
                                        &mut slot.io.port_table,
                                        pending,
                                    )
                                };
                                match settlement {
                            crate::process_kernel::RunningResidentSendSettlement::PortHome(pending) => {
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::PortHome(pending)));
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::PortHome(erl_pid.clone()));
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            crate::process_kernel::RunningResidentSendSettlement::PrimitivePortConnect(pending) => {
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::PrimitivePortConnect(pending)));
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::Primitive(erl_pid.clone()));
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamContinue,
                            ) => {
                                #[cfg(feature = "scoped-transaction-jit")]
                                if !active_kernel.process().is_gc_desired(&heap_scope.observation(), task.interp.stack_words) {
                                    completed_source.set(task.interp.completed_transaction_source().map(|source| (source, false)));
                                }
                                continue;
                            },
                            crate::process_kernel::RunningResidentSendSettlement::Installed(
                                crate::task::PendingResidentSendOutcome::BeamYield,
                            ) => {
                                if active_kernel.process().status == ProcessStatus::TrapWaiting
                                    && active_kernel.process().pending_trap.is_some()
                                {
                                    finish_slot!(RunResult::Waiting(erl_pid));
                                }
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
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
                                crate::task::PendingResidentSendOutcome::NativeRequestComplete { .. }
                                | crate::task::PendingResidentSendOutcome::NativeFiber(_),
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
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::Send(pending)));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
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
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                            }
                            Err(InterpError::RuntimeDebuggerSendRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let pending =
                                    crate::task::PendingResidentSend::RuntimeDebuggerUnprepared {
                                        request,
                                    };
                                let settlement = {
                                    let _attribution = ProcessSlotAttributionGuard::install(
                                        slot.async_bif_vm_state,
                                        &erl_pid,
                                    );
                                    active_kernel.settle_running_selected_send(
                                        task,
                                        &mut heap_scope,
                                        &mut slot.io.port_table,
                                        pending,
                                    )
                                };
                                match settlement {
                            crate::process_kernel::RunningResidentSendSettlement::PrimitivePortConnect(_) | crate::process_kernel::RunningResidentSendSettlement::PortHome(_) => unreachable!("runtime debugger sends cannot prepare primitive bang connect"),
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
                                crate::task::PendingResidentSendOutcome::NativeRequestComplete { .. }
                                | crate::task::PendingResidentSendOutcome::NativeFiber(_),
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
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::Send(pending)));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            crate::process_kernel::RunningResidentSendSettlement::Fatal(failure) => {
                                break (
                                    Err(InterpError::SelectedSendFailed(failure)),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                        }
                            }
                            Err(InterpError::ResidentReceiveRemovalRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let pending =
                                    crate::task::PendingResidentReceiveRemoval::Unprepared {
                                        request,
                                    };
                                match active_kernel.settle_running_resident_receive_removal(
                                    task,
                                    &mut heap_scope,
                                    pending,
                                ) {
                                    RunningResidentMaterialization::Installed => {
                                        let observation = heap_scope.observation();
                                        if active_kernel
                                            .process()
                                            .is_gc_desired(&observation, task.interp.stack_words)
                                        {
                                            task.interp.bump_leave_reductions(5);
                                        }
                                        continue;
                                    }
                                    RunningResidentMaterialization::Retry(pending) => {
                                        let attempt = active_kernel
                                            .receive_removal_service_attempt()
                                            .unwrap_or(0)
                                            .saturating_add(1)
                                            .max(1);
                                        stage_cold_retry_effect(&cold_effects, true, &erl_pid, attempt);
                                        task.pending_resident_materialization.set(Some(
                                            PendingResidentMaterialization::ReceiveRemoval(pending),
                                        ));
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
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
                                task.interp.abort_resident_receive_candidate();
                                let _ = active_kernel.complete_receive_removal_service();
                                active_kernel.install_running_resident_transaction_failure(
                                    task,
                                    &mut heap_scope,
                                );
                                continue;
                            }
                            Err(InterpError::ResidentExceptionMaterializationRequested {
                                request,
                            }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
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
                            Err(
                                error @ (InterpError::StatelessBifDispatchRequested { .. }
                                | InterpError::StatelessBifSettlementReady { .. }
                                | InterpError::PutListConstructionRequested { .. }
                                | InterpError::PutTupleConstructionRequested { .. }
                                | InterpError::BinaryMatchConstructionRequested { .. }),
                            ) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let mut inline_invocation = None;
                                let request = match error {
                                    InterpError::StatelessBifSettlementReady {
                                        request,
                                        invocation,
                                    } => {
                                        inline_invocation = Some(invocation);
                                        request.restore()
                                    }
                                    InterpError::StatelessBifDispatchRequested { request } => {
                                        request
                                    }
                                    InterpError::PutListConstructionRequested { request } => {
                                        match active_kernel.settle_running_put_list(
                                            task,
                                            &mut heap_scope,
                                            request,
                                        ) {
                                            Ok(None) => continue,
                                            Ok(Some(request)) => request,
                                            Err(error) => {
                                                break (
                                                    Err(error),
                                                    slot.take_default_message_wakes(),
                                                    slot.take_default_signal_wakes(),
                                                    iteration_elapsed
                                                        .map(|_| operand_materialization_elapsed),
                                                );
                                            }
                                        }
                                    }
                                    InterpError::PutTupleConstructionRequested { request } => {
                                        match active_kernel.settle_running_put_tuple(
                                            task,
                                            &mut heap_scope,
                                            request,
                                        ) {
                                            Ok(None) => continue,
                                            Ok(Some(request)) => request,
                                            Err(error) => {
                                                break (
                                                    Err(error),
                                                    slot.take_default_message_wakes(),
                                                    slot.take_default_signal_wakes(),
                                                    iteration_elapsed
                                                        .map(|_| operand_materialization_elapsed),
                                                );
                                            }
                                        }
                                    }
                                    InterpError::BinaryMatchConstructionRequested { request } => {
                                        match active_kernel.settle_running_bs_match(
                                            task,
                                            &mut heap_scope,
                                            request,
                                        ) {
                                            Ok(None) => continue,
                                            Ok(Some(request)) => request,
                                            Err(error) => {
                                                break (
                                                    Err(error),
                                                    slot.take_default_message_wakes(),
                                                    slot.take_default_signal_wakes(),
                                                    iteration_elapsed
                                                        .map(|_| operand_materialization_elapsed),
                                                );
                                            }
                                        }
                                    }
                                    _ => unreachable!("selected construction or stateless request"),
                                };
                                let materialization = {
                                    let _attribution = ProcessSlotAttributionGuard::install(
                                        slot.async_bif_vm_state,
                                        &erl_pid,
                                    );
                                    active_kernel
                                        .install_running_resident_stateless_bif_with_invocation(
                                            task,
                                            &mut heap_scope,
                                            slot.env.as_ref(),
                                            &slot.env.bifs.bif_table,
                                            request,
                                            inline_invocation,
                                        )
                                };
                                match materialization {
                                    RunningResidentMaterialization::Installed => continue,
                                    RunningResidentMaterialization::Retry(request) => {
                                        task.pending_resident_materialization.set(Some(
                                            PendingResidentMaterialization::StatelessBif(request),
                                        ));
                                        break (
                                            Err(InterpError::Yielded {
                                                resume_ip: task.interp.ip,
                                            }),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                    RunningResidentMaterialization::Fatal(failure) => {
                                        break (
                                            Err(InterpError::StatelessBifDispatchFailed(failure)),
                                            slot.take_default_message_wakes(),
                                            slot.take_default_signal_wakes(),
                                            iteration_elapsed
                                                .map(|_| operand_materialization_elapsed),
                                        );
                                    }
                                }
                            }
                            Err(InterpError::ProcessBifSettlementReady) => {
                                let completion = task.interp.take_process_bif_completion().expect(
                                    "a ProcessBifSettlementReady stop names its completion",
                                );
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let (call, invocation, effect) = completion.into_parts();
                                #[cfg(feature = "scoped-transaction-jit")]
                                let transaction_successor = call.transaction_successor_source();
                                let is_non_tail_call_ext = call.site()
                                    == dreamvm_interp::ResidentStatelessBifSite::CallExt;
                                match active_kernel.settle_running_process_bif_with_services(
                            task,
                            &mut heap_scope,
                            &slot.env.bifs.process_bif_table,
                            &mut slot.io.port_table,
                            call,
                            invocation,
                            effect,
                            slot.code_service,
                        ) {
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::Continue) => {
                                let observation = heap_scope.observation();
                                if is_non_tail_call_ext
                                    && !task.interp.has_resident_exception()
                                    && !task.interp.is_direct_tail_return_pending()
                                    && active_kernel.process().is_gc_desired(
                                        &observation,
                                        task.interp.stack_words,
                                    )
                                {
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        iteration_elapsed.map(|_| operand_materialization_elapsed),
                                    );
                                }
                                #[cfg(feature = "scoped-transaction-jit")]
                                if !active_kernel.process().is_gc_desired(&observation, task.interp.stack_words)
                                    && transaction_successor.is_some()
                                    && transaction_successor == task.interp.completed_transaction_source()
                                {
                                    completed_source.set(transaction_successor.map(|source| (source, false)));
                                }
                                continue;
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::SchedulerOnline {
                                pending, prepared,
                            }) => {
                                task.pending_resident_materialization.set(Some(
                                    PendingResidentMaterialization::SchedulerOnline(pending),
                                ));
                                active_kernel.process_mut().status = ProcessStatus::Waiting;
                                // Original call custody and stopped disposition precede
                                // publishing the transition or waking any worker.
                                prepared.publish();
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::NativeSpawn(pending)) => {
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::NativeSpawn(pending)));
                                active_kernel.process_mut().status = ProcessStatus::Waiting;
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::RootlessTraceCallback, &erl_pid);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::LocalSpawn(pending)) => {
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::LocalSpawn(pending)));
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::RootlessTraceCallback, &erl_pid);
                                finish_slot!(RunResult::Yielded(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::ProcessInfoProbe(pending)) => {
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::ProcessInfoProbe(pending)));
                                active_kernel.process_mut().status = ProcessStatus::Waiting;
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::ProcessInfoProbe, &erl_pid);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::NameRegistry(pending)) => {
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::NameRegistry(pending)));
                                finish_slot!(RunResult::Yielded(erl_pid));
                            }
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
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::CallbackApply(request)) => {
                                post_effect = PostBeamSlotEffect::CallbackApply { pid: erl_pid.clone(), request };
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::MailboxAwait {
                                call,
                                start,
                            }) => {
                                let pending = active_kernel
                                    .seed_running_selected_mailbox_await_start(call, start);
                                task.pending_resident_materialization.set(Some(
                                    PendingResidentMaterialization::MailboxAwaitStart(pending),
                                ));
                                break (
                                    Err(InterpError::Yielded {
                                        resume_ip: task.interp.ip,
                                    }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::Yield) => {
                                finish_slot!(RunResult::Yielded(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::Service {
                                resume_ip, retire_sources,
                            }) => {
                                if retire_sources
                                    && is_non_tail_call_ext
                                    && !task.interp.has_resident_exception()
                                    && !task.interp.is_direct_tail_return_pending()
                                    && active_kernel.process().is_gc_desired(
                                        &heap_scope.observation(),
                                        task.interp.stack_words,
                                    )
                                {
                                    // Retire the withdrawn sources outside the lease first.
                                    // The existing GC seat resumes the ordinary post-call
                                    // epilogue before another instruction can execute.
                                    let seat = gc_retry_seat.as_mut().expect("an admitted GC seat");
                                    assert!(seat[0].is_none(), "one GC purpose owns the seat");
                                    seat[0] = Some(PendingGc::PostDispatch(PendingPostDispatchGc {
                                        generation: active_kernel.schedule_directory_generation(),
                                        result: Some(Err(InterpError::Yielded { resume_ip })),
                                        owned_return_value: None,
                                        post_effect: PostBeamSlotEffect::None,
                                        on_load_returned: false,
                                        selected_native_fiber_wait: false,
                                        state: None,
                                    }));
                                    assert!(active_kernel.gc_seat_mut().is_none());
                                    *active_kernel.gc_seat_mut() = gc_retry_seat.take();
                                }
                                let stop = if retire_sources {
                                    InterpError::ResidentSourceRetirementRequired { resume_ip }
                                } else {
                                    InterpError::Yielded { resume_ip }
                                };
                                break (
                                    Err(stop),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::DirectProcessBifYield {
                                resume_ip,
                            }) => {
                                selected_turn_completion.set(crate::BeamTurnCompletion::ScheduleOut);
                                break (
                                    Err(InterpError::Yielded { resume_ip }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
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
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let handle = tokio::runtime::Handle::try_current().ok();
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
                                let profile_mfa =
                                    selected_profile_mfa_at_ip(module, task.interp.ip);
                                let settlement = {
                                    let _attribution = ProcessSlotAttributionGuard::install(
                                        slot.async_bif_vm_state,
                                        &erl_pid,
                                    );
                                    active_kernel.settle_running_direct_port_call(
                                        task,
                                        &mut heap_scope,
                                        &mut slot.io.port_table,
                                        handle.as_ref(),
                                        &slot.env.vm_registries,
                                        &mut *slot.pending_profile_events,
                                        profile_mfa,
                                        request,
                                    )
                                };
                                match settlement {
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::ClassicDatagram(pending)) => {
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::ClassicDatagram(pending)));
                                finish_slot!(RunResult::Yielded(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::PrimitivePortConnect(pending)) => {
                                task.pending_resident_materialization.set(Some(PendingResidentMaterialization::PrimitivePortConnect(pending)));
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::Primitive(erl_pid.clone()));
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::PortHome(pending)) => {
                                task.pending_resident_materialization.set(Some(
                                    PendingResidentMaterialization::PortHome(pending)));
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::PortHome(erl_pid.clone()));
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::ClassicBirth(pending)) => {
                                task.pending_resident_materialization.set(Some(
                                    PendingResidentMaterialization::ClassicBirth(pending)));
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = process.busy_port_wait.is_none() && process.pending_trap.is_none();
                                stage_cold_classic_birth_callback(&cold_effects, SelectedClassicPostlease::Birth(erl_pid.clone()));
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::Retry { request }) => {
                                if task.interp.park_direct_port_request(request).is_err() {
                                    task.interp.cancel_direct_port_source();
                                    active_kernel.install_running_resident_transaction_failure(task, &mut heap_scope);
                                    continue;
                                }
                                break (
                                    Err(InterpError::Yielded { resume_ip: task.interp.ip }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
                                    iteration_elapsed.map(|_| operand_materialization_elapsed),
                                );
                            }
                            Ok(crate::process_kernel::RunningSelectedPortSettlement::RootlessTrace(pending)) => {
                                task.pending_resident_materialization.set(Some(
                                    PendingResidentMaterialization::RootlessTrace(pending)));
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::RootlessTraceCallback, &erl_pid);
                                finish_slot!(RunResult::Yielded(erl_pid));
                            }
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
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                let resume_target = active_kernel
                                    .process()
                                    .pending_selected_introspect_requires_resume();
                                let observed_status = active_kernel
                                    .process()
                                    .pending_selected_introspect_observed_status()
                                    .expect(
                                        "accepted introspection retains its pre-service holder",
                                    );
                                let current_slot_spent = task
                                    .reduction_accounting
                                    .current_spent(task.interp.current_slot_reductions());
                                match active_kernel
                            .complete_running_selected_introspect(
                                &slot.env.bifs.process_bif_table,
                                task,
                                &mut heap_scope,
                                Some(&slot.io.port_table),
                                current_slot_spent,
                            )
                        {
                            Ok(Some(completion)) => {
                                cold_effects
                                    .borrow_mut()
                                    .get_or_insert_with(ColdPostSlotEffects::alloc_boxed)
                                    .introspect_retirement = Some((erl_pid.clone(), completion));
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
                                // Introspection keeps the same original receipt
                                // and wake owner as slot-entry target service.
                                if active_kernel.required_inbox_prefix_ready()
                                    || !active_kernel.process().pending_introspect_is_empty()
                                {
                                    stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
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
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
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
                                    stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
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
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                // The boxed request remains at the exact Inbox front.
                                // Park this user slice while the purpose-bound Service
                                // nomination retries both holder reservations.
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(InterpError::ResidentInternalSystemTaskAdmissionFailed) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                // The boxed task remains at the exact Inbox front.
                                // Park the user slice while the purpose-bound Service
                                // nomination retries holder reservation.
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(InterpError::ResidentInternalSystemTaskServiceBoundary) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                // The accepted internal CPC is the exact signal-stream
                                // cutoff. Park before user code and service it before a
                                // later public system-task suffix can be admitted.
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(InterpError::ResidentSignalServiceBoundary) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                // The interpreter only observed that the resident
                                // signal prefix is nonempty. Restore the resident and
                                // nominate its owner Service before the same IP may be
                                // dispatched again; no signal payload or mailbox token
                                // crosses this boundary.
                                let process = active_kernel.process_mut();
                                process.status = ProcessStatus::Waiting;
                                process.synchronous_port_call = true;
                                stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                                finish_slot!(RunResult::Waiting(erl_pid));
                            }
                            Err(InterpError::ResidentExceptionUnwindRequested { request }) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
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
                                    task.pending_resident_materialization.set(Some(
                                        PendingResidentMaterialization::ExceptionFrom(
                                            crate::task::PendingResidentExceptionFromSequence::caught(
                                                erl_pid.clone(),
                                                terminal,
                                            ),
                                        ),
                                    ));
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        iteration_elapsed
                                            .map(|_| operand_materialization_elapsed),
                                    );
                                }
                            },
                            Ok(dreamvm_interp::ResidentExceptionUnwindDisposition::Uncaught(
                                terminal,
                            )) => {
                                if terminal.has_exception_from_marks() {
                                    task.pending_resident_materialization.set(Some(
                                        PendingResidentMaterialization::ExceptionFrom(
                                            crate::task::PendingResidentExceptionFromSequence::uncaught(
                                                erl_pid.clone(),
                                                terminal,
                                            ),
                                        ),
                                    ));
                                    break (
                                        Err(InterpError::Yielded {
                                            resume_ip: task.interp.ip,
                                        }),
                                        slot.take_default_message_wakes(),
                                        slot.take_default_signal_wakes(),
                                        iteration_elapsed
                                            .map(|_| operand_materialization_elapsed),
                                    );
                                }
                                break (
                                    Err(InterpError::ResidentExceptionUncaughtReady { terminal }),
                                    slot.take_default_message_wakes(),
                                    slot.take_default_signal_wakes(),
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
                                task.materialize_native_frames(&mut heap_scope);
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                continue;
                            }
                            Err(InterpError::ResidentYieldingBifReady) => {
                                slot.restore_default_message_wakes(iteration_wakeups);
                                slot.restore_default_signal_wakes(iteration_signal_wakeups);
                                if let Some(elapsed) = iteration_elapsed {
                                    operand_materialization_elapsed += elapsed;
                                }
                                // The holder has transferred every argument root to the
                                // continuation. Resume it under this withdrawn slot;
                                // a Yielded step surrenders the scheduler only once the
                                // reduction budget is spent.
                                continue;
                            }
                            other => {
                                break (
                                    other,
                                    iteration_wakeups,
                                    iteration_signal_wakeups,
                                    iteration_elapsed
                                        .map(|elapsed| operand_materialization_elapsed + elapsed),
                                );
                            }
                        };
                    };

                    (result.map(|_| ()), wakeups, signal_wakeups, slot_elapsed)
                };

                if matches!(
                    &result,
                    Err(InterpError::WaitingForMessage { .. }
                        | InterpError::WaitingForTimeout { .. }
                        | InterpError::Trapped { .. }
                        | InterpError::Hibernate { .. }
                        | InterpError::ModuleActivationPending { .. }
                        | InterpError::CallablePurgePending { .. }
                        | InterpError::ModuleNotLoaded { .. })
                ) {
                    selected_turn_completion.set(crate::BeamTurnCompletion::ScheduleOut);
                }
                let result = match result {
                    Err(InterpError::SelectedSendOptionsPending { resume_ip }) => {
                        Err(InterpError::Yielded { resume_ip })
                    }
                    result => result,
                };
                let result = match result {
                    Err(InterpError::NativeLocalCallEntryRequested(request)) => {
                        assert_ne!(
                            request.entry_mode(),
                            dreamvm_interp::NativeLocalCallEntryMode::Direct,
                            "Direct entry stays in the original Dispatcher slot"
                        );
                        cold_effects
                            .borrow_mut()
                            .get_or_insert_with(ColdPostSlotEffects::alloc_boxed)
                            .native_step = Some(request);
                        Err(InterpError::Yielded {
                            resume_ip: task.interp.ip,
                        })
                    }
                    other => other,
                };
                if cold_effects.borrow().as_deref().is_some_and(|cold| {
                    cold.native_step.is_some() || cold.native_retirement.is_some()
                }) {
                    assert!(!active_kernel.has_selected_terminal());
                    assert!(!resuming_gc);
                    assert!(matches!(&post_effect, PostBeamSlotEffect::None));
                    slot.restore_default_message_wakes(wakeups);
                    slot.restore_default_signal_wakes(signal_wakeups);
                    if let Some(seat) = gc_retry_seat.take() {
                        slot.pending_profile_events.restore_gc_retry_seat(seat);
                    }
                    let mut cold_guard = cold_effects.borrow_mut();
                    let cold = cold_guard
                        .as_deref_mut()
                        .expect("checked cold effects exist");
                    let slot_steps = cold
                        .native_step
                        .as_ref()
                        .map(|request| request.slot_steps())
                        .or_else(|| {
                            cold.native_retirement
                                .as_ref()
                                .map(|(_, _, steps)| *steps)
                        })
                        .unwrap_or_else(|| slot_steps.get());
                    cold.next_same_slot = Some((
                        erl_pid.clone(),
                        active_kernel.schedule_resident_address(),
                        schedule_trace_armed,
                        resuming_slot
                            .as_ref()
                            .map_or(std::time::Duration::ZERO, |state| state.3)
                            + slot_elapsed.unwrap_or_default(),
                        slot_steps,
                        zero_charge_lexical_root_admissions,
                        pre_long_schedule_mfa.clone(),
                    ));
                    restore_origin.set(true);
                    return (RunResult::Yielded(erl_pid), post_effect);
                }
                if let Err(InterpError::ResidentSourceRetirementRequired { resume_ip }) = &result {
                    assert!(
                        !active_kernel.has_selected_terminal(),
                        "a cleanup stop cannot bypass a selected terminal"
                    );
                    assert!(!resuming_gc, "GC retains its own result transaction");
                    assert!(
                        matches!(&post_effect, PostBeamSlotEffect::None),
                        "cleanup continuation carries no terminal source owner"
                    );
                    task.interp.ip = *resume_ip;
                    slot.restore_default_message_wakes(wakeups);
                    slot.restore_default_signal_wakes(signal_wakeups);
                    let retirement = task
                        .interp
                        .take_resident_code_mutation_retirement()
                        .expect("the cleanup stop retains its exact immutable cohort");
                    let mut cold_guard = cold_effects.borrow_mut();
                    let cold = cold_guard.get_or_insert_with(ColdPostSlotEffects::alloc_boxed);
                    assert!(cold.nif_init_retirement.is_none());
                    cold.nif_init_retirement = Some((erl_pid.clone(), retirement));
                    if let Some(seat) = gc_retry_seat.take() {
                        slot.pending_profile_events.restore_gc_retry_seat(seat);
                    }
                    let prior_elapsed = resuming_slot
                        .as_ref()
                        .map_or(std::time::Duration::ZERO, |state| state.3);
                    cold.next_same_slot = Some((
                        erl_pid.clone(),
                        active_kernel.schedule_resident_address(),
                        schedule_trace_armed,
                        prior_elapsed + slot_elapsed.unwrap_or_default(),
                        slot_steps.get(),
                        zero_charge_lexical_root_admissions,
                        pre_long_schedule_mfa.clone(),
                    ));
                    #[cfg(feature = "scoped-transaction-jit")]
                    retiring_completed_source.set(
                        completed_source
                            .take()
                            .and_then(|(source, ready_only)| (!ready_only).then_some(source)),
                    );
                    restore_origin.set(true);
                    return (RunResult::Yielded(erl_pid), post_effect);
                }
                let slot_elapsed = slot_elapsed.map(|elapsed| {
                    elapsed
                        + resuming_slot
                            .as_ref()
                            .map_or(std::time::Duration::ZERO, |state| state.3)
                });
                #[cfg(feature = "test-observability")]
                {
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    slot.authority_observation
                        .record_schedule_boundary(x_extent, y_extent);
                }
                if !resuming_gc {
                    let _post_slot_trace_flags = task.interp.trace_flags;
                    let post_slot_ip = task.interp.ip;

                    let post_long_schedule_mfa = long_schedule_timing_on.then(|| {
                        let module = task
                            .interp
                            .current_dispatch_activated_module()
                            .unwrap_or(task.module.as_ref());
                        selected_system_monitor_mfa_at_ip(module, post_slot_ip)
                    });
                    dreamvm_bif_erlang::msacc::HomePhaseScope::set_current_phase(
                        dreamvm_bif_erlang::msacc::MsaccState::Other,
                    );

                    // Fold the original interpreter's visible slot receipt once.
                    // Virtual send work shortens the slot but is excluded from
                    // process and statistics readouts. Its signed adjustment
                    // also retains completed ordinary overshoot when the virtual
                    // operation restores the normalized zero-budget floor.
                    // Publish this slice before GC and retain the logical
                    // allowance. Exhaustion still owns the eventual MONITOR
                    // publication, including a retained collection retry.
                    finish_turn_classification!();
                    fold_slot_reductions!();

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

                    {
                        let stays_runnable = matches!(
                            result,
                            Err(InterpError::Yielded { .. }
                                | InterpError::InstructionService { .. })
                                | Err(InterpError::OperandMaterializationFailed(_))
                                | Err(InterpError::SelectValMaterializationFailed(_))
                        );
                        if !stays_runnable && task.profile_runnable {
                            task.profile_runnable = false;
                            if let Some(event) =
                                dreamvm_bif_erlang::system_profile::selected_runnable_process_event(
                                    &slot.env.vm_registries,
                                    false,
                                    || {
                                        let module = task
                                            .interp
                                            .current_dispatch_activated_module()
                                            .unwrap_or(task.module.as_ref());
                                        let mfa =
                                            selected_profile_mfa_at_ip(module, task.interp.ip);
                                        (erl_pid.clone(), mfa)
                                    },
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

                    // system_monitor({long_schedule, N}) hook.
                    //
                    // Emit `{monitor, Pid, long_schedule, [{timeout,T},{in,{M,F,A}},{out,{M2,F2,A2}}]}`
                    // when the wall-clock slot time exceeds the configured threshold.
                    //
                    // OTP: `check_monitor_long_schedule` in `beam_common.c:347` checks
                    // `erts_system_monitor_long_schedule` after each process context-out.
                    // The `in_fp` / `out_fp` MFA pointers are used for `{in,...}/{out,...}`;
                    // DREAM captures `in` at schedule-in and `out` at schedule-out.
                    if let Some(elapsed) = long_schedule_timing_on.then_some(slot_elapsed).flatten() {
                        emit_slot_long_schedule(
                            &slot.env.vm_registries,
                            active_kernel.identity_domain(),
                            active_kernel.system_monitor_sender(),
                            &erl_pid,
                            elapsed,
                            &pre_long_schedule_mfa,
                            &post_long_schedule_mfa,
                        );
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

                    if dreamvm_bif_erlang::trace::system_monitor_msgq_edges_on(
                        &slot.env.vm_registries,
                    ) || active_kernel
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
                                        active_kernel.system_monitor_sender(),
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
                        && active_kernel
                            .with_process(&erl_pid, |proc| {
                                (proc.pending_message_len() as u64) >= cap
                                    && !matches!(proc.status, ProcessStatus::Exiting(_))
                            })
                            .unwrap_or(false);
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

                        let reason = slot.build_pending_work_overflow_reason(
                            &mut active_kernel,
                            task,
                            &mut heap_scope,
                            erly_symbols::Atom::from_utf8(b"message_queue_overflow")
                                .expect("static atom is valid UTF-8"),
                            i64::from(limit.expect("positive cap has a checked limit")),
                        );
                        if let Some(reason) = reason {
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
            ;
                    // Hand the drained (empty, capacity-preserved) buffer back to the
                    // per-scheduler scratch so the next slot's `ProcessBifCtx` reuses it.
                    slot.restore_default_message_wakes(wakeups);
                    slot.restore_default_signal_wakes(signal_wakeups);
                }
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
                let heap_capacity_request = match saved_gc_state.as_ref() {
                    Some(PendingPostDispatchGcState::BeforeCollection {
                        heap_capacity_request,
                        ..
                    }) => *heap_capacity_request,
                    None => dreamvm_gc::take_young_capacity_request(),
                };
                // Ordinary in-slot allocation can cross the combined heap/stack
                // boundary without carrying a future instruction reservation. In
                // particular, the physical young heap may still be below its limit
                // while the current Y stack and OTP guard consume the remaining
                // words. Preserve that pressure edge after consuming any explicit
                // request so the boundary collector cannot mistake it for a plain
                // reduction-budget yield and immediately re-run the same process.
                let allocation_pressure = match saved_gc_state.as_ref() {
                    Some(PendingPostDispatchGcState::BeforeCollection {
                        allocation_pressure,
                        ..
                    }) => *allocation_pressure,
                    None => dreamvm_gc::young_alloc_pressure(),
                };
                //
                // Set by max_heap_size_do_kill inside the GC block below. Declared here
                // (outside the block) so the max_heap_size kill intercept after the block
                // can read it and drive the exit cascade with reason `killed`.
                let mut max_heap_killed = false;

                {
                    // The moving collector traces the full allocated X and Y
                    // register banks at this slot boundary. Opcode live hints
                    // alone do not qualify roots in every suspended state.

                    let (x_root_extent, y_gc_extent): (usize, usize) =
                        if let Some(PendingPostDispatchGcState::BeforeCollection {
                            x_extent,
                            y_extent,
                            ..
                        }) = saved_gc_state.as_ref()
                        {
                            (*x_extent, *y_extent)
                        } else {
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
                            // not used as the bound with the moving collector.
                            //

                            let effective_hint: Option<u16> = {
                                let _ = live_hint;

                                // None => `gc_x_root_extent` falls back to the full bank.
                                None::<u16>
                            };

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
                            #[allow(unused_variables)]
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
                            // truncating y_stack under the moving collector below.

                            let extent = y_capacity;
                            let y_gc_extent = extent.min(y_capacity);

                            (x_root_extent, y_gc_extent)
                        };

                    let selected_heap_observation = heap_scope.observation();
                    let (retained_snapshot, mut gc_trace, retained_start_info, mut gc_phase) =
                        match saved_gc_state.take() {
                            Some(PendingPostDispatchGcState::BeforeCollection {
                                snapshot,
                                trace,
                                start_info,
                                phase,
                                ..
                            }) => (Some(snapshot), trace, start_info, phase),
                            None => (None, None, None, None),
                        };
                    let gc_snapshot: RunningGcSnapshot = if let Some(snapshot) = retained_snapshot {
                        snapshot
                    } else {
                        active_kernel
                            .with_process(&erl_pid, |p| RunningGcSnapshot {
                                contiguous_young_before_gc: selected_heap_observation
                                    .young_contiguous_len,

                                young_limit: selected_heap_observation.young_limit,

                                binary_vheap_full: selected_heap_observation.bin_vheap
                                    > selected_heap_observation.bin_vheap_size,

                                cold_allocation_pressure: selected_heap_observation
                                    .cold_allocation_pressure,

                                received_fragment_words: p.inbox.received_fragment_words(),

                                gc_request: p.flags.gc_request,
                                // Masked by `sensitive` so the `gc_minor/major` trace
                                // events are suppressed for a sensitive process, matching
                                // OTP's collapsed `all_trace_flags`.
                                trace_flags: p.flags.effective_trace_flags(),

                                max_heap_size: p.flags.max_heap_size,

                                max_heap_size_kill: p.flags.max_heap_size_kill,

                                max_heap_size_error_logger: p.flags.max_heap_size_error_logger,

                                max_heap_size_include_shared_binaries: p
                                    .flags
                                    .max_heap_size_include_shared_binaries,

                                min_heap_size: p.flags.min_heap_size,

                                message_queue_data_off_heap: p.message_queue_data_off_heap(),
                            })
                            .unwrap_or_default()
                    };

                    // Chain B trace + system_monitor hooks both need state from inside
                    // the `proc` borrow but consumed OUTSIDE it (since `emit_gc_event`
                    // needs the outer slot driver, conflicting with `&mut Process`).
                    // Read trace state before, and use a Cell + plain mutables to
                    // surface GC results after the block.
                    // OTP: `trace_gc(p, am_gc_*_start, ...)` fires BEFORE the GC
                    // sweep (erl_trace.c:1439).  DREAM emits the start event here,
                    // before the proc borrow block that runs the collection, so
                    // tracer processes observe the correct causal ordering: start
                    // arrives before the GC pause, end arrives after.
                    //
                    // `will_gc` exactly mirrors the later boundary decision so the
                    // start/end pair stays balanced. The sole heap observation
                    // reads physical occupancy without copying inventory roots.

                    dreamvm_gc::set_stack_words(task.interp.stack_words);
                    let geometry = dreamvm_gc::OtpHeapGeometry::new(
                        gc_snapshot.young_limit,
                        selected_heap_observation.max_heap_old_limit,
                        gc_snapshot.contiguous_young_before_gc,
                        task.interp.stack_words,
                        selected_heap_observation.old_len,
                        gc_snapshot.received_fragment_words,
                    );
                    let predicted_heap_full = geometry.should_collect_minor(0)
                        || gc_snapshot.received_fragment_words
                            > gc_snapshot
                                .young_limit
                                .saturating_sub(geometry.young_occupancy())
                        || (gc_snapshot.max_heap_size.is_some()
                            && gc_snapshot.received_fragment_words > 0
                            && geometry
                                .young_occupancy()
                                .saturating_add(geometry.old_used)
                                .saturating_add(geometry.fragment_words)
                                > gc_snapshot.max_heap_size.unwrap_or(usize::MAX));

                    // OTP fullsweep_after selects the kind of a requested GC;
                    // it does not request collection on an allocation-free slot.
                    let will_gc = !heap_scope.is_encode_fenced()
                        && !active_kernel.process().has_pending_owned_system_task_ids()
                        && should_collect_at_boundary(
                            predicted_heap_full,
                            allocation_pressure || gc_snapshot.cold_allocation_pressure,
                            gc_snapshot.gc_request.is_some(),
                            heap_capacity_request.is_some(),
                            gc_snapshot.binary_vheap_full,
                        );
                    // Qualified cold occupancy and the original mature prefix
                    // are scanned only once collection is actually requested.
                    // Post-sweep survivor counts cannot decide old-block space.
                    let stopped_heap_words = will_gc.then(|| heap_scope.collection_heap_words());
                    // OTP starts Minor before testing Old free space. The
                    // complete inventory selects any later Full fallback.
                    let explicit_major = matches!(
                        gc_snapshot.gc_request,
                        Some(dreamvm_process::GcRequest::Major)
                    );
                    let major_sweep = explicit_major
                        || selected_heap_observation.minor_gcs
                            >= selected_heap_observation.max_minor_gcs;

                    let trace_heap_before = stopped_heap_words
                        .map_or(selected_heap_observation, |words| {
                            selected_heap_observation.with_heap_words(words)
                        });
                    let start_info = retained_start_info.or_else(|| {
                        (gc_snapshot.trace_flags & dreamvm_trace::flags::TRACE_GC == 0).then(|| {
                            selected_gc_trace_info(
                                trace_heap_before,
                                task.interp.stack_words,
                                heap_capacity_request
                                    .map_or(0, |request| request.additional_words()),
                            )
                        })
                    });
                    macro_rules! retain_gc_before_collection {
                        () => {{
                            retain_post_dispatch_gc(
                                gc_retry_seat.as_mut().expect("an admitted GC seat"),
                                active_kernel.schedule_directory_generation(),
                                result,
                                owned_return_value,
                                post_effect,
                                on_load_returned,
                                selected_native_fiber_wait,
                                gc_snapshot,
                                x_root_extent,
                                y_gc_extent,
                                allocation_pressure,
                                heap_capacity_request,
                                gc_trace,
                                start_info,
                                gc_phase,
                            );
                            *active_kernel.gc_seat_mut() = gc_retry_seat.take();
                            task.pending_schedule_in =
                                Some(active_kernel.schedule_directory_generation());
                            schedule_trace_armed = false;
                            active_kernel.process_mut().status = ProcessStatus::Runnable;
                            post_effect = PostBeamSlotEffect::None;
                            finish_slot!(RunResult::Yielded(erl_pid));
                        }};
                    }

                    let gc_timing_on = will_gc
                        && dreamvm_bif_erlang::trace::system_monitor_gc_on(&slot.env.vm_registries);
                    let gc_start = gc_timing_on.then(std::time::Instant::now);
                    if will_gc {
                        dreamvm_bif_erlang::msacc::HomePhaseScope::set_current_phase(
                            dreamvm_bif_erlang::msacc::MsaccState::Gc,
                        );
                    }

                    // Updated inside the `proc` borrow via a Cell so the `emit_gc_event`
                    // path can read it after the borrow releases.
                    let did_gc_cell = std::cell::Cell::new(false);
                    // Charge the reduction cost of this slot's collection,
                    // carried out of the GC closure (which borrows `proc.heap`) so
                    // it can be charged to `proc.reductions` once that borrow
                    // releases.
                    let gc_reds_cell = std::cell::Cell::new(0usize);
                    let gc_reclaimed_cell = std::cell::Cell::new(0usize);
                    let gc_trace_after = std::cell::Cell::new(None);
                    // system_monitor hook state, populated inside the proc borrow and
                    // consumed after. `gc_elapsed` is nanosecond-precision so the
                    // long_gc threshold comparison works for sub-ms GCs.
                    let mut gc_did_run = false;
                    let mut gc_elapsed = std::time::Duration::ZERO;
                    let gc_heap_young: usize;
                    let gc_heap_old: usize;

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
                    // collector counts and admits roots only when the physical
                    // boundary predicate requests collection.
                    // The original request remains armed while marks or trace
                    // publication are retained. Only completion or limit refusal
                    // consumes it; queued arrivals cannot mutate this purpose.
                    if will_gc {
                        use PendingSelectedGcPhase as Phase;
                        if gc_phase.is_none() {
                            let kind = if major_sweep {
                                dreamvm_term::RegionSetCollectionKind::Full
                            } else {
                                dreamvm_term::RegionSetCollectionKind::Minor
                            };
                            let request = dreamvm_gc::ProcessRegionCollectionRequest {
                                kind,
                                min_heap_size: gc_snapshot.min_heap_size,
                                capacity: dreamvm_gc::ProcessRegionCollectionCapacity::new(
                                    task.interp
                                        .stack_words
                                        .saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS),
                                    heap_capacity_request
                                        .map_or(0, |request| request.reserved_words()),
                                    heap_capacity_request
                                        .map_or(0, |request| request.additional_words()),
                                ),
                                max_heap: dreamvm_gc::ProcessRegionMaxHeapPolicy {
                                    limit: gc_snapshot.max_heap_size,
                                    kill: gc_snapshot.max_heap_size_kill,
                                    include_shared_binaries: gc_snapshot
                                        .max_heap_size_include_shared_binaries,
                                    off_heap_mailbox: gc_snapshot.message_queue_data_off_heap,
                                    check_minor_before_full: kind
                                        == dreamvm_term::RegionSetCollectionKind::Full
                                        && !explicit_major
                                        && selected_heap_observation.minor_gcs
                                            < selected_heap_observation.max_minor_gcs,
                                },
                            };
                            gc_phase = Some(
                                if gc_snapshot.trace_flags & dreamvm_trace::flags::TRACE_GC != 0 {
                                    Phase::CaptureStart(request)
                                } else {
                                    Phase::Start(request)
                                },
                            );
                        }
                        loop {
                            let phase = gc_phase
                                .take()
                                .expect("the original running collection retains its phase");
                            // Every edge is prepared and published after restoring
                            // the heap loan. The same empty accepted header proves
                            // that retry must not recapture or replay that edge.
                            let trace_pending = gc_trace.as_ref().is_some_and(|trace| {
                                trace
                                    .prepared
                                    .as_ref()
                                    .is_none_or(|prepared| prepared.cursor != prepared.events.len())
                            });
                            if matches!(&phase, Phase::CaptureStart(_)) || trace_pending {
                                gc_phase = Some(phase);
                                retain_gc_before_collection!();
                            }
                            let admission = match phase {
                                Phase::Start(request) => {
                                    dreamvm_gc::ProcessRegionCollectionAdmission::Prepare(request)
                                }
                                Phase::Admission(admission) => admission,
                                Phase::Max(deferred) => {
                                    if deferred.admission.total_words > deferred.admission.limit
                                        && deferred.admission.kill
                                    {
                                        // Discard only original marks before the
                                        // target's existing terminal owner runs.
                                        drop(deferred);
                                        active_kernel.process_mut().take_gc_request();
                                        max_heap_killed = max_heap_size_do_kill(
                                            active_kernel.process_mut(),
                                            gc_snapshot
                                                .max_heap_size
                                                .expect("an exceeded limit exists"),
                                            &slot.env.atom_table,
                                        );
                                        break;
                                    }
                                    if deferred.stage
                                        == dreamvm_gc::ProcessRegionCollectionAdmissionStage::MinorBeforeFull
                                    {
                                        if let Some(trace) = &mut gc_trace {
                                            let mut minor_end = start_info.expect("captured trace retains start info");
                                            minor_end.values[0] = 0;
                                            minor_end.values[1] = minor_end.values[1]
                                                .saturating_add(deferred.admission.extra_old_words);
                                            trace.finish_collection(minor_end);
                                        }
                                        gc_phase = Some(Phase::MinorEnd(deferred));
                                        continue;
                                    }
                                    dreamvm_gc::ProcessRegionCollectionAdmission::Resume(deferred)
                                }
                                Phase::MinorEnd(deferred) => {
                                    if let Some(trace) = &mut gc_trace {
                                        let mut major_start =
                                            start_info.expect("captured trace retains start info");
                                        major_start.values[1] = major_start.values[1]
                                            .saturating_add(deferred.admission.extra_old_words);
                                        trace.start_major_collection(major_start);
                                    }
                                    gc_phase = Some(Phase::MajorStart(deferred));
                                    continue;
                                }
                                Phase::MajorStart(deferred) => {
                                    dreamvm_gc::ProcessRegionCollectionAdmission::Resume(deferred)
                                }
                                Phase::CaptureStart(_) => unreachable!("capture advances off-loan"),
                                Phase::Cancelled | Phase::Completed { .. } | Phase::Refused => {
                                    unreachable!("a terminal collection cannot resume preparation")
                                }
                            };
                            #[cfg(feature = "test-observability")]
                            let allocation_before = dreamvm_alloc::thread_allocations();
                            let root_plan = plan_running_gc_roots(
                                active_kernel.process(),
                                task,
                                x_root_extent,
                                y_gc_extent,
                            );
                            let authority = task
                                .interp
                                .current_dispatch_literal_semantic_authority()
                                .expect("a running selected dispatch retains lexical authority");
                            #[cfg(feature = "test-observability")]
                            let mut committed_root_report = None;
                            #[allow(
                                clippy::result_large_err,
                                reason = "refusal returns the same affine collection phase without another allocation"
                            )]
                            let outcome = authority
                                .consume(|capability| {
                                    active_kernel.with_running_root_inventory(
                                        task,
                                        x_root_extent,
                                        y_gc_extent,
                                        root_plan,
                                        |term_lease, inventory| {
                                            let mut retained_zero_roots = None;
                                            let outcome = heap_scope.collect_region_roots_with_scratch(
                                                term_lease,
                                                Some(&capability),
                                                admission,
                                                gc_scratch,
                                                |admission| {
                                                    let inventory = inventory.admit(admission)?;
                                                    #[cfg(feature = "test-observability")]
                                                    {
                                                        committed_root_report = Some(inventory.verified_report());
                                                    }
                                                    let excluded = gc_snapshot
                                                        .message_queue_data_off_heap
                                                        .then(|| inventory.selected_mailbox_root_range());
                                                    let (roots, zero_roots, post) =
                                                        inventory.into_process_region_collection_parts();
                                                    retained_zero_roots = Some(zero_roots);
                                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                                        roots, post, excluded,
                                                    ))
                                                },
                                            );
                                            drop(retained_zero_roots);
                                            outcome
                                        },
                                    )
                                })
                                .expect("an active BEAM resident cannot have a native execution owner");
                            match outcome {
                                Err((
                                    admission,
                                    dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                                        dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                                    ),
                                ))
                                | Err((
                                    admission,
                                    dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                                        crate::root_inventory::RootInventoryAdmissionError::Allocation,
                                    ),
                                )) => {
                                    gc_phase = Some(Phase::Admission(admission));
                                    retain_gc_before_collection!();
                                }
                                Err((_, failure)) => {
                                    panic!("the admitted running inventory must collect: {failure:?}")
                                }
                                Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Deferred(deferred)) => {
                                    if deferred.admission.total_words > deferred.admission.limit {
                                        let mut info = start_info.expect("admitted GC retains start info");
                                        info.values[1] =
                                            info.values[1].saturating_add(deferred.admission.extra_old_words);
                                        info.values[2] =
                                            info.values[2].saturating_add(deferred.admission.extra_young_words);
                                        if let Some(trace) = &mut gc_trace {
                                            trace.max_heap_size(info);
                                        }
                                        if gc_snapshot.max_heap_size_error_logger {
                                            tracing::error!(
                                                total_heap_words = deferred.admission.total_words,
                                                limit_words = deferred.admission.limit,
                                                kill = deferred.admission.kill,
                                                "max_heap_size limit reached"
                                            );
                                        }
                                    }
                                    gc_phase = Some(Phase::Max(deferred));
                                }
                                Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Completed(commit)) => {
                                    active_kernel.process_mut().take_gc_request();
                                    let process = active_kernel.process_mut();
                                    process
                                        .inbox
                                        .collection_completed(process.message_queue_data_off_heap());
                                    #[cfg(feature = "test-observability")]
                                    committed_root_report
                                        .expect("a committed collection retains its verified report")
                                        .record_committed_running_collection(
                                            slot.gc_root_observation,
                                            dreamvm_alloc::thread_allocations() - allocation_before,
                                        );
                                    if commit.retirement_incident {
                                        panic!("running collection retired a contained destructor panic");
                                    }
                                    slot.env.vm_registries.gc_accounting.record(commit.reclaimed_words);
                                    gc_reds_cell.set(commit.reduction_cost);
                                    gc_reclaimed_cell.set(commit.reclaimed_words);
                                    if gc_snapshot.trace_flags & dreamvm_trace::flags::TRACE_GC != 0 {
                                        gc_trace_after.set(Some(commit.gc_trace_observation(heap_scope.gc_info_observation())));
                                    }
                                    did_gc_cell.set(true);
                                    break;
                                }
                            }
                        }
                        if let Some(start) = gc_start {
                            gc_elapsed = start.elapsed();
                        }
                        gc_did_run = did_gc_cell.get();
                        dreamvm_bif_erlang::msacc::HomePhaseScope::set_current_phase(
                            dreamvm_bif_erlang::msacc::MsaccState::Other,
                        );
                    }

                    {
                        let proc = active_kernel.process_mut();

                        // GC publishes its cost directly to Process and VM.
                        // A retained live allowance also pays that scaled cost,
                        // acknowledging it so the ordinary fold cannot bill it
                        // again (OTP erl_gc.c::erts_garbage_collect, BUMP_REDS).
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
                            if task.reduction_accounting.open {
                                task.charge_published_reductions(
                                    u32::try_from(scaled).unwrap_or(u32::MAX),
                                );
                            }
                        }

                        // Capture heap sizes for the system_monitor GC hooks below.
                        // Must happen inside this `proc` borrow before the borrow ends.

                        if gc_did_run {
                            let observation = heap_scope.observation();
                            gc_heap_young = observation.young_len;
                            gc_heap_old = observation.old_len;
                        } else {
                            gc_heap_young = 0;
                            gc_heap_old = 0;
                        }
                    }

                    if (did_gc_cell.get() || max_heap_killed)
                        && active_kernel
                            .complete_running_selected_system_gc(task, &mut heap_scope)
                            .is_err()
                    {
                        stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
                    }

                    // A successful system-GC notification is causally after the
                    // collection and its accounting update. `deliver_send` handles
                    // both resident and sibling-owned requesters.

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
                                        && gc_heap_young.saturating_add(gc_heap_old)
                                            >= snap.large_heap
                                    {
                                        let event = SelectedSystemMonitorEvent::LargeHeap {
                                            process: erl_pid.clone(),
                                            young_words: gc_heap_young,
                                            old_words: gc_heap_old,
                                        };
                                        let _ = queue_selected_system_monitor_event(
                                            active_kernel.system_monitor_sender(),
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
                                            active_kernel.system_monitor_sender(),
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

                        // Call emit if a monitor pid is configured, regardless of
                        // threshold values: the threshold checks inside determine
                        // whether each individual message fires.  A threshold of 0
                        // means "fire on any measurable event", so we always call in
                        // and let the inner checks decide.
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

                    if gc_did_run && let Some(mut event) = gc_trace {
                        let after = gc_trace_after
                            .get()
                            .expect("completed GC retains its trace observation");
                        let reclaimed = gc_reclaimed_cell.get();
                        event.finish_collection(selected_gc_trace_info(
                            after,
                            task.interp.stack_words,
                            reclaimed,
                        ));
                        slot.pending_profile_events.push_gc(event);
                        // The existing completed-slot gate keeps the original result
                        // and prepared close behind the end event, including max-heap kill.
                        selected_schedule_out_retained.set(true);
                    } else if let Some(event) = gc_trace {
                        // Accepted Max still owns frozen routes. The existing
                        // postlease FIFO retires it without inventing an End.
                        slot.pending_profile_events.push_gc(event);
                        selected_schedule_out_retained.set(true);
                    }

                    // The moving collector roots the full allocated Y bank.
                    // Suspended caller and catch frames can reactivate latent
                    // slots, so `y_gc_extent` equals the current stack length;
                    // the truncation below preserves all those roots.

                    {
                        task.interp.truncate_suspended_y_roots(y_gc_extent);
                    }
                }

                slot.pending_profile_events.restore_gc_retry_seat(
                    gc_retry_seat.take().expect("an admitted empty GC seat"),
                );

                // OTP emits the complete GC pair while the process remains
                // scheduled in (erl_gc.c trace_gc start/end, erl_trace.c
                // trace_sched). Queue OUT only after the matching end edge;
                // otherwise fprof observes suspend above garbage_collect.
                // Capture retries remain behind END in the same FIFO, so OUT's
                // timestamp is sampled after END rather than reordered stale.
                if schedule_trace_armed {
                    if !matches!(
                        &result,
                        Ok(_) | Err(InterpError::ResidentExceptionUncaughtReady { .. })
                    ) {
                        let retained_out = slot.retain_schedule_out(&active_kernel, task, false);
                        // END alone also gates the completed slot. Evaluate
                        // OUT capture first, then combine the independent fences.
                        selected_schedule_out_retained
                            .set(selected_schedule_out_retained.get() || retained_out);
                    }
                    schedule_trace_armed = false;
                }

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
                    let killed_atom = OwnedTerm::portable_atom(erly_symbols::Atom::known("killed"));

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
                                crate::process_kernel::ActiveSelectedExitReason::Kill(killed_atom),
                                completion,
                            )
                            .expect(
                                "active BEAM terminal prevalidation must match its exact lease",
                            );
                        finish_slot!(RunResult::Waiting(erl_pid));
                    }
                }

                collect_slot_retirements(&mut task.interp, &erl_pid, &cold_effects);
                if let Some(pending) = task.pending_resident_materialization.as_ref() {
                    match pending {
                        crate::task::PendingResidentMaterialization::CallTrace(_)
                        | crate::task::PendingResidentMaterialization::ExceptionFrom(_) => {
                            stage_cold_pid_effect(
                                &cold_effects,
                                ColdPidEffectKind::CallTraceCallback,
                                &erl_pid,
                            );
                        }
                        crate::task::PendingResidentMaterialization::Send(_) => {
                            stage_cold_pid_effect(
                                &cold_effects,
                                ColdPidEffectKind::SendTraceCallback,
                                &erl_pid,
                            );
                        }
                        crate::task::PendingResidentMaterialization::RootlessTrace(_) => {
                            stage_cold_pid_effect(
                                &cold_effects,
                                ColdPidEffectKind::RootlessTraceCallback,
                                &erl_pid,
                            );
                        }
                        crate::task::PendingResidentMaterialization::NameRegistry(_) => {
                            stage_cold_pid_effect(
                                &cold_effects,
                                ColdPidEffectKind::NameTraceCallback,
                                &erl_pid,
                            );
                        }
                        _ => {}
                    }
                }
                let slot_result = match result {
                    Ok(_return_value) => {
                        on_load_returned = true;
                        // Process returned normally. Capture X[0] before removing the
                        // task so callers (e.g. `Vm::run_scheduled`) can read the result.
                        // The return value escapes the dying process, but its
                        // cons cells are arena-resident in the heap `exit_process` drops
                        // below, so capture it as an owned graph first.

                        let return_value = owned_return_value
                            .take()
                            .expect("a selected terminal detaches X0 before publication");
                        if let Some(parent) = task
                            .process_apply_parent
                            .as_mut()
                            .map(|parent| &mut parent[0])
                        {
                            parent.result = Some(crate::task::ProcessApplySettlement::Returned(
                                Ok(return_value),
                            ));
                            post_effect = PostBeamSlotEffect::ApplyResult {
                                pid: erl_pid.clone(),
                                result: OwnedTerm::portable_nil(),
                            };
                            active_kernel.process_mut().status = ProcessStatus::Waiting;
                            finish_slot!(RunResult::Waiting(erl_pid));
                        }
                        // KA-3 get_until trampoline: if this is a transient file-device
                        // applier, its return value IS the apply result (`{stop, R, Buf}`
                        // or a continuation). Deliver it to the device before the heap
                        // dies. A no-op for every other process.
                        post_effect = PostBeamSlotEffect::ApplyResult {
                            pid: erl_pid.clone(),
                            result: return_value.clone(),
                        };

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

                        // A master exiting `normal` only takes the node down for a
                        // `permanent` app; check before exit_process consumes the pid.
                    }
                    Err(InterpError::WaitingForMessage { resume_ip }) => {
                        // Process blocked on receive. Park it in the Store without
                        // re-enqueuing it. The process will be woken when a
                        // message arrives (via a future send that generates a wakeup).
                        let process = active_kernel.process_mut();
                        process.status = ProcessStatus::Waiting;
                        process.synchronous_port_call = false;
                        // Store the resume IP so the process resumes at the correct point.
                        task.interp.ip = resume_ip;
                        // Delivery-arrived-while-running race (OTP
                        // `erts_proc_notify_new_sig`): a message or signal can land
                        // after this process's last receive scan but before the slot
                        // commits its park. Re-check after parking so the process
                        // cannot sleep over inbox work that is already present.
                        if slot.unpark_if_pending_inbox(
                            &mut active_kernel,
                            &erl_pid,
                            task,
                            resume_ip,
                        ) {
                            finish_slot!(RunResult::Yielded(erl_pid));
                        }
                        if task.pending_resident_materialization.is_none()
                            && active_kernel.process().pending_trap.is_none()
                            && cold_effects.borrow().as_deref().is_none_or(|cold| {
                                cold.call_trace_callback.is_none()
                                    && cold.send_trace_callback.is_none()
                                    && cold.name_trace_callback.is_none()
                                    && cold.rootless_trace_callback.is_none()
                            })
                        {
                            task.pending_resident_materialization
                                .release_empty_to_spare(
                                    slot.slot_context_cache.materialization_spare(),
                                );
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
                        let process = active_kernel.process_mut();
                        process.status = ProcessStatus::Waiting;
                        process.synchronous_port_call = false;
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
                        if slot.unpark_if_pending_inbox(
                            &mut active_kernel,
                            &erl_pid,
                            task,
                            resume_ip,
                        ) {
                            finish_slot!(RunResult::Yielded(erl_pid));
                        }
                        if task.pending_resident_materialization.is_none()
                            && active_kernel.process().pending_trap.is_none()
                            && cold_effects.borrow().as_deref().is_none_or(|cold| {
                                cold.call_trace_callback.is_none()
                                    && cold.send_trace_callback.is_none()
                                    && cold.name_trace_callback.is_none()
                                    && cold.rootless_trace_callback.is_none()
                            })
                        {
                            task.pending_resident_materialization
                                .release_empty_to_spare(
                                    slot.slot_context_cache.materialization_spare(),
                                );
                        }
                        RunResult::Waiting(erl_pid)
                    }
                    Err(
                        InterpError::Yielded { resume_ip }
                        | InterpError::InstructionService { resume_ip },
                    ) => {
                        // Both an authored yield and instruction Service return
                        // the runnable process to its priority queue tail. Only
                        // the original typed completion closes its allowance;
                        // Service can carry a GC-spent budget to the next real
                        // call or return checkpoint.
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

                    Err(InterpError::OperandMaterializationFailed(error)) => {
                        // The exact unpublished request was retired before this
                        // result reached the scheduling boundary. Keep the process
                        // resident and surface the typed VM failure without
                        // disguising it as reduction fairness.
                        RunResult::Exception(
                            erl_pid,
                            crate::SchedulerRunError::OperandMaterializationFailed(error),
                        )
                    }

                    Err(InterpError::SelectValMaterializationFailed(error)) => {
                        RunResult::Exception(
                            erl_pid,
                            crate::SchedulerRunError::SelectValMaterializationFailed(error),
                        )
                    }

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
                                            Ok(source) => sender.send(
                                                crate::io::SelectedInetControlQuiesced {
                                                    caller,
                                                    new_owner,
                                                    source,
                                                    ack,
                                                },
                                            ),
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
                        // This is an actual blocked execution handoff, unlike
                        // recipe or allocation Service turns above.
                        task.interp.release_saved_call_refresh();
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
                                crate::SchedulerRunError::ModuleActivationRetryInstallFailed,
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

                    Err(InterpError::Hibernate { continuation }) => {
                        // Both hibernate forms use one scheduler operation. The typed
                        // continuation makes the lifecycle difference executable:
                        // hibernate/0 retains the caller and implies one live `ok` X
                        // register; hibernate/3 has already discarded the complete
                        // caller and carries the target MFA arity.
                        let parked = slot.hibernate_park(
                            &mut active_kernel,
                            task,
                            &mut heap_scope,
                            continuation,
                        );
                        if active_kernel.has_required_inbox_prefix() {
                            stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SignalService, &erl_pid);
                        } else if active_kernel.process().has_pending_signals() {
                            stage_cold_pid_effect(&cold_effects, ColdPidEffectKind::SystemTaskRetry, &erl_pid);
                        }
                        parked
                    }

                    Err(InterpError::ResidentExceptionUncaughtReady { terminal }) => {
                        let (class, flags, value, stacktrace, caught_reason, exception_from) =
                            terminal.into_parts();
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
                        task.interp.ip = resume_ip;
                        dreamvm_interp::trace_autoload_entry(module.atom().as_str());
                        active_kernel.process_mut().status = ProcessStatus::Waiting;
                        post_effect = PostBeamSlotEffect::Autoload {
                            pid: erl_pid.clone(),
                            module,
                        };
                        RunResult::Waiting(erl_pid)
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

                        active_kernel
                            .remove_halted()
                            .expect("active BEAM halt prevalidation must match its exact lease");
                        // The VM stops here rather than draining. OTP's `erts_halt`
                        // flags the run queues ERTS_RUNQ_FLG_HALTING and schedules
                        // only ports from this point, so no other process gets
                        // another slot -- a busy loop cannot outlive the halt that
                        // was called on it. The epilogue armed the drain earlier
                        // this slot; taking it now, after recording the selected halt
                        // terminal, is what converts it to an exit.
                        //
                        // Returning here skips the post-match autoload / code-
                        // operation hooks, which is what the run-queue-empty and
                        // slot-budget halt gates upstream already do -- halting is
                        // not a slot outcome those hooks have ever observed.
                        if let Some(drain) = slot.io.halt_drain.take() {
                            finish_slot!(RunResult::HaltRequested(drain.code));
                        }

                        let result = OwnedTerm::portable_nil();
                        RunResult::Exited(erl_pid, crate::SchedulerExitReason::Normal, result)
                    }
                    Err(other_err) => {
                        report_interpreter_fault(task, &erl_pid, other_err);
                    }
                };
                run_epilogue = false;
                slot_result
                };
                finish_turn_classification!();
                if run_epilogue {
                    if let Some(pending) = task.pending_resident_materialization.as_ref() {
                        let pid = &active_kernel.process().pid;
                        match pending {
                            crate::task::PendingResidentMaterialization::Send(_) => {
                                stage_cold_pid_effect(
                                    &cold_effects,
                                    ColdPidEffectKind::SendTraceCallback,
                                    pid,
                                );
                            }
                            crate::task::PendingResidentMaterialization::CallTrace(_)
                            | crate::task::PendingResidentMaterialization::ExceptionFrom(_) => {
                                stage_cold_pid_effect(
                                    &cold_effects,
                                    ColdPidEffectKind::CallTraceCallback,
                                    pid,
                                );
                            }
                            crate::task::PendingResidentMaterialization::RootlessTrace(_) => {
                                stage_cold_pid_effect(
                                    &cold_effects,
                                    ColdPidEffectKind::RootlessTraceCallback,
                                    pid,
                                );
                            }
                            crate::task::PendingResidentMaterialization::NameRegistry(_) => {
                                stage_cold_pid_effect(
                                    &cold_effects,
                                    ColdPidEffectKind::NameTraceCallback,
                                    pid,
                                );
                            }
                            _ => {}
                        }
                    }
                    collect_slot_retirements(
                        &mut task.interp,
                        &active_kernel.process().pid,
                        &cold_effects,
                    );
                    if schedule_trace_armed {
                        selected_schedule_out_retained.set(slot.retain_schedule_out(
                            &active_kernel,
                            task,
                            resuming_incident,
                        ));
                    }
                    if task.process_apply_parent.as_ref().is_some_and(|parent| {
                        matches!(
                            parent[0].result,
                            Some(crate::task::ProcessApplySettlement::Terminal { .. })
                        )
                    }) {
                        clear_cold_receive_removal_retry(&cold_effects);
                        if matches!(&post_effect, PostBeamSlotEffect::None) {
                            post_effect = PostBeamSlotEffect::ApplyResult {
                                pid: active_kernel.process().pid.clone(),
                                result: OwnedTerm::portable_nil(),
                            };
                        } else {
                            assert!(
                                matches!(&post_effect, PostBeamSlotEffect::ApplyResult { .. }),
                                "a terminal parent retains only its original restore effect"
                            );
                        }
                    }
                    if let Some(seat) = gc_retry_seat.take() {
                        slot.pending_profile_events.restore_gc_retry_seat(seat);
                    }
                }
                if active_kernel.has_selected_terminal() {
                    // A receive candidate can request post-slot
                    // removal before the same iteration selects this
                    // resident's terminal. The terminal owns the
                    // resident from here on, so no later Service may
                    // re-lease its closing directory generation.
                    clear_cold_receive_removal_retry(&cold_effects);
                    if let Some(effect) = task.take_on_load_terminal_effect(if on_load_returned {
                        crate::task::OnLoadCoordinatorTerminalOutcome::Returned
                    } else {
                        crate::task::OnLoadCoordinatorTerminalOutcome::Terminated
                    }) {
                        cold_effects
                            .borrow_mut()
                            .get_or_insert_with(ColdPostSlotEffects::alloc_boxed)
                            .on_load_terminal_effect = Some(effect);
                    }
                }
                selected_gc_start_trace.set(
                    active_kernel
                        .gc_seat()
                        .as_ref()
                        .and_then(|seat| seat[0].as_ref())
                        .is_some_and(PendingGc::has_trace),
                );
                fold_slot_reductions!();
                if selected_turn_completion.get() == crate::BeamTurnCompletion::ScheduleOut
                    || active_kernel.has_selected_terminal()
                {
                    task.reduction_accounting.close();
                }
                (slot_result, post_effect)
            };
            let process_scope = process_accounting.enter();
            let online_count = query_environment
                .vm_registries
                .online_schedulers
                .load(Ordering::Relaxed)
                .max(1);
            let driven = match &resuming_slot {
                Some(state) => kernel.drive_same_beam_slot_in_runtime(
                    identity_runtime_owner,
                    online_count,
                    &state.0,
                    state.1,
                    &restore_origin,
                    &query_environment.dist_buf_busy_limit,
                    query_environment.native_executor.as_deref(),
                    run_slice,
                    halt_cleanup,
                ),
                None if trace_lifecycle_progress => kernel
                    .drive_trace_lifecycle_beam_slot_in_runtime(
                        identity_runtime_owner,
                        online_count,
                        &restore_origin,
                        &query_environment.dist_buf_busy_limit,
                        query_environment.native_executor.as_deref(),
                        run_slice,
                        halt_cleanup,
                    ),
                None => kernel.drive_next_beam_slot_in_runtime(
                    identity_runtime_owner,
                    online_count,
                    &restore_origin,
                    &query_environment.dist_buf_busy_limit,
                    query_environment.native_executor.as_deref(),
                    run_slice,
                    halt_cleanup,
                ),
            };
            // Post-lease scheduler work has the same System attribution on
            // immediate completion and deferred profile-delivery retries.
            drop(process_scope);
            // Original running and heap loans are restored before any source
            // finalizer or subsequent native continuation can run.
            if let Some((pid, retirement)) = selected_fitting_send_retirement.borrow_mut().take()
                && let Err(incident) = retirement.retire()
            {
                same_slot_incident.get_or_insert_with(|| {
                    Box::new(crate::PendingSelectedSlotIncident::new(pid, incident))
                });
            }
            let mut cold_effects = cold_effects.into_inner();
            if cold_effects
                .as_deref()
                .is_some_and(|cold| cold.next_same_slot.is_some())
            {
                let cold = cold_effects
                    .as_deref_mut()
                    .expect("checked cold effects exist");
                let continuation = settle_cold_next_same_slot(
                    kernel,
                    query_environment,
                    &process_accounting,
                    matches!(&driven, Ok(Some(_))),
                    cold,
                    &mut same_slot_incident,
                    &mut same_slot_native_settlement,
                );
                #[cfg(feature = "scoped-transaction-jit")]
                if same_slot_incident.is_none()
                    && let Some(source) = retiring_completed_source.take()
                {
                    same_slot_completed_source = Some(source);
                }
                same_slot = Some(continuation);
                continue;
            }
            let driven = match driven {
                Ok(Some(result)) => result,
                Ok(None) => {
                    if trace_lifecycle_progress {
                        return RunResult::TraceLifecycleWait;
                    }
                    assert!(
                        resuming_slot.is_none(),
                        "cleanup retirement cannot change this owner-private resident's exact address or queued origin"
                    );
                    if let Some(result) = self.finish_empty_run_queue(true) {
                        return result;
                    }
                    continue;
                }
                Err(error) => panic!("resident Store dequeue failed: {error:?}"),
            };

            // Frame materialization and crossed-frame cancellation only mark
            // the original parked controls. Take each owner through the Task,
            // restore that short task loan, then retire its executable lease.
            let retirement_pid = match &driven.value.0 {
                RunResult::Yielded(pid)
                | RunResult::Waiting(pid)
                | RunResult::ResidentActionWait(pid)
                | RunResult::Exited(pid, ..)
                | RunResult::Exception(pid, ..) => Some(pid),
                _ => None,
            };
            if let Some(pid) = retirement_pid
                && let Err(incident) = self.kernel.retire_marked_native_callers(pid)
            {
                self.terminate_process_immediately_with_incident(
                    pid,
                    ExitReason::SystemLimit,
                    incident,
                );
            }

            if let Some(delay) = driven.owner_exit_retry_delay_ms {
                self.schedule_timer_wake(delay);
            }

            let on_load_effect = if let Some(mut cold) = cold_effects {
                self.settle_cold_post_slot_effects(&mut cold, driven.prepared_terminal.as_ref());
                cold.on_load_terminal_effect.take()
            } else {
                None
            };

            let completed = crate::PendingSelectedCompletedSlot {
                turn_completion: selected_turn_completion.get(),
                driven,
                on_load_effect,
                gc_start_trace_pending: selected_gc_start_trace.get(),
                cleanup_incident: same_slot_incident.take().map(|b| *b),
            };
            if selected_schedule_out_retained.get() || completed.cleanup_incident.is_some() {
                self.pending_profile_events.push_completed_slot(completed);
                if !self.drain_selected_profile_events() {
                    return RunResult::ProfileDeliveryWait;
                }
                let completed = self
                    .pending_profile_events
                    .take_completed_slot()
                    .expect("the admitted out edge retains its original slot completion");
                return self.finish_selected_system_slot(completed);
            }
            return self.finish_selected_system_slot(completed);
        }
    }

    #[cold]
    #[inline(never)]
    fn settle_cold_post_slot_effects(
        &mut self,
        cold: &mut ColdPostSlotEffects,
        prepared_terminal: Option<&crate::process_kernel::PreparedSelectedResidentTerminal>,
    ) {
        // The target request cannot be retired or its continuation run
        // until its detached result has acquired ordinary message roots.
        // Refusal restores the same first request before later lifecycle
        // effects, without publishing a partial reply.
        if let Some((pid, completion)) = cold.introspect_retirement.take() {
            match self
                .kernel
                .prepare_selected_introspect_completion(&pid, completion)
            {
                Ok(completion) => {
                    let settled = self.kernel.with_resident_owner(|owner| {
                        crate::process_kernel::commit_selected_introspect_completion(
                            owner, completion,
                        )
                    });
                    if let Err(incident) = settled {
                        self.terminate_process_immediately_with_incident(
                            &pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                    }
                }
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Retry) => {
                    self.nominate_selected_resident_service(&pid, 0);
                }
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Fatal) => {
                    self.terminate_process_immediately(&pid, ExitReason::SystemLimit);
                }
                Err(crate::process_kernel::SelectedIntrospectTargetBuildFailure::Contained(
                    incident,
                )) => {
                    self.terminate_process_immediately_with_incident(
                        &pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                }
            }
        }

        // Atomic clear retains both source snapshot and displaced version
        // until the exact running lease and resident borrow have ended.
        if let Some((pid, retirement)) = cold.ets_clear_retirement.take() {
            let (token, result) = retirement.retire_and_reuse();
            let returned = match self.kernel.restore_selected_ets_retirement_token(
                &pid,
                prepared_terminal,
                token,
            ) {
                Ok(token) => token,
                Err((error, token)) => {
                    // The token is empty and retains no user owner. It
                    // leaves this short lease through the typed return.
                    drop(token);
                    if let Err(incident) = result {
                        std::panic::resume_unwind(incident);
                    }
                    panic!("ETS cleanup token membership restoration failed: {error:?}");
                }
            };
            // A completed/closed holder does not need the empty admission.
            drop(returned);
            if let Err(incident) = result {
                self.terminate_process_immediately_with_incident(
                    &pid,
                    ExitReason::SystemLimit,
                    incident,
                );
            }
        }

        // The original detached row pins evaluator aliases until the
        // exact running lease has ended. Retire it before any later row
        // service or callback can run, including on terminal outcomes.
        if let Some((pid, retirement)) = cold.ets_candidate_retirement.take()
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(retirement)))
        {
            self.terminate_process_immediately_with_incident(
                &pid,
                ExitReason::SystemLimit,
                incident,
            );
        }

        if let Some((pid, retirement)) = cold.on_load_trace_retirement.take()
            && let Err(incident) = retirement.retire()
        {
            self.terminate_process_immediately_with_incident(
                &pid,
                ExitReason::SystemLimit,
                incident,
            );
        }

        if let Some((pid, retirement)) = cold.nif_init_retirement.take()
            && let Err(incident) = retirement.retire()
        {
            self.terminate_process_immediately_with_incident(
                &pid,
                ExitReason::SystemLimit,
                incident,
            );
        }

        if let Some(pid) = cold.call_trace_callback.take() {
            self.drive_selected_call_trace_callback(&pid);
        }

        if let Some(pid) = cold.send_trace_callback.take() {
            self.drive_selected_send_trace_callback(&pid);
        }

        if let Some((pid, pending)) = cold.process_info_probe_retirement.take()
            && let Err(incident) = pending.retire()
        {
            self.terminate_process_immediately_with_incident(
                &pid,
                ExitReason::SystemLimit,
                incident,
            );
        }
        if let Some(pid) = cold.process_info_probe.take() {
            self.kernel.advance_process_info_probe(
                &pid,
                &self.env.bifs.process_bif_table,
                &self.io.port_table,
            );
        }

        if let Some(callback) = cold.classic_birth_callback.take() {
            let (pid, progress) = match callback {
                SelectedClassicPostlease::PortHome(pid) => {
                    let progress = if let Some(source) = self
                        .kernel
                        .take_immediate_selected_port_command(&pid, &self.io.port_table)
                    {
                        self.apply_original_home_port_request(source);
                        Some(Ok(false))
                    } else {
                        self.kernel
                            .advance_selected_port_home(&pid, &mut self.io.port_table)
                    };
                    (pid, progress)
                }
                SelectedClassicPostlease::Primitive(pid) => {
                    let progress = self.kernel.advance_selected_primitive_port_connect(&pid);
                    (pid, progress)
                }
                SelectedClassicPostlease::Birth(pid) => {
                    let progress = self.kernel.advance_selected_classic_birth(
                        &pid,
                        &mut self.io.port_table,
                        Arc::clone(&self.env.inet_monitor_registry),
                    );
                    (pid, progress)
                }
                SelectedClassicPostlease::Datagram(pid) => {
                    let progress = self.kernel.advance_selected_classic_datagram(&pid);
                    (pid, progress)
                }
            };
            match progress {
                Some(Ok(true)) => self.nominate_selected_lexical_semantic_service(&pid, 0),
                Some(Err(incident)) => self.terminate_process_immediately_with_incident(
                    &pid,
                    ExitReason::SystemLimit,
                    incident,
                ),
                Some(Ok(false)) | None => {}
            }
        }

        if let Some(pid) = cold.rootless_trace_callback.take() {
            let completion = self
                .kernel
                .advance_selected_native_spawn(&pid, self.env.as_ref())
                .or_else(|| {
                    self.kernel
                        .advance_selected_local_spawn(&pid, &mut self.io.port_table)
                });
            match completion.or_else(|| {
                self.kernel
                    .advance_selected_rootless_trace(&pid, &mut self.io.port_table)
            }) {
                Some(Ok(true)) => self.nominate_selected_resident_service(&pid, 0),
                Some(Err(incident)) => self.terminate_process_immediately_with_incident(
                    &pid,
                    ExitReason::SystemLimit,
                    incident,
                ),
                Some(Ok(false)) | None => {}
            }
        }

        if let Some(pid) = cold.name_trace_callback.take() {
            self.drive_selected_name_trace_callback(&pid);
        }

        if let Some((pid, incident)) = cold.system_task_containment.take() {
            self.terminate_process_immediately_with_incident(
                &pid,
                ExitReason::SystemLimit,
                incident,
            );
        }

        if let Some(pid) = cold.system_task_retry.take() {
            self.nominate_selected_resident_service(&pid, 0);
        }
        if let Some(pid) = cold.nif_init_retry.take() {
            self.nominate_selected_resident_service(&pid, 1);
        }

        if let Some((pid, attempt)) = cold.lexical_semantic_retry.take() {
            self.nominate_selected_lexical_semantic_service(&pid, attempt);
        }

        if let Some((pid, attempt)) = cold.receive_removal_retry.take() {
            self.nominate_selected_receive_removal_service(&pid, attempt);
        }

        if let Some(pid) = cold.signal_service.take() {
            self.nominate_selected_resident_service(&pid, 0);
        }
    }

    /// Finish the original slot transaction once its source-free system edges
    /// have crossed the FIFO. This consumes the original close/result exactly
    /// once; it never evaluates or reconstructs the completed instruction.
    #[cold]
    #[inline(never)]
    fn finish_selected_system_slot(
        &mut self,
        slot: crate::PendingSelectedCompletedSlot,
    ) -> RunResult {
        // Retain the original producer's turn completion across FIFO refusal.
        // Positive-budget Service, materialization and same-pid callback entry
        // keep the pending MONITOR through their implementation-only return.
        let observer = match &slot.driven.value.0 {
            RunResult::Yielded(pid)
            | RunResult::Waiting(pid)
            | RunResult::ResidentActionWait(pid) => Some(pid.clone()),
            _ => None,
        };
        if slot.turn_completion == crate::BeamTurnCompletion::ScheduleOut
            && slot.driven.prepared_terminal.is_none()
            && observer.as_ref().is_some_and(|observer| {
                self.kernel
                    .with_resident_owner(|owner| {
                        owner.flush_pending_local_monitor_for(observer, None)
                    })
                    .is_err()
            })
        {
            self.pending_profile_events.push_completed_slot(slot);
            return RunResult::ProfileDeliveryWait;
        }
        let crate::PendingSelectedCompletedSlot {
            turn_completion: _,
            driven,
            on_load_effect,
            gc_start_trace_pending,
            mut cleanup_incident,
        } = slot;
        if let Some(incident) = cleanup_incident.as_mut() {
            let (pid, payload) = incident.take();
            // The original out edge has crossed the FIFO. No lease or source
            // guard survives here, so canonical containment may now close.
            self.terminate_process_immediately_with_incident(
                &pid,
                ExitReason::SystemLimit,
                payload,
            );
        }
        let active_completion = driven
            .prepared_terminal
            .and_then(|prepared| self.finish_prepared_selected_process_immediately(prepared));
        let (mut slot_result, post_effect) = driven.value;

        if gc_start_trace_pending
            && let RunResult::Yielded(pid) = &slot_result
            && let Some(Ok((work, incident))) = self
                .kernel
                .advance_pending_gc_start_trace(pid, &mut self.io.port_table)
        {
            self.env
                .vm_registries
                .runtime_metrics
                .add_reductions(work as u64);
            if let Err(incident) = incident {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }

        if let Some(completion) = active_completion {
            debug_assert!(matches!(&post_effect, PostBeamSlotEffect::None));
            slot_result = self.settle_active_beam_completion(completion);
        }
        if let Some(effect) = on_load_effect {
            self.on_load_terminal_effects.push_back(effect);
            self.drive_runnable_on_load_terminal_effect();
        }
        if !matches!(&post_effect, PostBeamSlotEffect::None) {
            self.finish_selected_system_slot_post_effect(post_effect, &mut slot_result);
        }
        self.drain_spawn_intents();
        // Slot-local signal producers can nominate a lifecycle-only peer
        // while the running BEAM resident is withdrawn. Service those
        // nominations only after `drive_next_beam` has consumed that lease,
        // so taskless and Rust-host work remains off every BEAM run lane.
        self.drain_resident_signal_wakeups();
        slot_result
    }

    #[cold]
    #[inline(never)]
    fn finish_selected_system_slot_post_effect(
        &mut self,
        post_effect: PostBeamSlotEffect,
        slot_result: &mut RunResult,
    ) {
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

                if !delivered
                    && log_if_undelivered
                    && let Some(report) = emulator_report
                {
                    self.emit_selected_uncaught_error_report(report);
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
                        *slot_result = RunResult::Yielded(pid);
                    }

                    AutoloadRequest::Failed(AutoloadFailure::Failed(detail)) => {
                        if detail == "embedded" {
                            dreamvm_interp::trace_autoload_exit(module.atom().as_str(), "embedded");
                        } else {
                            dreamvm_interp::trace_autoload_exit(module.atom().as_str(), "error");
                            dreamvm_interp::trace_autoload_error(module.atom().as_str(), &detail);
                        }
                        self.kernel
                            .resume_beam_after_autoload(&pid, Some(module))
                            .expect("autoload failure retains Store identity");
                        *slot_result = RunResult::Yielded(pid);
                    }
                }
            }

            PostBeamSlotEffect::CallbackApply { pid, request } => {
                self.start_process_callback_apply(pid, request);
            }

            PostBeamSlotEffect::FiberEvalStart { fiber, request } => {
                self.start_selected_fiber_eval(fiber, request);
            }

            PostBeamSlotEffect::FiberResolverStart { fiber, request } => {
                self.start_selected_fiber_resolver(fiber, request);
            }
        }
    }

    /// Whether selected callback or trace-barrier work requires another pass.
    ///
    /// Observe existing holders and queues, including a marker retained after
    /// its caller parked; no separate work latch outlives those owners.
    pub(crate) fn selected_native_continuation_pending(&self) -> bool {
        self.io.pending_selected_native_apply_result_head.is_some()
            || self.io.pending_selected_apply_mfa.is_some()
            || self.io.pending_selected_native_apply_fun.is_some()
            || self.kernel.selected_host_op_cutoff_active()
            || self.kernel.file_device_mailbox_work_pending()
            || self.io.has_pending_trace_delivered()
    }

    /// Observe the original transition and complete resident custody.
    /// An offline candidate remains pending when admission storage refuses.
    pub(crate) fn owner_transfer_pending(&self) -> bool {
        self.kernel.has_pending_owner_transfer()
    }

    /// Arm the bounded retry wake for selected native callback work.
    fn arm_selected_native_continuation_retry(&self) {
        self.schedule_timer_wake(SELECTED_NATIVE_APPLY_RETRY_DELAY_MS);
    }

    /// Yield an empty process queue to the selected native retry deadline.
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
        let Some(delay) = self.time_until_next_timer() else {
            return false;
        };
        let now = if self.env.vm_registries.virtual_clock.is_enabled() {
            self.env.vm_registries.virtual_clock.mono_ns()
        } else {
            self.env
                .vm_registries
                .clock
                .observe()
                .expect("an established VM retains its qualified clock")
                .monotonic_ns
        };
        let now_ms = u64::try_from(now.max(0) / 1_000_000).unwrap_or(u64::MAX);
        let delay_ms = u64::try_from(delay.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX);
        let deadline = now_ms.saturating_add(delay_ms);
        #[cfg(feature = "test-observability")]
        self.work_observation.record_park_attempt();
        let _msacc_phase = dreamvm_bif_erlang::msacc::HomePhaseScope::enter(
            &self.env.vm_registries,
            self.id.get(),
            dreamvm_bif_erlang::msacc::MsaccState::Sleep,
        );
        let parked = self.do_park_until_next_timer(deadline);
        let _ = self.drain_selected_profile_events();
        parked
    }

    /// Wake the scheduler's idle-wake `Notify` after `timeout_ms`, so
    /// scheduler-owned timer work is re-driven on time.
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
    /// select). A zero delay notifies immediately; a positive delay spawns a
    /// Tokio sleeper. `Notify` coalesces (a stored permit), so overlapping wakes
    /// are harmless. Cancellation is unnecessary -- a spurious wake just costs
    /// one idle `run_one` trip that finds nothing due and re-parks.
    pub(crate) fn schedule_timer_wake(&self, timeout_ms: u64) {
        self.io.schedule_timer_wake(timeout_ms);
    }

    fn has_queued_host_work(&mut self) -> bool {
        let host_ops_admissible = self.io.pending_selected_apply_mfa.is_none()
            && self.io.pending_selected_native_apply_fun.is_none()
            && self.io.pending_selected_native_apply_result_head.is_none()
            && self.io.pending_selected_device_apply_head.is_none();
        self.kernel.has_queued_host_work(host_ops_admissible)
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
        if self.kernel.next_scheduler_deadline().is_some() && self.compress_idle_virtual_clock() {
            return true;
        }
        let now = dreamvm_timer::now_ms();
        if deadline > now {
            if self
                .env
                .vm_registries
                .online_schedulers
                .load(std::sync::atomic::Ordering::Relaxed)
                > 1
                && !dreamvm_timer::virtual_clock_enabled()
            {
                if self.io.has_queued_external_work() || self.has_queued_host_work() {
                    return true;
                }
                for _ in 0..128 {
                    if self.io.doorbell.has_pending() {
                        return true;
                    }
                    core::hint::spin_loop();
                }
            }
            self.capture_scheduler_profile_waiting();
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
            // Trusted host requests and trace control can also arrive after
            // the empty-work observation. Use the same original wake sources
            // as the no-timer park rather than waiting for an unrelated timer.
            if let Ok(handle) = tokio::runtime::Handle::try_current()
                && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
            {
                let port_notify = self.io.port_table.data_notify();
                let inbox_notify = &self.io.sched_inbox_notify;
                let socket_notify = &self.io.socket_delivery_notify;
                let ingress_notify = self.kernel.external_ingress_notify();
                let dist_notify = &self.io.dist_inbox_notify;
                let lifecycle = &self.env.trace_lifecycle;
                tokio::task::block_in_place(|| {
                    handle.block_on(async move {
                        let sleep = tokio::time::sleep(std::time::Duration::from_millis(wait_ms));
                        #[cfg(test)]
                        let sleep = timer_park_wake_tests::observe_entry(sleep, wait_ms);
                        tokio::pin!(sleep);
                        tokio::select! {
                            _ = port_notify.notified() => {}
                            _ = inbox_notify.notified() => {}
                            _ = socket_notify.notified() => {}
                            _ = ingress_notify.notified() => {}
                            _ = dist_notify.notified() => {}
                            _ = lifecycle.wake().notified() => {}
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

        let _msacc_phase = dreamvm_bif_erlang::msacc::HomePhaseScope::enter(
            &self.env.vm_registries,
            self.id.get(),
            dreamvm_bif_erlang::msacc::MsaccState::Sleep,
        );

        self.capture_scheduler_profile_waiting();

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                tokio::task::block_in_place(|| handle.block_on(notified));
            } else {
                handle.block_on(notified);
            }
            let _ = self.drain_selected_profile_events();
            return;
        }

        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("process-capacity wait runtime")
            .block_on(notified);
        let _ = self.drain_selected_profile_events();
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
        let _msacc_phase = dreamvm_bif_erlang::msacc::HomePhaseScope::enter(
            &self.env.vm_registries,
            self.id.get(),
            dreamvm_bif_erlang::msacc::MsaccState::Sleep,
        );
        self.do_park_for_io(max_wait_ms);
        // Delivery follows the completed wait, never an empty-lane probe.
        // Refusal retains the same event for the ordinary next-drive retry.
        let _ = self.drain_selected_profile_events();
    }

    /// Retain one inactive edge immediately before an actual scheduler wait.
    /// Delivery follows the wait, so its recipient cannot prevent that wait.
    fn capture_scheduler_profile_waiting(&mut self) {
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
    }

    /// The actual park body for [`park_for_io`]: block up to `max_wait_ms`,
    /// waking early on port data or a cross-scheduler poke. Split out so the
    /// msacc `sleep` span can be timed around it without threading a guard
    /// through the early return.
    fn do_park_for_io(&mut self, max_wait_ms: u64) {
        use futures_util::FutureExt;
        // A completed bounded native slice can prompt another pass without
        // queueing external work. Consume that permit even without Tokio.
        if self
            .kernel
            .external_ingress_notify()
            .notified()
            .now_or_never()
            .is_some()
        {
            return;
        }
        if self.io.has_queued_external_work() || self.has_queued_host_work() {
            return;
        }
        // Pillar-3 timeout compression: if this VM's virtual clock is in
        // compression mode and a future timer is the only thing keeping the
        // scheduler idle, jump virtual now to that deadline and return at once
        // so the caller re-drives and fires it, instead of parking. Inert on a
        // production VM (one relaxed atomic load).
        if self.compress_idle_virtual_clock() {
            return;
        }

        if self.env.halt_cell.is_halted() && !self.env.halt_cell.has_stop_action() {
            return;
        }

        if self
            .env
            .vm_registries
            .online_schedulers
            .load(std::sync::atomic::Ordering::Relaxed)
            > 1
            && !dreamvm_timer::virtual_clock_enabled()
        {
            for _ in 0..128 {
                if self.io.doorbell.has_pending() {
                    return;
                }
                core::hint::spin_loop();
            }
        }

        self.capture_scheduler_profile_waiting();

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
            let port_notify = self.io.port_table.data_notify();
            let inbox_notify = &self.io.sched_inbox_notify;
            let socket_notify = &self.io.socket_delivery_notify;
            let ingress_notify = self.kernel.external_ingress_notify();
            let dist_notify = &self.io.dist_inbox_notify;
            let lifecycle = &self.env.trace_lifecycle;
            tokio::task::block_in_place(|| {
                handle.block_on(async move {
                    let sleep = tokio::time::sleep(std::time::Duration::from_millis(max_wait_ms));
                    tokio::pin!(sleep);
                    tokio::select! {
                        _ = port_notify.notified() => {}
                        _ = inbox_notify.notified() => {}
                        _ = socket_notify.notified() => {}
                        _ = ingress_notify.notified() => {}
                        _ = dist_notify.notified() => {}
                        _ = lifecycle.wake().notified() => {}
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
                    if self.selected_native_continuation_pending() {
                        self.park_for_selected_native_continuation();
                        continue;
                    }
                    if self.owner_transfer_pending() {
                        // Retry the same retained owner admission before a
                        // distant timer. The original notifier wakes early;
                        // its bounded park prevents lost-wake starvation.
                        self.park_for_io(10);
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
                    if node_termination.is_none() && self.kernel.has_beam_tasks() {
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

                RunResult::ResidentActionWait(_) => {
                    self.park_for_io(10);
                    continue;
                }

                RunResult::ProfileDeliveryWait | RunResult::TraceLifecycleWait => {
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
                    if !self.env.halt_cell.has_stop_action() {
                        self.begin_vm_shutdown();
                    }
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
    /// Returns [`crate::SchedulerEntryError::Interpreter`] with the original
    /// `InterpError` when `entry_pid` itself
    /// raises an uncaught exception (`RunResult::Exception` for `entry_pid`).
    /// Returns a wrapped `InterpError::OwnedExit` carrying the
    /// `{application_terminated, App, Reason}` term when the node goes down
    /// (a permanent/transient application's master died) while this call is
    /// still driving. Returns [`crate::SchedulerEntryError::HaltRequested`]
    /// with the requested status when the node halts during the drive.
    /// Node termination reasons remain interpreter exits, even when numeric.
    /// Returns the wrapped
    /// `InterpError::UnsupportedInstruction { opcode: 0, name:
    /// "scheduler_drain_without_entry_exit" }` as a fail-fast sentinel if the
    /// run queue and pending timers both drain without `entry_pid` ever
    /// exiting -- not a real unsupported opcode, but a scheduler-invariant
    /// violation reusing that variant's shape to signal "this should be
    /// unreachable."
    ///
    /// # Panics
    ///
    /// Panics if a completed terminal loses its owned value or violates
    /// an interpreter/owner authority invariant.
    #[allow(
        clippy::result_large_err,
        reason = "return the completed move-only interpreter handoff without allocating on failure"
    )]
    pub fn run_entry(
        &mut self,
        entry_pid: &DreamPid,
    ) -> Result<crate::SchedulerRunValue, crate::SchedulerEntryError> {
        let _vm_global_guard = self.install_vm_globals();
        // A node-down verdict enqueues `exit(Master, shutdown)` to the remaining
        // masters. Keep draining so the teardown trees run, then
        // surface the termination once the run lanes empty. The first reason wins.
        let mut node_termination: Option<crate::SchedulerRunValue> = None;
        loop {
            match self.run_one_slot(true) {
                RunResult::Drained => {
                    if self.selected_native_continuation_pending() {
                        self.park_for_selected_native_continuation();
                        continue;
                    }
                    if self.owner_transfer_pending() {
                        // Retry the same retained owner admission before a
                        // distant timer. The original notifier wakes early;
                        // its bounded park prevents lost-wake starvation.
                        self.park_for_io(10);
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
                    if node_termination.is_none() && self.kernel.has_beam_tasks() {
                        self.park_for_io(10);
                        continue;
                    }
                    // Node went down: surface it as an exit-class exception
                    // carrying the `{application_terminated, App, Reason}` term.
                    if let Some(reason) = node_termination {
                        return Err(InterpError::OwnedExit { reason }.into());
                    }
                    // The run queue and the timer wheel both drained without the
                    // entry ever exiting: a scheduler invariant violation. Fail
                    // fast.
                    return Err(InterpError::UnsupportedInstruction {
                        opcode: 0,
                        name: "scheduler_drain_without_entry_exit",
                    }
                    .into());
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
                    return Err(InterpError::from(err).into());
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

                RunResult::ResidentActionWait(_) => {
                    self.park_for_io(10);
                    continue;
                }

                RunResult::ProfileDeliveryWait | RunResult::TraceLifecycleWait => {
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
                    if !self.env.halt_cell.has_stop_action() {
                        self.begin_vm_shutdown();
                    }

                    return Err(crate::SchedulerEntryError::HaltRequested(code));
                }
            }
        }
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

    #[test]
    fn otp_heap_geometry_predicts_heap_full_with_stack_and_max_heap() {
        let geom = dreamvm_gc::OtpHeapGeometry::new(233, 0, 200, 40, 0, 0);
        // young_occupancy = 200 + 40 = 240 > young_limit (233)
        assert!(geom.should_collect_minor(0));
        assert!(should_collect_at_boundary(
            geom.should_collect_minor(0),
            false,
            false,
            false,
            false
        ));

        // When young_words (150) + stack_words (40) = 190 <= young_limit (233), but need is 50
        let quiet_geom = dreamvm_gc::OtpHeapGeometry::new(233, 0, 150, 40, 0, 0);
        assert!(!quiet_geom.should_collect_minor(0));
        assert!(quiet_geom.should_collect_minor(50)); // 190 + 50 = 240 > 233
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
            .find("collect_with_region_root_inventory_and_max_heap_semantics(")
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
        assert!(split.contains("_identity_runtime_owner,"));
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
    use super::{LatencyPolicy, SlotReductionAccounting};
    use dreamvm_resources::runtime_metrics::RuntimeMetrics;

    #[test]
    fn predispatch_finish_does_not_fold_stale_budget_state() {
        let mut accounting = SlotReductionAccounting::default();
        let metrics = RuntimeMetrics::new();
        assert!(!accounting.fold(17, &metrics, |_| panic!("a closed turn has no work")));
        assert_eq!(accounting.current_spent(17), 0);
    }

    #[test]
    fn service_folds_only_new_work_without_closing_the_allowance() {
        let mut accounting = SlotReductionAccounting {
            open: true,
            accounted_prefix: 0,
        };
        let metrics = RuntimeMetrics::new();
        let mut resident = 0;
        for (reported, suffix) in [(37, 37), (37, 0), (83, 46)] {
            assert_eq!(accounting.current_spent(reported), suffix);
            assert!(accounting.fold(reported, &metrics, |spent| {
                resident += spent;
                true
            }));
            assert!(accounting.open);
            assert_eq!(accounting.current_spent(reported), 0);
        }
        assert_eq!(resident, 83);
        assert_eq!(metrics.reductions_total(), resident);
        accounting.close();
        assert!(!accounting.fold(83, &metrics, |_| panic!("closed")));
    }

    #[test]
    fn refused_publication_retains_the_uncommitted_suffix() {
        let mut accounting = SlotReductionAccounting {
            open: true,
            accounted_prefix: 11,
        };
        let metrics = RuntimeMetrics::new();
        assert!(!accounting.fold(37, &metrics, |_| false));
        assert_eq!(accounting.current_spent(37), 26);
        assert_eq!(metrics.reductions_total(), 0);
    }

    #[test]
    fn published_service_work_does_not_hide_an_earlier_unfolded_suffix() {
        let mut accounting = SlotReductionAccounting {
            open: true,
            accounted_prefix: 37,
        };
        accounting.acknowledge_published_charge(40, 45);
        assert_eq!(accounting.current_spent(45), 3);
    }

    #[test]
    fn precomputed_overshoot_receipt_is_not_clamped() {
        let mut accounting = SlotReductionAccounting {
            open: true,
            accounted_prefix: 37,
        };
        let metrics = RuntimeMetrics::new();
        let reported = LatencyPolicy::SLOT_BUDGET as u64 + 23;
        assert!(accounting.fold(reported, &metrics, |spent| spent == reported - 37));
        assert_eq!(metrics.reductions_total(), reported - 37);
    }
}

#[cfg(test)]
mod vm_global_tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;

    #[test]
    fn scheduler_globals_install_this_vms_blocking_pool_accounting() {
        let scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let expected = Arc::clone(&scheduler.env.vm_registries.blocking_pool);

        {
            let _guard = scheduler.install_vm_globals();
            let installed = dreamvm_resources::blocking_pool::current()
                .expect("scheduler must install blocking-pool accounting");
            assert!(
                Arc::ptr_eq(&installed, &expected),
                "native offloads must charge the scheduler's own VM"
            );

            let outer_pid = scheduler.vm_identity_domain().mint_pid(7, 2).unwrap();
            async_bif::set_slot_pid_only(&scheduler.async_bif_vm_state, outer_pid.clone());
            resource_registry::set_current_process(outer_pid.clone());
            let outer_clock = Arc::new(dreamvm_timer::VirtualClock::new());
            dreamvm_timer::set_virtual_clock(Arc::clone(&outer_clock));
            let mut inner = Scheduler::new(AtomTable::default(), BifTable::new())
                .expect("qualified test VM clock");
            let inner_pid = inner.vm_identity_domain().mint_pid(8, 3).unwrap();
            let assert_outer = || {
                assert!(Arc::ptr_eq(
                    &dreamvm_bif_erlang::current_vm().unwrap(),
                    &scheduler.env.vm_registries,
                ));
                assert!(Arc::ptr_eq(
                    &dreamvm_resources::blocking_pool::current().unwrap(),
                    &expected,
                ));
                assert!(Arc::ptr_eq(
                    &async_bif::current_vm_state().unwrap(),
                    &scheduler.async_bif_vm_state,
                ));
                assert_eq!(async_bif::owning_pid_attribution(), Some(outer_pid.clone()));
                assert!(scheduler.async_bif_vm_state.is_executing());
                assert_eq!(
                    resource_registry::ResourceOwner::current().unwrap().pid(),
                    outer_pid
                );
                assert!(Arc::ptr_eq(
                    &dreamvm_timer::snapshot_virtual_clock().unwrap(),
                    &outer_clock,
                ));
            };
            {
                let mut drive = inner.drive_context();
                assert!(matches!(drive.run_one(), RunResult::Drained));
                assert!(Arc::ptr_eq(
                    &dreamvm_bif_erlang::current_vm().unwrap(),
                    &drive.env.vm_registries,
                ));
                assert!(Arc::ptr_eq(
                    &dreamvm_resources::blocking_pool::current().unwrap(),
                    &drive.env.vm_registries.blocking_pool,
                ));
                assert!(async_bif::owning_pid_attribution().is_none());
                assert!(resource_registry::ResourceOwner::current().is_err());
                assert!(dreamvm_timer::snapshot_virtual_clock().is_none());
                async_bif::set_slot_pid_only(&drive.async_bif_vm_state, inner_pid.clone());
                resource_registry::set_current_process(inner_pid.clone());
                assert_eq!(
                    resource_registry::ResourceOwner::current().unwrap().pid(),
                    inner_pid
                );
            }
            assert_outer();
            assert!(!inner.async_bif_vm_state.is_executing());
            let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut drive = inner.drive_context();
                assert!(matches!(drive.run_one(), RunResult::Drained));
                async_bif::set_slot_pid_only(&drive.async_bif_vm_state, inner_pid.clone());
                resource_registry::set_current_process(inner_pid.clone());
                panic!("injected nested scheduler unwind");
            }));
            assert!(unwound.is_err());
            assert_outer();
            assert!(!inner.async_bif_vm_state.is_executing());
        }

        assert!(
            dreamvm_resources::blocking_pool::current().is_none(),
            "dropping the scheduler-global guard must clear the thread-local"
        );
        assert!(dreamvm_bif_erlang::current_vm().is_none());
        assert!(async_bif::current_vm_state().is_none());
        assert!(async_bif::owning_pid_attribution().is_none());
        assert!(resource_registry::ResourceOwner::current().is_err());
        assert!(dreamvm_timer::snapshot_virtual_clock().is_none());
    }
}

#[cfg(all(test, feature = "beam"))]
mod terminal_preadmission_tests {
    use super::*;

    #[test]
    fn active_terminal_allocation_refusal_preserves_real_beam_entry() {
        let outcome = std::thread::Builder::new()
            .name("terminal-preadmission".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let mut bifs = dreamvm_bif_erlang::BifTable::new();
                bifs.extend_process_bif_resolver();
                let mut scheduler = Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs)
                    .expect("qualified test VM clock");
                let beam =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
                        .expect("parse committed arithmetic fixture");
                let module =
                    dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref())
                        .expect("lower arithmetic fixture");
                let module = scheduler
                    .activate_portable_module(Arc::new(module))
                    .expect("activate arithmetic fixture");
                let function = scheduler.atom_table().intern("add").unwrap();
                let entry = scheduler
                    .prepare_selected_direct_entry(
                        function,
                        &[
                            erly_etf::Term::SmallInteger(1),
                            erly_etf::Term::SmallInteger(2),
                        ],
                    )
                    .expect("prepare selected arithmetic arguments");
                let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
                let ip = scheduler
                    .kernel
                    .with_beam_task(&pid, |task| task.interp.ip)
                    .expect("entry retains its real Task");
                crate::task::reject_next_materialization_seat_allocation_for_test();
                assert!(
                    matches!(scheduler.run_one(), RunResult::Yielded(ref target) if target == &pid)
                );
                assert_eq!(
                    scheduler.kernel.with_beam_task(&pid, |task| task.interp.ip),
                    Some(ip)
                );
                assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
                assert!(scheduler.kernel.resident_pid(&pid).is_some());
                crate::process_kernel::reject_next_terminal_cleanup_allocation_for_test();
                assert!(
                    matches!(scheduler.run_one(), RunResult::Yielded(ref target) if target == &pid)
                );
                assert_eq!(
                    scheduler.kernel.with_beam_task(&pid, |task| task.interp.ip),
                    Some(ip)
                );
                assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
                assert!(scheduler.kernel.resident_pid(&pid).is_some());
                let mut result = None;
                for _ in 0..400 {
                    match scheduler.run_one() {
                        RunResult::Exited(target, _, value) if target == pid => {
                            result = Some(
                                dreamvm_etf::owned_to_etf(value).expect("export arithmetic result"),
                            );
                            break;
                        }
                        RunResult::Exception(target, error) if target == pid => {
                            panic!("arithmetic failed: {error:?}")
                        }
                        RunResult::Drained => scheduler.park_for_io_public(1),
                        _ => {}
                    }
                }
                assert_eq!(
                    result.and_then(|value| erly_etf::term_to_i64(&value)),
                    Some(3)
                );
                assert!(scheduler.kernel.resident_pid(&pid).is_none());
                assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
                assert!(matches!(scheduler.run_one(), RunResult::Drained));
            })
            .expect("spawn canonical interpreter stack")
            .join();
        if let Err(incident) = outcome {
            std::panic::resume_unwind(incident);
        }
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
    use dreamvm_process::{GcRequest, Signal, SystemTaskKind};
    use erly_symbols::Atom;

    fn on_beam_stack(run: fn()) {
        let outcome = std::thread::Builder::new()
            .name("suspended-signal-service".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(run)
            .expect("spawn canonical interpreter stack")
            .join();
        if let Err(incident) = outcome {
            std::panic::resume_unwind(incident);
        }
    }

    // Selected owner publication and observation each retain their stages.
    // Use the neighboring signal oracle's bounded observation allowance.
    const OBSERVATION_BUDGET: usize = 400;

    fn drive_until(sched: &mut Scheduler, mut ready: impl FnMut(&mut Scheduler) -> bool) {
        for _ in 0..OBSERVATION_BUDGET {
            if ready(sched) {
                return;
            }
            if matches!(sched.run_one(), RunResult::Drained) {
                sched.park_for_io_public(1);
            }
        }
        assert!(
            ready(sched),
            "selected owner completion within observation bound"
        );
    }

    fn observe_liveness(
        sched: &mut Scheduler,
        wait: &mut dreamvm_resources::ProcessLivenessWait,
    ) -> std::task::Poll<bool> {
        let mut result = std::task::Poll::Pending;
        drive_until(sched, |_| {
            result = poll_liveness(wait);
            result.is_ready()
        });
        result
    }

    fn take_mailbox(sched: &mut Scheduler, pid: &DreamPid) -> Option<OwnedTerm> {
        for _ in 0..OBSERVATION_BUDGET {
            match sched.test_take_mailbox_message(pid) {
                Ok(message) => return message,
                Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => {}
                Err(failure) => panic!("exact mailbox observation failed: {failure:?}"),
            }
        }
        panic!("mailbox detach completes within observation bound");
    }

    fn new_scheduler() -> Scheduler {
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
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

    fn poll_liveness(wait: &mut dreamvm_resources::ProcessLivenessWait) -> std::task::Poll<bool> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::future::Future::poll(std::pin::Pin::new(wait), &mut context)
    }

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

    #[cfg(feature = "test-observability")]
    #[test]
    fn completed_private_signal_suspension_accepts_resume_before_receive_reentry() {
        on_beam_stack(
            completed_private_signal_suspension_accepts_resume_before_receive_reentry_on_stack,
        );
    }

    #[cfg(feature = "test-observability")]
    fn completed_private_signal_suspension_accepts_resume_before_receive_reentry_on_stack() {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};
        use erly_etf::Term;

        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched = Scheduler::new(AtomTable::default(), bifs).unwrap();
        // suspend_process/1 is the real OTP wrapper around the canonical
        // erts_internal:suspend_process/2 provider, even in this bare runtime.
        let [_, receiver, controller_module] = [
            "otp/erlang",
            "selected_send_destinations",
            "fenced_etf_encode",
        ]
        .map(|name| {
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
                .expect("parse committed suspension consumer");
            let module = dreamvm_ir::lower(&beam, sched.arc_environment().bifs.bif_table.as_ref())
                .expect("lower committed suspension consumer");
            sched.activate_portable_module(Arc::new(module)).unwrap()
        });
        let target = sched.spawn_activated_module(
            receiver,
            EntryPoint {
                function: sched.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        drive_until(&mut sched, |sched| {
            status_of(sched, &target) == Some(ProcessStatus::Waiting)
        });
        let clock = sched.enable_virtual_clock();
        clock.freeze();
        let _globals = sched.install_vm_globals();
        assert!(sched.kernel.pending_resident_action_front().is_none());
        let entry = sched
            .prepare_selected_direct_entry(
                sched.atom_table().intern("suspend_then_resume").unwrap(),
                &[Term::Pid(target.to_erly())],
            )
            .unwrap();
        let controller =
            sched.spawn_activated_module(controller_module, entry, SpawnOpts::default());
        // Retain this real producer's accepted Arrival before background
        // intake can apply the hold in the same controller turn.
        crate::process_kernel::ProcessKernel::test_force_next_selected_resident_action_install_retry();
        let mut suspension_staged = false;
        for _ in 0..OBSERVATION_BUDGET {
            if sched.kernel.resident_has_staged_ingress(&target)
                && sched.test_with_resident(&controller, |process| {
                    process.status == ProcessStatus::TrapWaiting
                }) == Some(true)
            {
                suspension_staged = true;
                break;
            }
            match sched.run_one() {
                RunResult::Exception(pid, error) if pid == target || pid == controller => {
                    panic!("real suspension producer setup: {error:?}");
                }
                RunResult::Exited(pid, reason, _) if pid == target || pid == controller => {
                    panic!("suspension producer retired before request acceptance: {reason:?}");
                }
                RunResult::Drained => sched.park_for_io_public(1),
                _ => {}
            }
        }
        assert!(
            suspension_staged,
            "real suspension request reaches its original Arrival before intake: target={:?}, controller={:?}, staged={}, action_front={:?}, service={}, prefix={:?}",
            sched.test_with_resident(&target, |process| (
                process.status.clone(),
                process.synchronous_port_call,
                process.pending_trap.is_some(),
                process.pending_signal_len(),
            )),
            sched.test_with_resident(&controller, |process| (
                process.status.clone(),
                process.synchronous_port_call,
                process.pending_trap.is_some(),
                process.pending_signal_len(),
            )),
            sched.kernel.resident_has_staged_ingress(&target),
            sched.kernel.pending_resident_action_front(),
            sched.kernel.resident_has_pending_service(&target),
            sched
                .kernel
                .residents
                .resident_required_inbox_prefix(&target)
        );

        assert_eq!(
            sched.kernel.pending_resident_action_front(),
            Some(target.clone())
        );
        assert_eq!(
            sched.test_with_resident(&target, |process| (
                process.status.clone(),
                process.has_suspend_hold(),
                process.pending_signal_len(),
                process.inbox.signal_len(),
            )),
            Some((ProcessStatus::Waiting, false, 1, 0)),
            "the real suspension remains accepted but uninstalled"
        );

        // Select the original receive fetch before background Action intake.
        // Its normal Service returns a paid receipt to the actual LoopRec,
        // which must then select the private suspension cohort itself.
        let mut lease = sched.kernel.residents.lease_pid(&target).unwrap().unwrap();
        assert_eq!(
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    resident.begin_inbox_fetch(ResidentInboxFetchKind::Receive)
                })
                .unwrap(),
            ResidentInboxFetchStep::Service { charge: true }
        );
        lease.retain_immediate_general_service();
        lease.restore_origin().unwrap();
        // The existing fault covers two installation attempts. Consume any
        // remainder through this captured Fetch's original Service, advancing
        // only to that same owner's recorded retry deadline.
        for _ in 0..3 {
            sched.drain_pending_resident_services();
            if sched.kernel.required_inbox_prefix_ready(&target) {
                break;
            }
            let pending = sched.kernel.residents.pending_service_front().unwrap();
            assert_eq!(pending.pid(), &target);
            let delay = pending
                .retry
                .retry_not_before_ms
                .saturating_sub(dreamvm_timer::now_ms());
            clock.advance(std::time::Duration::from_millis(delay));
        }
        assert!(sched.kernel.required_inbox_prefix_ready(&target));
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Runnable));
        assert!(matches!(sched.run_one(), RunResult::Waiting(ref pid) if pid == &target));
        assert!(matches!(
            sched
                .kernel
                .residents
                .resident_required_inbox_prefix(&target),
            Ok(Some(crate::resident_store::RequiredInboxPrefix::Draining {
                reason: crate::resident_store::RequiredInboxPrefixReason::PrivateSignals,
                staged_left: 0,
            }))
        ));

        assert!(
            sched
                .kernel
                .with_beam_task(&target, |task| {
                    task.reduction_accounting.open && task.interp.fcalls > 0
                })
                .unwrap(),
            "the original receive prefix retains its Service allowance"
        );
        for _ in 0..OBSERVATION_BUDGET {
            if sched.test_with_resident(&target, |process| {
                process.status == ProcessStatus::Suspended
                    && process.has_suspend_hold()
                    && process.pending_signal_len() == 0
            }) == Some(true)
            {
                break;
            }
            let _ = sched.run_one();
            if let Some(delay) = sched.time_until_next_timer() {
                // Suspension's existing timer-custody phase may need its
                // original retry. Advance only to that owner's due time.
                clock.advance(delay);
            }
        }
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert!(
            sched
                .kernel
                .with_beam_task(&target, |task| { !task.reduction_accounting.open })
                .unwrap(),
            "the actual suspension closes the original logical allowance"
        );
        assert_eq!(
            sched.test_with_resident(&target, |process| process.suspend_count()),
            Some(1)
        );
        let lease = sched.kernel.residents.lease_pid(&target).unwrap().unwrap();
        assert!(!lease.origin_is_queued(), "the hold publishes no BEAM seat");
        lease.restore_origin().unwrap();

        let publish = |sched: &mut Scheduler, destination: &DreamPid, value| {
            let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
                dreamvm_term::OwnedTerm::portable_atom(value),
            )
            .into_local_message(
                false,
                dreamvm_resources::SelectedMessageFrom::Process(controller.clone()),
            );
            let delivery = sched
                .kernel
                .state()
                .prepare_resident_delivery_route(destination)
                .unwrap()
                .unwrap()
                .prepare_user_message(message)
                .unwrap();
            assert!(
                sched
                    .kernel
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .unwrap()
            );
        };
        publish(&mut sched, &target, Atom::known("held_first"));
        publish(&mut sched, &target, Atom::known("held_second"));
        sched.drain_resident_signal_wakeups();
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        let lease = sched.kernel.residents.lease_pid(&target).unwrap().unwrap();
        assert!(!lease.origin_is_queued(), "the hold publishes no BEAM seat");
        lease.restore_origin().unwrap();
        publish(&mut sched, &controller, Atom::known("resume"));

        let mut target_result = None;
        let mut controller_result = None;
        for _ in 0..OBSERVATION_BUDGET {
            match sched.run_one() {
                RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value)
                    if pid == target =>
                {
                    target_result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                }
                RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value)
                    if pid == controller =>
                {
                    controller_result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                }
                RunResult::Exception(pid, error) if pid == target || pid == controller => {
                    panic!("real private-cohort suspension consumer: {error:?}");
                }
                _ => {}
            }
            if target_result.is_some() && controller_result.is_some() {
                break;
            }
            if let Some(delay) = sched.time_until_next_timer() {
                clock.advance(delay);
            }
        }
        assert_eq!(
            controller_result,
            Some(Term::Atom(Atom::known("resumed"))),
            "the same real controller must complete its accepted Resume"
        );
        assert_eq!(
            target_result,
            Some(Term::Tuple(vec![
                Term::Atom(Atom::known("held_first")),
                Term::Atom(Atom::known("held_second")),
            ])),
            "the original receives return held payloads in order only after Resume"
        );
        assert!(!sched.test_contains_resident(&target));
        assert!(!sched.test_contains_resident(&controller));
    }

    #[test]
    fn beam_signal_service_keeps_a_consumed_prefix_immediate() {
        on_beam_stack(beam_signal_service_keeps_a_consumed_prefix_immediate_on_stack);
    }

    fn beam_signal_service_keeps_a_consumed_prefix_immediate_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "service_progress_target");
        let requester = park_receiver(&mut sched, "service_progress_requester");
        let clock = sched.enable_virtual_clock();
        clock.freeze();
        let _globals = sched.install_vm_globals();
        let now = dreamvm_timer::now_ms();
        let first = stage_liveness_request(&mut sched, &requester, &target);
        let second = stage_liveness_request(&mut sched, &requester, &target);

        // Action installs the first control and retains the original suffix.
        sched.drain_resident_signal_wakeups();
        assert_eq!(
            sched.test_with_resident(&target, |process| process.pending_signal_len()),
            Some(2)
        );
        sched.drain_pending_resident_services();
        let pending = sched.kernel.residents.pending_service_front().unwrap();
        assert_eq!(pending.pid(), &target);
        assert_eq!(
            pending.retry.attempt, 0,
            "consumed control is real progress"
        );
        assert_eq!(pending.retry.retry_not_before_ms, now);
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Waiting));
        assert_eq!(
            sched.test_with_resident(&target, |process| process.pending_signal_len()),
            Some(1),
            "the same Service retains the unconsumed Arrival suffix"
        );

        // Frozen time cannot conceal an accidental retry deadline. Both
        // original replies must complete through their caller-ingress fences.
        for _ in 0..8 {
            sched.drain_resident_signal_wakeups();
            sched.drain_pending_resident_services();
        }
        assert_eq!(first.result(), Some(true));
        assert_eq!(second.result(), Some(true));
        let target_after_replies = sched.test_with_resident(&target, |process| {
            (
                process.status.clone(),
                process.inbox.message_len(),
                process.pending_signal_len(),
                process.has_staged_arrival(),
            )
        });
        assert_eq!(
            status_of(&sched, &target),
            Some(ProcessStatus::Waiting),
            "target after both liveness replies: {target_after_replies:?}, pending_service={}, pending_actions={}, queue_len={}",
            sched.kernel.resident_has_pending_service(&target),
            sched.kernel.pending_resident_action_len(),
            sched.kernel.residents.run_queue_observer().len(),
        );
        // Both control consumers retain their exhausted receive. Completing
        // the original reply fences does not publish an ordinary BEAM wake.
        assert_eq!(status_of(&sched, &requester), Some(ProcessStatus::Waiting));
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(!sched.kernel.resident_has_pending_service(&target));
        assert!(!sched.kernel.resident_has_pending_service(&requester));
        assert_eq!(
            sched.test_with_resident(&requester, |process| (
                process.inbox.message_len(),
                process.pending_signal_len()
            )),
            Some((0, 0))
        );
        for _ in 0..4 {
            sched.drain_resident_signal_wakeups();
            sched.drain_pending_resident_services();
        }
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Waiting));
        assert_eq!(first.result(), Some(true));
        assert_eq!(second.result(), Some(true));
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn refused_beam_arrival_keeps_the_existing_service_backoff() {
        on_beam_stack(refused_beam_arrival_keeps_the_existing_service_backoff_on_stack);
    }

    #[cfg(feature = "test-observability")]
    fn refused_beam_arrival_keeps_the_existing_service_backoff_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "service_refusal_target");
        let requester = park_receiver(&mut sched, "service_refusal_requester");
        let clock = sched.enable_virtual_clock();
        clock.freeze();
        let _globals = sched.install_vm_globals();
        let now = dreamvm_timer::now_ms();
        let wait = stage_liveness_request(&mut sched, &requester, &target);
        sched.nominate_selected_resident_service(&target, 0);
        crate::process_kernel::ProcessKernel::test_force_next_selected_resident_action_install_retry();

        sched.drain_pending_resident_services();
        let first = sched.kernel.residents.pending_service_front().unwrap();
        assert_eq!(first.pid(), &target);
        assert_eq!(first.retry.attempt, 1);
        assert_eq!(first.retry.retry_not_before_ms, now + 2);
        assert_eq!(wait.result(), None);
        assert_eq!(
            sched.test_with_resident(&target, |process| (
                process.pending_signal_len(),
                process.inbox.signal_len()
            )),
            Some((1, 0)),
            "refusal retains the exact uninstalled source"
        );
        sched.drain_pending_resident_services();
        assert_eq!(sched.kernel.residents.pending_service_front(), Some(first));

        clock.advance(std::time::Duration::from_millis(2));
        sched.drain_pending_resident_services();
        let second = sched.kernel.residents.pending_service_front().unwrap();
        assert_eq!(second.retry.attempt, 2);
        assert_eq!(second.retry.retry_not_before_ms, now + 6);
        assert_eq!(wait.result(), None);

        clock.advance(std::time::Duration::from_millis(4));
        for _ in 0..8 {
            sched.drain_resident_signal_wakeups();
            sched.drain_pending_resident_services();
        }
        assert_eq!(wait.result(), Some(true));
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Waiting));
        assert!(!sched.kernel.resident_has_pending_service(&target));
    }

    #[test]
    fn trap_waiting_liveness_barrier_drains_without_resuming_trap() {
        on_beam_stack(trap_waiting_liveness_barrier_drains_without_resuming_trap_on_stack);
    }

    fn trap_waiting_liveness_barrier_drains_without_resuming_trap_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "alive_trap_target");
        let requester = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_rescheduled(&target, |process| {
                process.status = ProcessStatus::TrapWaiting;
                process.pending_trap = Some(Box::pin(std::future::pending()));
            })
            .expect("target is resident");
        let mut wait = stage_liveness_request(&mut sched, &requester, &target);

        sched.drain_resident_signal_wakeups();

        assert_eq!(
            observe_liveness(&mut sched, &mut wait),
            std::task::Poll::Ready(true)
        );
        sched
            .test_with_resident(&target, |process| {
                assert_eq!(process.status, ProcessStatus::TrapWaiting);
                assert!(process.pending_trap.is_some());
            })
            .expect("the barrier does not retire the target");
    }

    #[test]
    fn suspended_liveness_barrier_is_owner_served_without_bytecode() {
        on_beam_stack(suspended_liveness_barrier_is_owner_served_without_bytecode_on_stack);
    }

    fn suspended_liveness_barrier_is_owner_served_without_bytecode_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "alive_suspended_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        let requester = sched.test_admit_resident(SpawnOpts::default());
        assert_eq!(
            sched
                .test_with_resident_mut_rescheduled(&target, |process| {
                    let hold = process
                        .prepare_selected_suspend_hold(suspender.clone())
                        .expect("the fixture admits its suspension hold");
                    let count = process.commit_selected_suspend_hold(hold);
                    process.status = ProcessStatus::Suspended;
                    count
                })
                .expect("the suspension target remains seated"),
            1
        );
        let mut wait = stage_liveness_request(&mut sched, &requester, &target);

        sched.drain_resident_signal_wakeups();

        assert_eq!(
            observe_liveness(&mut sched, &mut wait),
            std::task::Poll::Ready(true)
        );
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
    }

    #[test]
    fn fatal_signal_prefix_retires_liveness_barrier_as_false() {
        on_beam_stack(fatal_signal_prefix_retires_liveness_barrier_as_false_on_stack);
    }

    fn fatal_signal_prefix_retires_liveness_barrier_as_false_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "alive_fatal_target");
        let from = sched.test_admit_resident(SpawnOpts::default());
        let requester = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_rescheduled(&target, |process| {
                process.status = ProcessStatus::TrapWaiting;
                process.pending_trap = Some(Box::pin(std::future::pending()));
                process.push_signal(Signal::Exit {
                    from,
                    origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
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

        assert_eq!(
            observe_liveness(&mut sched, &mut wait),
            std::task::Poll::Ready(false)
        );
        drive_until(&mut sched, |sched| !sched.test_contains_resident(&target));
        assert!(!sched.test_contains_resident(&target));
    }

    #[test]
    fn hibernated_liveness_barrier_is_served_off_lane() {
        on_beam_stack(hibernated_liveness_barrier_is_served_off_lane_on_stack);
    }

    fn hibernated_liveness_barrier_is_served_off_lane_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "alive_hibernated_target");
        let requester = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_rescheduled(&target, |process| {
                process.status = ProcessStatus::Hibernated;
            })
            .expect("target is resident");
        let mut wait = stage_liveness_request(&mut sched, &requester, &target);

        sched.drain_resident_signal_wakeups();

        assert_eq!(
            observe_liveness(&mut sched, &mut wait),
            std::task::Poll::Ready(true)
        );
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Hibernated));
    }

    #[test]
    fn persistent_term_holder_finishes_before_literal_release_prefix_and_send() {
        on_beam_stack(|| {
            let mut sched = new_scheduler();
            let parent = park_receiver(&mut sched, "literal_release_parent");
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "max_heap_size_policy_probe",
            ))
            .expect("parse committed persistent-term fixture");
            let module = dreamvm_ir::lower(&beam, sched.env.bifs.bif_table.as_ref())
                .expect("lower committed persistent-term fixture");
            let module = sched.activate_portable_module(Arc::new(module)).unwrap();
            let entry = sched
                .prepare_selected_direct_entry(
                    sched
                        .atom_table()
                        .intern("persistent_release_dependency_target")
                        .unwrap(),
                    &[
                        erly_etf::Term::Pid(parent.to_erly()),
                        erly_etf::Term::SmallInteger(92),
                    ],
                )
                .unwrap();
            let table = Arc::clone(&sched.env.persistent_term_table);
            let lookup_plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(23)?;
                let tuple = builder.tuple(&[value])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let (lookup_value, lookup_incident) =
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    sched.kernel.state().term_domain_lease(),
                    Vec::new(),
                    lookup_plan,
                    |atom: erly_symbols::Atom| sched.atom_table().intern(atom.as_str()),
                )
                .unwrap_or_else(|_| panic!("the unbound lookup binding builds its value"));
            assert!(!lookup_incident);
            table
                .put(OwnedTerm::portable_small(92).unwrap(), lookup_value)
                .unwrap();
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(7)?;
                let tuple = builder.tuple(&[value])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let (retired_value, incident) =
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    sched.kernel.state().term_domain_lease(),
                    Vec::new(),
                    plan,
                    |atom: erly_symbols::Atom| sched.atom_table().intern(atom.as_str()),
                )
                .unwrap_or_else(|_| panic!("the retired binding builds its value"));
            assert!(!incident);
            table
                .put(OwnedTerm::portable_small(91).unwrap(), retired_value)
                .unwrap();

            let target = sched.spawn_activated_module(module, entry, SpawnOpts::default());
            assert_eq!(
                sched
                    .test_with_resident_mut_rescheduled(&parent, |process| {
                        let hold = process
                            .prepare_selected_suspend_hold(target.clone())
                            .expect("the parent admits its suspension hold");
                        let count = process.commit_selected_suspend_hold(hold);
                        process.status = ProcessStatus::Suspended;
                        count
                    })
                    .expect("the parent remains a BEAM resident"),
                1
            );
            let mut captured = None;
            drive_until(&mut sched, |sched| {
                captured = sched
                    .kernel
                    .with_beam_task(&target, |task| {
                        task.interp.resident_persistent_term_generation()
                    })
                    .flatten();
                captured.is_some()
            });
            let generation = captured.expect("the real CallExt retains its generation");
            assert_eq!(
                sched.test_with_resident(&parent, |process| process.inbox.message_len()),
                Some(0),
                "the following send has not run"
            );
            assert!(table.erase(OwnedTerm::portable_small(91).unwrap()).unwrap());
            let queue = Arc::clone(&sched.env.literal_release_queue);
            assert!(queue.has_releases());
            let targets = sched
                .kernel
                .state()
                .try_snapshot_literal_release_targets()
                .unwrap();
            assert!(targets.iter().any(|captured| captured.pid() == &target));
            let mut staged = false;
            for _ in 0..targets.len() {
                assert!(queue.has_releases(), "the original source remains queued");
                sched.kernel.drive_persistent_literal_releases();
                let _ = sched.kernel.drain_selected_resident_staging(&target, None);
                staged = sched
                    .kernel
                    .with_resident(&target, |process| {
                        process
                            .inbox
                            .signal_iter()
                            .any(|signal| matches!(signal, Signal::LiteralRelease { .. }))
                    })
                    .unwrap_or(false);
                if staged {
                    break;
                }
            }
            assert!(staged, "the real holder receives its captured release");
            let _ = sched.kernel.drain_selected_signals_with_progress(
                &target,
                &mut sched.io.port_table,
                &sched.env.socket_delivery_registry,
                &mut false,
            );
            drive_until(&mut sched, |sched| {
                sched
                    .kernel
                    .with_resident(&target, |process| {
                        process.persistent_literal_release_waits_for(generation)
                    })
                    .unwrap_or(false)
            });
            assert_eq!(
                sched
                    .kernel
                    .with_beam_task(&target, |task| {
                        task.interp.resident_persistent_term_generation()
                    })
                    .flatten(),
                Some(generation),
                "the dependency is the original CallExt holder"
            );
            assert!(
                sched.kernel.has_required_inbox_prefix(&target),
                "the accepted release owns the required Inbox prefix"
            );
            assert_eq!(
                sched.test_with_resident(&parent, |process| process.inbox.message_len()),
                Some(0)
            );

            let mut observed_postlude_stop = false;
            let mut observed_send = false;
            for _ in 0..OBSERVATION_BUDGET {
                sched.drain_resident_signal_wakeups();
                let holder = sched
                    .kernel
                    .with_beam_task(&target, |task| {
                        task.interp.resident_persistent_term_generation()
                    })
                    .flatten();
                let release_pending = sched
                    .kernel
                    .with_resident(&target, |process| {
                        process.has_pending_persistent_literal_release()
                    })
                    .unwrap_or(false);
                let prefix_pending = sched.kernel.has_required_inbox_prefix(&target);
                let messages = sched
                    .test_with_resident(&parent, |process| process.inbox.message_len())
                    .unwrap_or(0);
                if release_pending || prefix_pending {
                    assert_eq!(messages, 0, "user send ran before release service");
                }
                if holder.is_none() && release_pending && messages == 0 {
                    observed_postlude_stop = true;
                }
                if messages != 0 {
                    assert_eq!(messages, 1, "the original send executes once");
                    assert!(holder.is_none(), "the original result has committed");
                    assert!(!release_pending && !prefix_pending);
                    observed_send = true;
                    break;
                }
                match sched.run_one() {
                    RunResult::Exception(pid, error) if pid == target => {
                        panic!("persistent-term holder failed: {error:?}");
                    }
                    RunResult::Exited(pid, reason, _) if pid == target => {
                        panic!("holder exited before the following send: {reason:?}");
                    }
                    RunResult::Drained => sched.park_for_io_public(1),
                    _ => {}
                }
            }
            assert!(
                observed_postlude_stop,
                "the postlude stops before the next opcode"
            );
            assert!(observed_send, "the original following send becomes visible");
            let sent = take_mailbox(&mut sched, &parent).expect("the original send arrives");
            assert_eq!(
                dreamvm_etf::owned_to_etf(sent).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(Atom::known("release_dependency_after_get")),
                    erly_etf::Term::Pid(target.to_erly()),
                    erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(23)]),
                ])
            );
            assert!(take_mailbox(&mut sched, &parent).is_none());
            drive_until(&mut sched, |_| !queue.has_releases());
            assert_eq!(
                sched.kernel.with_resident(&target, |process| {
                    process.has_pending_selected_system_tasks() || process.has_pending_signals()
                }),
                Some(false),
                "the exact release and its Inbox continuation settle"
            );
        });
    }

    #[test]
    fn inline_persistent_term_get_completes_in_turn_without_holder() {
        on_beam_stack(|| {
            let mut sched = new_scheduler();
            let parent = park_receiver(&mut sched, "inline_persistent_term_parent");
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "max_heap_size_policy_probe",
            ))
            .expect("parse committed persistent-term fixture");
            let module = dreamvm_ir::lower(&beam, sched.env.bifs.bif_table.as_ref())
                .expect("lower committed persistent-term fixture");
            let module = sched.activate_portable_module(Arc::new(module)).unwrap();
            let entry = sched
                .prepare_selected_direct_entry(
                    sched
                        .atom_table()
                        .intern("persistent_release_dependency_target")
                        .unwrap(),
                    &[
                        erly_etf::Term::Pid(parent.to_erly()),
                        erly_etf::Term::SmallInteger(92),
                    ],
                )
                .unwrap();
            sched
                .env
                .persistent_term_table
                .put(
                    OwnedTerm::portable_small(92).unwrap(),
                    OwnedTerm::portable_small(23).unwrap(),
                )
                .unwrap();
            let target = sched.spawn_activated_module(module, entry, SpawnOpts::default());
            assert_eq!(
                sched
                    .test_with_resident_mut_rescheduled(&parent, |process| {
                        let hold = process
                            .prepare_selected_suspend_hold(target.clone())
                            .expect("the parent admits its suspension hold");
                        let count = process.commit_selected_suspend_hold(hold);
                        process.status = ProcessStatus::Suspended;
                        count
                    })
                    .expect("the parent remains a BEAM resident"),
                1
            );
            let _ = sched.run_one();
            assert_eq!(
                sched
                    .kernel
                    .with_beam_task(&target, |task| {
                        task.interp.resident_persistent_term_generation()
                    })
                    .flatten(),
                None,
                "inline persistent_term:get completes in-turn without installing a holder"
            );
            let sent = take_mailbox(&mut sched, &parent).expect("the in-turn send arrives");
            assert_eq!(
                dreamvm_etf::owned_to_etf(sent).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(Atom::known("release_dependency_after_get")),
                    erly_etf::Term::Pid(target.to_erly()),
                    erly_etf::Term::SmallInteger(23),
                ])
            );
        });
    }

    #[test]
    fn parked_literal_release_continuation_enters_original_service() {
        on_beam_stack(|| {
            let mut sched = new_scheduler();
            let target = park_receiver(&mut sched, "parked_literal_release_target");
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(7)?;
                let tuple = builder.tuple(&[value])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let (value, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                sched.kernel.state().term_domain_lease(),
                Vec::new(),
                plan,
                |atom: erly_symbols::Atom| sched.atom_table().intern(atom.as_str()),
            )
            .unwrap_or_else(|_| panic!("the release fixture builds its original value"));
            assert!(!incident);
            let table = Arc::clone(&sched.env.persistent_term_table);
            let key = || OwnedTerm::portable_small(1).unwrap();
            table.put(key(), value).unwrap();
            assert!(table.erase(key()).unwrap());
            let queue = Arc::clone(&sched.env.literal_release_queue);
            assert!(queue.has_releases());

            // Isolate the post-admission scheduler boundary from ingress
            // classification: this real release reaches its retained marker.
            let targets = sched
                .kernel
                .state()
                .try_snapshot_literal_release_targets()
                .unwrap();
            assert!(targets.iter().any(|captured| captured.pid() == &target));
            let mut staged = false;
            for _ in 0..targets.len() {
                assert!(queue.has_releases(), "the original source remains queued");
                sched.kernel.drive_persistent_literal_releases();
                let _ = sched.kernel.drain_selected_resident_staging(&target, None);
                staged = sched
                    .kernel
                    .with_resident(&target, |process| {
                        process
                            .inbox
                            .signal_iter()
                            .any(|signal| matches!(signal, Signal::LiteralRelease { .. }))
                    })
                    .unwrap_or(false);
                if staged {
                    break;
                }
            }
            assert!(staged, "the captured target receives its original release");
            let _ = sched.kernel.drain_selected_signals_with_progress(
                &target,
                &mut sched.io.port_table,
                &sched.env.socket_delivery_registry,
                &mut false,
            );
            assert!(
                sched
                    .kernel
                    .with_resident(&target, |process| {
                        process.has_pending_persistent_literal_release()
                            && process.has_pending_signals()
                    })
                    .unwrap_or(false)
            );
            assert!(!sched.kernel.gc_source_is_frozen(&target));

            drive_until(&mut sched, |_| !queue.has_releases());
            assert_eq!(
                sched.kernel.with_resident(&target, |process| {
                    process.has_pending_selected_system_tasks() || process.has_pending_signals()
                }),
                Some(false),
                "the original release and its Inbox continuation both settle"
            );
            assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Waiting));
        });
    }

    /// The production `erts_internal:request_system_task` route against a
    /// suspended parked target: the owner serves the GC off-slot, replies to
    /// the requester, consumes the armed one-shot, charges the parked process
    /// the collection's reductions, and never publishes the saved task. A
    /// second serve pass finds nothing (no double reply, no leaked request).
    #[test]
    fn suspended_service_serves_system_gc_once_and_consumes_the_one_shot() {
        on_beam_stack(suspended_service_serves_system_gc_once_and_consumes_the_one_shot_on_stack);
    }

    fn suspended_service_serves_system_gc_once_and_consumes_the_one_shot_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_gc_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        let requester = sched.test_admit_resident(SpawnOpts::default());

        assert_eq!(
            sched
                .test_with_resident_mut_rescheduled(&target, |process| {
                    let hold = process
                        .prepare_selected_suspend_hold(suspender.clone())
                        .expect("the fixture admits its suspension hold");
                    let count = process.commit_selected_suspend_hold(hold);
                    process.status = ProcessStatus::Suspended;
                    count
                })
                .expect("the suspension target remains seated"),
            1
        );
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));

        let route = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(&target)
            .expect("the current target route reserves")
            .expect("the suspended target remains live");
        let mut roles = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1)
            .expect("the request identifier role reserves");
        roles.push(dreamvm_term::OwnedTerm::portable_small(42).unwrap());
        let roles = dreamvm_term::OwnedTermCohort::from_preallocated(roles)
            .expect("the exact request role is sealed");
        let delivery = route
            .prepare_system_task(
                roles,
                requester.clone(),
                SystemTaskKind::GarbageCollect {
                    mode: GcRequest::Major,
                },
                None,
            )
            .expect("the current producer binds the task to its target");
        let queued = sched
            .kernel
            .with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
            })
            .expect("the task publishes without a retirement incident");
        assert!(queued, "a live suspended target accepts the system task");
        let reds_before = reductions_of(&sched, &target);

        // The production wake route: the queued signal's wakeup is drained at
        // the scheduler boundary and lands in the `Suspended` arm.
        sched.drain_resident_signal_wakeups();

        drive_until(&mut sched, |sched| {
            sched
                .test_with_resident(&requester, |process| process.inbox.message_len() == 1)
                .unwrap_or(false)
        });
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        sched
            .test_with_resident(&target, |target_proc| {
                assert!(
                    target_proc.flags.gc_request.is_none(),
                    "the served GC request must be cleared"
                );
            })
            .expect("target is live");
        let expected_reply = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(Atom::known("garbage_collect")),
            erly_etf::Term::SmallInteger(42),
            erly_etf::Term::Atom(Atom::known("true")),
        ]);
        let reply =
            take_mailbox(&mut sched, &requester).expect("the requester receives the GC result");
        assert_eq!(dreamvm_etf::owned_to_etf(reply).unwrap(), expected_reply);
        assert!(take_mailbox(&mut sched, &requester).is_none());
        assert!(
            reductions_of(&sched, &target) > reds_before,
            "the collection's reduction cost is charged to the parked process"
        );

        // A second pass over the same resident must find nothing to serve.
        sched.service_suspended_process_signals(&target);
        assert!(
            take_mailbox(&mut sched, &requester).is_none(),
            "no double service"
        );
    }

    /// The parked collection owner publishes a completed GC reply itself.
    /// VM accounting must already include that collection when it returns,
    /// before a sibling requester can consume the successful reply.
    #[test]
    fn parked_gc_owner_records_accounting_before_reply_completion() {
        on_beam_stack(parked_gc_owner_records_accounting_before_reply_completion_on_stack);
    }

    fn parked_gc_owner_records_accounting_before_reply_completion_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "accounted_gc_target");
        let requester = sched.test_admit_resident(SpawnOpts::default());

        let before = sched.env.vm_registries.gc_accounting.totals().0;
        for (phase, ids) in [&[42_u8, 43][..], &[44_u8][..]].into_iter().enumerate() {
            for id in ids {
                let route = sched
                    .kernel
                    .state()
                    .prepare_resident_delivery_route(&target)
                    .expect("the current target route reserves")
                    .expect("the parked target remains live");
                let mut roles = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1)
                    .expect("the request identifier role reserves");
                roles.push(dreamvm_term::OwnedTerm::portable_small(i64::from(*id)).unwrap());
                let roles = dreamvm_term::OwnedTermCohort::from_preallocated(roles)
                    .expect("the exact request role is sealed");
                let delivery = route
                    .prepare_system_task(
                        roles,
                        requester.clone(),
                        SystemTaskKind::GarbageCollect {
                            mode: GcRequest::Major,
                        },
                        None,
                    )
                    .expect("the current producer binds the task to its target");
                let queued = sched
                    .kernel
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .expect("the task publishes without a retirement incident");
                assert!(queued, "a live parked target accepts the system task");
            }
            // Capture this complete request cohort before folding it. Each
            // signal boundary retains the original required-prefix owner.
            let mut lease = sched.kernel.residents.lease_pid(&target).unwrap().unwrap();
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    resident.begin_control_signal_fetch();
                })
                .unwrap();
            lease.restore_origin().unwrap();
            for _ in ids {
                assert!(matches!(
                    sched.kernel.drain_selected_resident_staging_with_intent(
                        &target,
                        None,
                        crate::process_kernel::ResidentStagedDrainIntent::RequiredInboxPrefix,
                        None,
                        None,
                    ),
                    crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary {
                        retirement_incident: false,
                    }
                ));
                assert!(sched.kernel.drain_selected_signals_with_progress(
                    &target,
                    &mut sched.io.port_table,
                    &sched.env.socket_delivery_registry,
                    &mut false,
                ));
            }
            assert!(sched.kernel.complete_required_inbox_prefix(&target));
            assert!(!sched.kernel.resident_has_staged_ingress(&target));
            assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Waiting));
            assert_eq!(
                sched.env.vm_registries.gc_accounting.totals().0,
                before + phase as u64
            );
            assert_eq!(
                sched.kernel.with_resident(&target, |process| {
                    assert_eq!(process.flags.gc_request, Some(GcRequest::Major));
                    process.prepare_selected_pending_system_gc().unwrap().len()
                }),
                Some(ids.len())
            );
            let outcome = sched
                .kernel
                .collect_parked_beam_process(&target, GcRequest::Major, &mut sched.io.port_table)
                .expect("the original parked BEAM owner admits collection")
                .expect("the accepted system GC completes");
            assert!(!outcome.1, "this collection must not kill its target");
            assert!(
                outcome.2.is_none(),
                "collection and reply have no retirement incident"
            );
            let expected_count = before + phase as u64 + 1;
            assert_eq!(
                sched.env.vm_registries.gc_accounting.totals().0,
                expected_count,
                "the owner records one completed collection, independent of reply count"
            );
            assert!(matches!(
                sched
                    .kernel
                    .drain_selected_resident_staging(&requester, None),
                crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                    retirement_incident: false,
                }
            ));
            for id in ids {
                let reply = take_mailbox(&mut sched, &requester)
                    .expect("the original requester receives each completed GC reply");
                assert_eq!(
                    dreamvm_etf::owned_to_etf(reply).unwrap(),
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(Atom::known("garbage_collect")),
                        erly_etf::Term::SmallInteger(*id),
                        erly_etf::Term::Atom(Atom::known("true")),
                    ])
                );
            }
            assert!(
                sched
                    .kernel
                    .collect_parked_beam_process(
                        &target,
                        GcRequest::Major,
                        &mut sched.io.port_table
                    )
                    .expect("the parked owner remains available")
                    .is_none()
            );
            assert_eq!(
                sched.env.vm_registries.gc_accounting.totals().0,
                expected_count,
                "a consumed collection must not be counted twice"
            );
            assert!(take_mailbox(&mut sched, &requester).is_none());
        }
    }

    #[test]
    fn completed_gc_spends_only_an_open_allowance_without_duplicate_public_work() {
        on_beam_stack(|| {
            for (open, remaining) in [(true, 100), (true, 1), (false, 1)] {
                let mut sched = new_scheduler();
                sched.kernel.claim_resident_home().unwrap();
                let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                    "gc_stats_probe",
                ))
                .unwrap();
                let module = dreamvm_ir::lower(&beam, sched.env.bifs.bif_table.as_ref()).unwrap();
                let module = sched.activate_portable_module(Arc::new(module)).unwrap();
                let run = sched.atom_table().intern("run").unwrap();
                let target = sched.spawn_activated_module(
                    module,
                    EntryPoint {
                        function: run,
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                let metrics = Arc::clone(&sched.env.vm_registries.runtime_metrics);
                let mut lease = sched.kernel.residents.lease_pid(&target).unwrap().unwrap();
                let original_ip = lease
                    .with_active_beam(|scope| {
                        let (task, _, _, mut resident) = scope.into_parts();
                        task.interp.seed_activated_dispatch_module(&task.module);
                        task.reduction_accounting
                            .begin_turn(&mut task.interp, &metrics);
                        task.interp.charge_reductions(37);
                        task.reduction_accounting.fold(
                            task.interp.current_slot_reductions(),
                            &metrics,
                            |spent| {
                                resident.process_mut().reductions += spent;
                                true
                            },
                        );
                        task.interp.bump_leave_reductions(remaining);
                        if !open {
                            task.reduction_accounting.close();
                        }
                        resident.process_mut().request_gc(GcRequest::Major);
                        // Resume the real post-dispatch collection owner without
                        // executing another instruction from the loaded fixture.
                        *resident.pending_gc = Some(Box::new([Some(PendingGc::PostDispatch(
                            PendingPostDispatchGc {
                                generation: resident.directory_generation(),
                                result: Some(Err(InterpError::InstructionService {
                                    resume_ip: task.interp.ip,
                                })),
                                owned_return_value: None,
                                post_effect: PostBeamSlotEffect::None,
                                on_load_returned: false,
                                selected_native_fiber_wait: false,
                                state: None,
                            },
                        ))]));
                        task.interp.ip
                    })
                    .unwrap();
                lease.restore_origin().unwrap();
                let before = reductions_of(&sched, &target);
                let runtime_before = metrics.reductions_total();
                let collections_before = sched.env.vm_registries.gc_accounting.totals().0;
                assert!(matches!(sched.run_one(), RunResult::Yielded(ref pid) if pid == &target));
                let gc_work = reductions_of(&sched, &target) - before;
                assert!(
                    gc_work > 0,
                    "the real collection charges its original process"
                );
                assert_eq!(metrics.reductions_total() - runtime_before, gc_work);
                assert_eq!(
                    sched.env.vm_registries.gc_accounting.totals().0,
                    collections_before + 1
                );
                sched
                    .kernel
                    .with_beam_task(&target, |task| {
                        assert_eq!(
                            task.interp.ip, original_ip,
                            "GC executes no guest instruction"
                        );
                        let debit = if open {
                            i32::try_from(gc_work).unwrap()
                        } else {
                            0
                        };
                        assert_eq!(task.interp.fcalls, remaining - debit);
                        assert_eq!(task.reduction_accounting.open, open);
                        assert_eq!(
                            task.reduction_accounting
                                .current_spent(task.interp.current_slot_reductions()),
                            0
                        );
                    })
                    .unwrap();
                if open && remaining == 100 {
                    let mut lease = sched.kernel.residents.lease_pid(&target).unwrap().unwrap();
                    lease
                        .with_active_beam(|scope| {
                            let (task, _, _, mut resident) = scope.into_parts();
                            task.interp.charge_reductions(3);
                            task.reduction_accounting.fold(
                                task.interp.current_slot_reductions(),
                                &metrics,
                                |spent| {
                                    resident.process_mut().reductions += spent;
                                    true
                                },
                            );
                        })
                        .unwrap();
                    lease.restore_origin().unwrap();
                    assert_eq!(reductions_of(&sched, &target) - before, gc_work + 3);
                    assert_eq!(metrics.reductions_total() - runtime_before, gc_work + 3);
                }
            }
        });
    }

    #[test]
    fn parked_system_gc_spends_retained_allowance_before_guest_reentry() {
        on_beam_stack(|| {
            for (open, remaining) in [(true, 100), (true, 1), (false, 1)] {
                let mut sched = new_scheduler();
                sched.kernel.claim_resident_home().unwrap();
                let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                    "gc_stats_probe",
                ))
                .unwrap();
                let module = dreamvm_ir::lower(&beam, sched.env.bifs.bif_table.as_ref()).unwrap();
                let module = sched.activate_portable_module(Arc::new(module)).unwrap();
                let run = sched.atom_table().intern("run").unwrap();
                let target = sched.spawn_activated_module(
                    module,
                    EntryPoint {
                        function: run,
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                let requester = sched.test_admit_resident(SpawnOpts::default());
                let metrics = Arc::clone(&sched.env.vm_registries.runtime_metrics);
                let mut lease = sched.kernel.residents.lease_pid(&target).unwrap().unwrap();
                let original_ip = lease
                    .with_active_beam(|scope| {
                        let (task, _, _, mut resident) = scope.into_parts();
                        task.interp.seed_activated_dispatch_module(&task.module);
                        task.reduction_accounting
                            .begin_turn(&mut task.interp, &metrics);
                        task.interp.charge_reductions(37);
                        task.reduction_accounting.fold(
                            task.interp.current_slot_reductions(),
                            &metrics,
                            |spent| {
                                resident.process_mut().reductions += spent;
                                true
                            },
                        );
                        task.interp.bump_leave_reductions(remaining);
                        if !open {
                            task.reduction_accounting.close();
                        }
                        resident.process_mut().status = ProcessStatus::Waiting;
                        resident.process_mut().synchronous_port_call = true;
                        task.interp.ip
                    })
                    .unwrap();
                lease.finish_parked();
                let route = sched
                    .kernel
                    .state()
                    .prepare_resident_delivery_route(&target)
                    .unwrap()
                    .unwrap();
                let roles = dreamvm_term::OwnedTermCohort::new(vec![
                    OwnedTerm::portable_small(42).unwrap(),
                ])
                .unwrap();
                let delivery = route
                    .prepare_system_task(
                        roles,
                        requester.clone(),
                        SystemTaskKind::GarbageCollect {
                            mode: GcRequest::Major,
                        },
                        None,
                    )
                    .unwrap();
                assert!(
                    sched
                        .kernel
                        .with_resident_owner(|owner| {
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                owner, delivery,
                            )
                        })
                        .unwrap()
                );
                let before = reductions_of(&sched, &target);
                let runtime_before = metrics.reductions_total();
                let collections_before = sched.env.vm_registries.gc_accounting.totals().0;
                for _ in 0..OBSERVATION_BUDGET {
                    sched.drain_resident_signal_wakeups();
                    sched.drain_pending_resident_services();
                    if sched.env.vm_registries.gc_accounting.totals().0 > collections_before {
                        break;
                    }
                }
                assert_eq!(
                    sched.env.vm_registries.gc_accounting.totals().0,
                    collections_before + 1
                );
                let gc_work = reductions_of(&sched, &target) - before;
                assert!(gc_work > 0);
                assert_eq!(metrics.reductions_total() - runtime_before, gc_work);
                sched
                    .kernel
                    .with_beam_task(&target, |task| {
                        assert_eq!(
                            task.interp.ip, original_ip,
                            "parked collection preserves the source continuation"
                        );
                        assert_eq!(
                            task.interp.fcalls,
                            remaining
                                - if open {
                                    i32::try_from(gc_work).unwrap()
                                } else {
                                    0
                                }
                        );
                        assert_eq!(task.reduction_accounting.open, open);
                        assert_eq!(
                            task.reduction_accounting
                                .current_spent(task.interp.current_slot_reductions()),
                            0
                        );
                    })
                    .unwrap();
                assert!(!sched.kernel.has_pending_gc_purpose(&target));
                assert_eq!(
                    sched
                        .kernel
                        .with_resident(&target, |process| process.has_pending_system_gc()),
                    Some(false)
                );
                if open && remaining == 1 {
                    sched
                        .kernel
                        .with_rescheduled_resident_mut(&target, |process| {
                            process.status = ProcessStatus::Runnable;
                        })
                        .unwrap();
                    assert!(
                        matches!(sched.run_one(), RunResult::Yielded(ref pid) if pid == &target)
                    );
                    let process_bifs = Arc::clone(&sched.env.bifs.process_bif_table);
                    let mut lease = sched.kernel.residents.lease_pid(&target).unwrap().unwrap();
                    lease
                        .with_active_beam(|scope| {
                            let (task, mut heap, _, _) = scope.into_parts();
                            assert!(
                                task.interp.ip > original_ip,
                                "zero-cost preparation reaches the real call"
                            );
                            assert_eq!(
                                task.interp.fcalls,
                                remaining - i32::try_from(gc_work).unwrap() - 1
                            );
                            assert!(!task.reduction_accounting.open);
                            let parsed = task
                                .interp
                                .parse_selected_introspect_request(
                                    &mut heap,
                                    &dreamvm_resources::IntrospectItems::CurrentFunction,
                                )
                                .unwrap();
                            let snapshot = task
                                .interp
                                .selected_introspect_execution_snapshot(
                                    &process_bifs,
                                    &mut heap,
                                    &parsed,
                                    &mut Vec::new(),
                                    false,
                                    0,
                                    false,
                                )
                                .unwrap();
                            assert_eq!(
                                snapshot.current,
                                Some((Atom::known("erlang"), Atom::known("process_info"), 2)),
                                "the original prebody stops before process_info returns or advances"
                            );
                            assert!(task.pending_resident_materialization.is_none());
                        })
                        .unwrap();
                    lease.restore_origin().unwrap();
                    assert_eq!(reductions_of(&sched, &target) - before, gc_work + 1);
                    assert_eq!(metrics.reductions_total() - runtime_before, gc_work + 1);
                }
            }
        });
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DeferredGcOrigin {
        SystemTask,
        SystemTaskStart,
        Running,
        RunningMinorBeforeFull,
    }

    #[test]
    fn deferred_system_gc_freezes_arrivals_and_retires_for_a_direct_kill() {
        on_beam_stack(|| {
            deferred_gc_freezes_arrivals_and_retires_for_a_direct_kill_on_stack(
                DeferredGcOrigin::SystemTask,
            )
        });
    }

    #[test]
    fn captured_system_gc_start_freezes_arrivals_until_collection() {
        on_beam_stack(|| {
            deferred_gc_freezes_arrivals_and_retires_for_a_direct_kill_on_stack(
                DeferredGcOrigin::SystemTaskStart,
            )
        });
    }

    #[test]
    fn deferred_running_gc_progresses_freezes_arrivals_and_retires_for_a_direct_kill() {
        on_beam_stack(|| {
            deferred_gc_freezes_arrivals_and_retires_for_a_direct_kill_on_stack(
                DeferredGcOrigin::Running,
            )
        });
    }

    #[test]
    fn deferred_running_first_minor_refusal_precedes_full_and_retires_for_kill() {
        on_beam_stack(|| {
            deferred_gc_freezes_arrivals_and_retires_for_a_direct_kill_on_stack(
                DeferredGcOrigin::RunningMinorBeforeFull,
            )
        });
    }

    fn deferred_gc_freezes_arrivals_and_retires_for_a_direct_kill_on_stack(
        origin: DeferredGcOrigin,
    ) {
        let start_edge = origin == DeferredGcOrigin::SystemTaskStart;
        let running = !matches!(
            origin,
            DeferredGcOrigin::SystemTask | DeferredGcOrigin::SystemTaskStart
        );
        let first_minor = origin == DeferredGcOrigin::RunningMinorBeforeFull;
        use dreamvm_trace::registry::{
            SelectedTraceDestination, SelectedTraceeAssociation, SelectedTraceePublication,
        };
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "deferred_gc_target");
        let requester = sched.test_admit_resident(SpawnOpts::default());
        let state_plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let item = builder.small(7)?;
            // A wide State needs multiple document-work slices without one
            // cursor-capacity admission for every level of a deep cons chain.
            let state = builder.tuple(&[item; 512])?;
            builder.select_result(state)
        })
        .unwrap();
        let (state, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            sched.kernel.state().term_domain_lease(),
            state_plan,
            |_| -> Result<AtomIndex, std::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        assert!(!incident);
        {
            let mut registry = sched.env.vm_registries.trace_write();
            let reservation = registry.reserve_selected_tracee(0, 1).unwrap();
            registry
                .publish_selected_tracee(
                    &reservation,
                    target.clone(),
                    SelectedTraceePublication::Set {
                        flags: dreamvm_trace::flags::TRACE_GC,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Module {
                                module: Atom::known("unloaded_gc_tracer"),
                                state,
                            },
                        ),
                    },
                )
                .unwrap();
        }
        sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_GC;
                process.flags.max_heap_size = (!start_edge).then_some(1);
                process.flags.max_heap_size_kill = true;
                process.flags.max_heap_size_error_logger = false;
                if running {
                    process.request_gc(if first_minor {
                        GcRequest::Minor
                    } else {
                        GcRequest::Major
                    });
                }
            })
            .unwrap();
        if start_edge {
            sched
                .test_with_resident_mut_rescheduled(&target, |process| {
                    process.status = ProcessStatus::Suspended;
                })
                .unwrap();
        }
        if first_minor {
            // Supply the actual selected Full/check-Minor boundary explicitly.
            // This owns phase ordering, not cross-engine capacity geometry.
            let (_state, residents, _absence) =
                sched.kernel.split_resident_gc_owner(&target).unwrap();
            let mut lease = residents.lease_pid(&target).unwrap().unwrap();
            lease.prevalidate_gc_root_scope().unwrap();
            lease
                .with_active_beam(|scope| {
                    let (task, heap, _store, resident) = scope.into_parts();
                    let before = heap.gc_info_observation();
                    let process = resident.process();
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let snapshot = RunningGcSnapshot {
                        contiguous_young_before_gc: before.young_contiguous_len,
                        young_limit: before.young_limit,
                        binary_vheap_full: before.bin_vheap > before.bin_vheap_size,
                        cold_allocation_pressure: before.cold_allocation_pressure,
                        received_fragment_words: process.inbox.received_fragment_words(),
                        gc_request: process.flags.gc_request,
                        trace_flags: process.flags.effective_trace_flags(),
                        max_heap_size: process.flags.max_heap_size,
                        max_heap_size_kill: process.flags.max_heap_size_kill,
                        max_heap_size_error_logger: process.flags.max_heap_size_error_logger,
                        max_heap_size_include_shared_binaries: process
                            .flags
                            .max_heap_size_include_shared_binaries,
                        min_heap_size: process.flags.min_heap_size,
                        message_queue_data_off_heap: process.message_queue_data_off_heap(),
                    };
                    let stack_guard = task
                        .interp
                        .stack_words
                        .saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
                    let request = dreamvm_gc::ProcessRegionCollectionRequest {
                        kind: dreamvm_term::RegionSetCollectionKind::Full,
                        min_heap_size: process.flags.min_heap_size,
                        capacity: dreamvm_gc::ProcessRegionCollectionCapacity::new(
                            stack_guard,
                            0,
                            0,
                        ),
                        max_heap: dreamvm_gc::ProcessRegionMaxHeapPolicy {
                            limit: process.flags.max_heap_size,
                            kill: process.flags.max_heap_size_kill,
                            include_shared_binaries: process
                                .flags
                                .max_heap_size_include_shared_binaries,
                            off_heap_mailbox: process.message_queue_data_off_heap(),
                            check_minor_before_full: true,
                        },
                    };
                    assert!(
                        resident
                            .pending_gc
                            .as_ref()
                            .is_none_or(|seat| seat[0].is_none())
                    );
                    let mut seat = resident
                        .pending_gc
                        .take()
                        .unwrap_or_else(|| Box::new([None]));
                    assert!(seat[0].is_none(), "the test starts with an empty GC seat");
                    retain_post_dispatch_gc(
                        &mut seat,
                        resident.directory_generation(),
                        Err(InterpError::WaitingForMessage {
                            resume_ip: task.interp.ip,
                        }),
                        None,
                        PostBeamSlotEffect::None,
                        false,
                        false,
                        snapshot,
                        x_extent,
                        y_extent,
                        false,
                        None,
                        None,
                        None,
                        Some(PendingSelectedGcPhase::CaptureStart(request)),
                    );
                    *resident.pending_gc = Some(seat);
                })
                .unwrap();
            lease.restore_origin().unwrap();
        }
        if running {
            // Drive the real receiver's original waiting outcome through the
            // running slot-boundary collector, without a system-task request.
            sched.wake_for_signal(target.clone());
            sched.drain_resident_signal_wakeups();
        } else {
            let route = sched
                .kernel
                .state()
                .prepare_resident_delivery_route(&target)
                .unwrap()
                .unwrap();
            let roles =
                dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_small(42).unwrap()])
                    .unwrap();
            let delivery = route
                .prepare_system_task(
                    roles,
                    requester.clone(),
                    SystemTaskKind::GarbageCollect {
                        mode: GcRequest::Major,
                    },
                    None,
                )
                .unwrap();
            assert!(
                sched
                    .kernel
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .unwrap()
            );
            let _ = sched.kernel.drain_selected_resident_staging(&target, None);
            // Empty storage is pre-admitted capacity, not an active GC purpose.
            assert!(
                sched
                    .kernel
                    .with_gc_seat_mut(&target, |seat| {
                        assert!(seat.is_none());
                        *seat = Some(Box::new([None]));
                    })
                    .is_some()
            );
            if start_edge {
                // The prepared-route fixture publishes directly, so nominate
                // the same Service normally coalesced by scheduler wakeup.
                sched
                    .kernel
                    .nominate_pending_resident_service(&target, 0, dreamvm_timer::now_ms())
                    .expect("the original parked Service retains the request");
            } else {
                let _ = sched.kernel.drain_selected_signals_with_progress(
                    &target,
                    &mut sched.io.port_table,
                    &sched.env.socket_delivery_registry,
                    &mut false,
                );
            }
        }
        let completed_before = sched.env.vm_registries.gc_accounting.totals();
        let mut held = false;
        for _ in 0..OBSERVATION_BUDGET {
            if running || start_edge {
                let _ = sched.run_one();
            } else {
                let outcome = sched
                    .kernel
                    .collect_parked_beam_process(
                        &target,
                        GcRequest::Major,
                        &mut sched.io.port_table,
                    )
                    .unwrap();
                assert!(
                    outcome.is_none(),
                    "the budgeted tracer retains the original collection"
                );
            }
            held = sched
                .kernel
                .with_gc_seat(&target, |seat| {
                    let pending = seat.as_ref()?.first()?.as_ref()?;
                    let (phase, trace) = match pending {
                        PendingGc::SystemTask(pending) => (&pending.phase, &pending.trace),
                        PendingGc::PostDispatch(pending) => match pending.state.as_ref()? {
                            PendingPostDispatchGcState::BeforeCollection {
                                phase, trace, ..
                            } => (phase, trace),
                        },
                    };
                    if first_minor && let Some(PendingSelectedGcPhase::Max(deferred)) = phase {
                        assert_eq!(
                            deferred.stage,
                            dreamvm_gc::ProcessRegionCollectionAdmissionStage::MinorBeforeFull
                        );
                    }
                    Some(
                        (if start_edge {
                            matches!(phase, Some(PendingSelectedGcPhase::Start(_)))
                        } else {
                            matches!(phase, Some(PendingSelectedGcPhase::Max(_)))
                        }) && trace
                            .as_ref()
                            .and_then(|trace| trace.prepared.as_ref())
                            .is_some_and(|trace| trace.cursor < trace.events.len()),
                    )
                })
                .flatten()
                .unwrap_or(false);
            if held {
                break;
            }
        }
        let position = sched.kernel.with_gc_seat(&target, |seat| {
            match seat.as_ref().and_then(|seat| seat[0].as_ref()) {
                Some(PendingGc::SystemTask(pending)) => (
                    match pending.phase.as_ref() {
                        Some(PendingSelectedGcPhase::CaptureStart(_)) => "capture",
                        Some(PendingSelectedGcPhase::Start(_)) => "start",
                        Some(PendingSelectedGcPhase::Admission(_)) => "admission",
                        Some(PendingSelectedGcPhase::Max(_)) => "max",
                        Some(PendingSelectedGcPhase::MinorEnd(_)) => "minor_end",
                        Some(PendingSelectedGcPhase::MajorStart(_)) => "major_start",
                        Some(PendingSelectedGcPhase::Completed { .. }) => "completed",
                        Some(PendingSelectedGcPhase::Refused) => "refused",
                        Some(PendingSelectedGcPhase::Cancelled) => "cancelled",
                        None => "withdrawn",
                    },
                    pending
                        .trace
                        .as_ref()
                        .and_then(|trace| trace.prepared.as_ref())
                        .map(|trace| (trace.cursor, trace.events.len(), trace.work_charged)),
                ),
                Some(PendingGc::PostDispatch(pending)) => match pending.state.as_ref() {
                    Some(PendingPostDispatchGcState::BeforeCollection { phase, trace, .. }) => (
                        match phase {
                            Some(PendingSelectedGcPhase::CaptureStart(_)) => "running_capture",
                            Some(PendingSelectedGcPhase::Start(_)) => "running_start",
                            Some(PendingSelectedGcPhase::Admission(_)) => "running_admission",
                            Some(PendingSelectedGcPhase::Max(_)) => "running_max",
                            Some(PendingSelectedGcPhase::MinorEnd(_)) => "running_minor_end",
                            Some(PendingSelectedGcPhase::MajorStart(_)) => "running_major_start",
                            Some(PendingSelectedGcPhase::Cancelled) => "running_cancelled",
                            _ => "running_terminal",
                        },
                        trace
                            .as_ref()
                            .and_then(|trace| trace.prepared.as_ref())
                            .map(|trace| (trace.cursor, trace.events.len(), trace.work_charged)),
                    ),
                    None => ("running_withdrawn", None),
                },
                _ => ("absent", None),
            }
        });
        assert!(
            held,
            "the actual trace edge retains its original preparation budget refusal: {position:?}"
        );
        assert!(sched.kernel.gc_source_is_frozen(&target));
        assert_eq!(
            sched.env.vm_registries.gc_accounting.totals(),
            completed_before
        );
        let message = dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
            OwnedTerm::portable_atom(Atom::known("late_message")),
            dreamvm_resources::SelectedMessageFrom::Atom(Atom::known("test_driver")),
        )
        .unwrap();
        let delivery = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap()
            .prepare_user_message(message)
            .unwrap();
        assert!(
            sched
                .kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        assert!(matches!(
            sched.kernel.drain_selected_resident_staging(&target, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Parked
        ));
        assert_eq!(
            sched
                .kernel
                .with_resident(&target, |process| process.inbox.message_len()),
            Some(0)
        );
        assert!(sched.kernel.resident_has_staged_ingress(&target));
        if start_edge {
            let start_info = sched
                .kernel
                .with_gc_seat(&target, |seat| {
                    let Some(PendingGc::SystemTask(pending)) = seat.as_ref()?.first()?.as_ref()
                    else {
                        return None;
                    };
                    pending.start_info
                })
                .flatten()
                .expect("captured start keeps its qualified observation");
            for _ in 0..OBSERVATION_BUDGET {
                sched.wake_for_signal(target.clone());
                sched.drain_resident_signal_wakeups();
                let _ = sched.run_one();
                if let Some(deadline) = sched.kernel.residents.pending_service_earliest_deadline() {
                    let wait = deadline.saturating_sub(dreamvm_timer::now_ms());
                    if wait != 0 {
                        sched.park_for_io_public(wait);
                    }
                }
                sched.kernel.with_gc_seat(&target, |seat| {
                    if let Some(PendingGc::SystemTask(pending)) =
                        seat.as_ref().and_then(|seat| seat[0].as_ref())
                        && matches!(pending.phase, Some(PendingSelectedGcPhase::Start(_)))
                    {
                        assert_eq!(
                            pending.start_info.map(|info| info.values),
                            Some(start_info.values)
                        );
                    }
                });
                if !sched.kernel.has_pending_gc_purpose(&target)
                    && !sched.kernel.has_required_inbox_prefix(&target)
                    && !sched.kernel.resident_has_staged_ingress(&target)
                {
                    break;
                }
            }
            assert!(!sched.kernel.has_pending_gc_purpose(&target));
            assert!(!sched.kernel.has_required_inbox_prefix(&target));
            assert!(
                !sched.kernel.resident_has_staged_ingress(&target),
                "service={}, frozen={}, prefix={}",
                sched.kernel.resident_has_pending_service(&target),
                sched.kernel.gc_source_is_frozen(&target),
                sched.kernel.has_required_inbox_prefix(&target),
            );
            assert_eq!(
                sched
                    .kernel
                    .with_resident(&target, |process| process.inbox.message_len()),
                Some(1)
            );
            let message = take_mailbox(&mut sched, &target)
                .expect("the staged message is delivered after GC");
            assert_eq!(
                dreamvm_etf::owned_to_etf(message).unwrap(),
                erly_etf::Term::Atom(Atom::known("late_message"))
            );
            assert!(take_mailbox(&mut sched, &target).is_none());
            let reply =
                take_mailbox(&mut sched, &requester).expect("the accepted GC request replies");
            assert_eq!(
                dreamvm_etf::owned_to_etf(reply).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(Atom::known("garbage_collect")),
                    erly_etf::Term::SmallInteger(42),
                    erly_etf::Term::Atom(Atom::known("true")),
                ])
            );
            assert!(take_mailbox(&mut sched, &requester).is_none());
            return;
        }
        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::selected_local_exit(
            requester.clone(),
            dreamvm_process::SelectedInboundDistExitReasonKind::Kill,
            Vec::new(),
            None,
            false,
        )
        .unwrap();
        let delivery = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap()
            .prepare_signal_recipe(recipe)
            .unwrap();
        assert!(
            sched
                .kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        assert!(
            sched
                .kernel
                .resident_has_staged_high_priority_signal(&target)
        );
        let _ = sched.kernel.drain_selected_resident_staging(&target, None);
        sched.wake_for_signal(target.clone());
        sched.drain_resident_signal_wakeups();
        drive_until(&mut sched, |sched| !sched.test_contains_resident(&target));
        assert!(!sched.has_task(&target));
        assert_eq!(
            sched.env.vm_registries.gc_accounting.totals(),
            completed_before
        );
        if !running {
            let reply = take_mailbox(&mut sched, &requester)
                .expect("original terminal close answers the cancelled GC request");
            assert_eq!(
                dreamvm_etf::owned_to_etf(reply).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(Atom::known("garbage_collect")),
                    erly_etf::Term::SmallInteger(42),
                    erly_etf::Term::Atom(Atom::known("false")),
                ])
            );
        }
        assert!(take_mailbox(&mut sched, &requester).is_none());
    }

    /// An untrappable exit reaching a suspended parked process tears it down
    /// immediately: no resume, no bytecode, task and table entry both gone.
    #[test]
    fn suspended_fatal_exit_terminates_without_running_bytecode() {
        on_beam_stack(suspended_fatal_exit_terminates_without_running_bytecode_on_stack);
    }

    fn suspended_fatal_exit_terminates_without_running_bytecode_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_kill_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        assert_eq!(
            sched
                .test_with_resident_mut_rescheduled(&target, |process| {
                    let hold = process
                        .prepare_selected_suspend_hold(suspender.clone())
                        .expect("the fixture admits its suspension hold");
                    let count = process.commit_selected_suspend_hold(hold);
                    process.status = ProcessStatus::Suspended;
                    count
                })
                .expect("the suspension target remains seated"),
            1
        );

        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        let from = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 999, 0, 0));
        sched
            .test_with_resident_mut_preserving_membership(&target, |target| {
                target.push_signal(Signal::Exit {
                    from,
                    origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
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

        drive_until(&mut sched, |sched| !sched.test_contains_resident(&target));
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
        on_beam_stack(suspended_trappable_signals_convert_in_arrival_order_on_stack);
    }

    fn suspended_trappable_signals_convert_in_arrival_order_on_stack() {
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
            sched
                .test_with_resident_mut_rescheduled(&target, |process| {
                    let hold = process
                        .prepare_selected_suspend_hold(suspender.clone())
                        .expect("the fixture admits its suspension hold");
                    let count = process.commit_selected_suspend_hold(hold);
                    process.status = ProcessStatus::Suspended;
                    count
                })
                .expect("the suspension target remains seated"),
            1
        );

        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::selected_local_exit(
            peer.clone(),
            dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
            vec![dreamvm_term::OwnedTerm::portable_atom(Atom::known("die"))],
            None,
            false,
        )
        .expect("the direct exit retains its selected reason");
        let delivery = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap()
            .prepare_signal_recipe(recipe)
            .unwrap_or_else(|_| panic!("the actual target route binds its exit"));
        assert!(
            sched
                .kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
            dreamvm_term::OwnedTerm::portable_small(7).unwrap(),
        )
        .into_local_message(
            false,
            dreamvm_resources::SelectedMessageFrom::Process(peer.clone()),
        );
        let delivery = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap()
            .prepare_user_message(message)
            .unwrap_or_else(|_| panic!("the actual target route binds its user message"));
        assert!(
            sched
                .kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        sched.kernel.exit_process_owned(
            &peer,
            Some(dreamvm_term::OwnedTerm::portable_atom(Atom::known("bye"))),
        );
        // Keep retry time fixed so committed signal-fold progress must retain
        // an immediate Service turn instead of waiting out wall-clock backoff.
        let clock = sched.enable_virtual_clock();
        clock.freeze();
        let _globals = sched.install_vm_globals();
        sched.drain_resident_signal_wakeups();

        let mut completed = false;
        for _ in 0..OBSERVATION_BUDGET {
            if sched
                .test_with_resident(&target, |process| process.inbox.message_len() == 3)
                .unwrap_or(false)
            {
                completed = true;
                break;
            }
            if matches!(sched.run_one(), RunResult::Drained) {
                sched.park_for_io_public(1);
            }
        }
        let completed = completed
            || sched
                .test_with_resident(&target, |process| process.inbox.message_len() == 3)
                .unwrap_or(false);
        let target_at_deadline = sched.test_with_resident(&target, |process| {
            (
                process.status.clone(),
                process.inbox.message_len(),
                process.pending_signal_len(),
                process.has_staged_arrival(),
            )
        });
        assert!(
            completed,
            "selected owner completion within observation bound: target={target_at_deadline:?}, peer_status={:?}, pending_service={}, pending_actions={}, queue_len={}",
            status_of(&sched, &peer),
            sched.kernel.resident_has_pending_service(&target),
            sched.kernel.pending_resident_action_len(),
            sched.kernel.residents.run_queue_observer().len(),
        );
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert!(
            !sched.has_runnable_work(),
            "converting signals for a held process publishes no wake"
        );
        let mailbox: Vec<_> = std::iter::from_fn(|| take_mailbox(&mut sched, &target))
            .map(|message| dreamvm_etf::owned_to_etf(message).unwrap())
            .collect();
        assert_eq!(mailbox.len(), 3, "all three arrivals are mailbox entries");
        assert_eq!(
            mailbox,
            vec![
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(Atom::known("EXIT")),
                    erly_etf::Term::Pid(peer.to_erly()),
                    erly_etf::Term::Atom(Atom::known("die"))
                ]),
                erly_etf::Term::SmallInteger(7),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(Atom::known("DOWN")),
                    erly_etf::Term::Reference(mref.to_erly()),
                    erly_etf::Term::Atom(Atom::known("process")),
                    erly_etf::Term::Pid(peer.to_erly()),
                    erly_etf::Term::Atom(Atom::known("bye"))
                ]),
            ]
        );
    }

    /// A message delivered under the hold cannot wake the target; the last
    /// resume publishes exactly one runnable wake, and the resumed receive
    /// consumes the retained message.
    #[test]
    fn resume_with_message_delivered_under_hold_publishes_exactly_one_wake() {
        on_beam_stack(resume_with_message_delivered_under_hold_publishes_exactly_one_wake_on_stack);
    }

    fn resume_with_message_delivered_under_hold_publishes_exactly_one_wake_on_stack() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_resume_target");
        let suspender = sched.test_admit_resident(SpawnOpts::default());
        assert_eq!(
            sched
                .test_with_resident_mut_rescheduled(&target, |process| {
                    let hold = process
                        .prepare_selected_suspend_hold(suspender.clone())
                        .expect("the fixture admits its suspension hold");
                    let count = process.commit_selected_suspend_hold(hold);
                    process.status = ProcessStatus::Suspended;
                    count
                })
                .expect("the suspension target remains seated"),
            1
        );

        let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
            dreamvm_term::OwnedTerm::portable_small(1).unwrap(),
        )
        .into_local_message(
            false,
            dreamvm_resources::SelectedMessageFrom::Process(suspender.clone()),
        );
        let delivery = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(&target)
            .unwrap()
            .unwrap()
            .prepare_user_message(message)
            .unwrap_or_else(|_| panic!("the held target retains its message route"));
        assert!(
            sched
                .kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        sched.drain_resident_signal_wakeups();
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert!(
            !sched.has_runnable_work(),
            "delivery under the hold must not queue a wake"
        );

        assert_eq!(
            sched
                .test_with_resident_mut_rescheduled(&target, |process| {
                    let remaining = process.remove_suspender(&suspender);
                    if remaining == Some(0) {
                        process.status = ProcessStatus::Runnable;
                    }
                    remaining
                })
                .expect("the resumed target remains seated"),
            Some(0)
        );
        assert_eq!(
            sched.kernel.residents.run_queue_observer().len(),
            1,
            "the rescheduled resident owns exactly one runnable queue seat"
        );

        sched.drain_resident_signal_wakeups();
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 1);

        let mut completion = None;
        for _ in 0..OBSERVATION_BUDGET {
            let slot = sched.run_one();
            if matches!(&slot, RunResult::Exited(pid, _, _) | RunResult::Exception(pid, _) if pid == &target)
            {
                completion = Some(slot);
                break;
            }
        }
        assert!(
            matches!(completion, Some(RunResult::Exited(ref p, crate::SchedulerExitReason::Normal, _)) if p == &target),
            "the resumed receive consumes the retained message: {completion:?}"
        );
        assert!(
            !sched.has_runnable_work(),
            "the single resume leaves no duplicate runnable task"
        );
    }
}

#[cfg(test)]
#[path = "timer_park_wake_tests.rs"]
mod timer_park_wake_tests;

#[cfg(feature = "test-observability")]
thread_local! {
    static SURRENDER_SLOT_PER_YIELDED_SLICE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Test seam: end the slot after every yielded BIF slice, so a test can observe
/// and interrupt the parked continuation between slices instead of only when
/// the reduction budget is spent.
#[cfg(feature = "test-observability")]
pub(crate) fn set_surrender_slot_per_yielded_slice(on: bool) {
    SURRENDER_SLOT_PER_YIELDED_SLICE.with(|flag| flag.set(on));
}

#[cfg(feature = "test-observability")]
fn surrender_slot_per_yielded_slice() -> bool {
    SURRENDER_SLOT_PER_YIELDED_SLICE.with(std::cell::Cell::get)
}

#[cfg(not(feature = "test-observability"))]
const fn surrender_slot_per_yielded_slice() -> bool {
    false
}

#[cfg(all(test, feature = "beam"))]
mod persistent_literal_birth_tests {
    use super::*;

    #[test]
    fn private_birth_orders_retained_arguments_with_literal_release_snapshot() {
        std::thread::Builder::new()
            .name("persistent-literal-birth".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                for publish_before_retirement in [false, true] {
                    let mut bifs = dreamvm_bif_erlang::BifTable::new();
                    bifs.extend_process_bif_resolver();
                    let mut scheduler =
                        Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
                    let environment = scheduler.arc_environment();
                    let beam =
                        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
                            .unwrap();
                    let module =
                        dreamvm_ir::lower(&beam, environment.bifs.bif_table.as_ref()).unwrap();
                    let module = scheduler
                        .activate_portable_module(Arc::new(module))
                        .unwrap();
                    let function = scheduler.atom_table().intern("add").unwrap();
                    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                        let seven = builder.small(7)?;
                        let child = builder.tuple(&[seven])?;
                        let root = builder.tuple(&[child, child])?;
                        builder.select_result(root)
                    })
                    .unwrap();
                    let (value, incident) =
                        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                            scheduler.kernel.state().term_domain_lease(),
                            Vec::new(),
                            plan,
                            |atom: erly_symbols::Atom| scheduler.atom_table().intern(atom.as_str()),
                        )
                        .unwrap_or_else(|_| panic!("the original source tuple builds"));
                    assert!(!incident);
                    let table = Arc::clone(&environment.persistent_term_table);
                    table
                        .put(OwnedTerm::portable_small(1).unwrap(), value)
                        .unwrap();
                    let value = table
                        .lookup(OwnedTerm::portable_small(1).unwrap())
                        .unwrap()
                        .unwrap();
                    let mut reserved = Scheduler::reserve_direct_beam_process(
                        &mut scheduler.kernel,
                        &environment.migration_override,
                        1,
                        module,
                        EntryPoint {
                            function,
                            args: vec![value, OwnedTerm::portable_small(0).unwrap()],
                        },
                        SpawnOpts::default(),
                    )
                    .unwrap();
                    let pid = reserved.process.pid().clone();
                    let mut detach_retirement = None;
                    let before = reserved.process.with_initial_term_scope(|mut scope| {
                        reserved
                            .task
                            .interp
                            .with_selected_spawn_argument_slots(2, |words| {
                                scope
                                    .detach_owned_term_cohort(
                                        scheduler.kernel.state().term_domain_lease(),
                                        words,
                                        &mut detach_retirement,
                                    )
                            })
                            .unwrap()
                    });
                    if let Some(cancellation) = detach_retirement.take() {
                        cancellation
                            .retire()
                            .expect("spawn fixture cancellation retires after initial scope");
                    }
                    let mut before = Some(before.result.expect("initial arguments detach"));
                    assert!(before.as_ref().unwrap().persistent_literals_are_published());
                    let mut reserved = Some(reserved);
                    if publish_before_retirement {
                        assert_eq!(
                            reserved
                                .take()
                                .unwrap()
                                .publish(&mut scheduler.kernel)
                                .unwrap(),
                            pid
                        );
                    } else {
                        assert!(
                            !scheduler
                                .kernel
                                .state()
                                .try_live_pids()
                                .unwrap()
                                .contains(&pid)
                        );
                    }
                    assert!(table.erase(OwnedTerm::portable_small(1).unwrap()).unwrap());
                    assert!(!before.as_ref().unwrap().persistent_literals_are_published());
                    let mut snapshotted = false;
                    let queue = Arc::clone(&environment.literal_release_queue);
                    let first_snapshot =
                        queue
                            .with_next_target(
                                || {
                                    let targets = scheduler
                                        .kernel
                                        .state()
                                        .try_snapshot_literal_release_targets()?;
                                    assert!(targets.iter().any(|target| target.pid() == &pid));
                                    snapshotted = true;
                                    Ok(targets)
                                },
                                |_, _, _, _, _| {
                                    dreamvm_process::RuntimeLiteralReleaseAttempt::Retry(())
                                },
                            )
                            .unwrap();
                    if publish_before_retirement {
                        assert!(snapshotted);
                        assert!(matches!(
                            first_snapshot,
                            dreamvm_process::RuntimeLiteralReleaseFanout::Target(())
                        ));
                    } else {
                        assert!(matches!(
                            first_snapshot,
                            dreamvm_process::RuntimeLiteralReleaseFanout::Waiting
                        ));
                        assert!(!snapshotted);
                        assert_eq!(
                            reserved
                                .take()
                                .unwrap()
                                .publish(&mut scheduler.kernel)
                                .unwrap(),
                            pid
                        );
                        let after_publication = queue
                            .with_next_target(
                                || {
                                    let targets = scheduler
                                        .kernel
                                        .state()
                                        .try_snapshot_literal_release_targets()?;
                                    assert!(targets.iter().any(|target| target.pid() == &pid));
                                    snapshotted = true;
                                    Ok(targets)
                                },
                                |_, _, _, _, _| {
                                    dreamvm_process::RuntimeLiteralReleaseAttempt::Retry(())
                                },
                            )
                            .unwrap();
                        assert!(snapshotted);
                        assert!(matches!(
                            after_publication,
                            dreamvm_process::RuntimeLiteralReleaseFanout::Target(())
                        ));
                        scheduler.kernel.claim_resident_home().unwrap();
                        let mut lease =
                            scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
                        let mut detach_retirement = None;
                        let detached = lease.with_active_beam(|scope| {
                                let (task, mut heap, _, _) = scope.into_parts();
                                task.interp
                                    .with_selected_spawn_argument_slots(2, |words| {
                                        heap.detach_owned_term_cohort(
                                            scheduler.kernel.state.term_domain_lease(),
                                            words,
                                            &mut detach_retirement,
                                        )
                                        .result
                                        .map(|copied| {
                                            assert!(
                                                !copied.persistent_literals_are_published(),
                                                "the erased source stays closed after its target snapshot"
                                            );
                                            heap.with_term_ref(words[0], |root| {
                                                assert_eq!(root.tuple_arity().unwrap(), Some(2));
                                                for index in 0..2 {
                                                    root.with_tuple_element(index, |child| {
                                                        assert_eq!(
                                                            child.tuple_arity().unwrap(),
                                                            Some(1)
                                                        );
                                                        assert_eq!(
                                                            child
                                                                .with_tuple_element(0, |n| n.as_small())
                                                                .unwrap(),
                                                            Some(Some(7))
                                                        );
                                                    })
                                                    .unwrap()
                                                    .unwrap();
                                                }
                                            })
                                            .unwrap();
                                        })
                                    })
                                    .unwrap()
                            });
                        let restored = lease.restore_origin();
                        if let Some(cancellation) = detach_retirement.take() {
                            cancellation
                                .retire()
                                .expect("active spawn fixture cancellation retires after lease");
                        }
                        restored.unwrap();
                        detached.unwrap().unwrap();
                    }
                    // The old pre-retirement carrier is deliberately retained
                    // through publication. Its cell lifetime is not a fence.
                    drop(before.take());
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
