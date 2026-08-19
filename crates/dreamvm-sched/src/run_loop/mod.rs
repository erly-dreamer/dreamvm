//! Drives BEAM processes through scheduler-owned execution slots.
//!
//! A slot folds boundary work into the owning process table, runs at most one
//! process for its reduction budget, and applies the result before another
//! process may run. This module also owns direct process spawning, scheduler
//! parking, and the bounded continuation fast path.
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

use std::sync::Arc;

use dreamvm_config::BootMode;
use dreamvm_error::Class as ExceptionClass;
use dreamvm_gc::ForceCloseResourceDropHook;
use dreamvm_interp::{
    CurrentProcessSlot, Dispatcher, HibernateContinuation, InterpError, LatencyPolicy,
    ProcessBifCtx, ProcessImpl, RunningSlotContext, SchedulerInfo, SchedulingPolicy,
};
use dreamvm_ir::DreamModule;
use dreamvm_process::{
    ExitReason, PendingApplyFun, Process, ProcessServices, ProcessStatus, RegName, ReservedProcess,
    ResidentOps, SpawnOpts,
};
use dreamvm_resources::cross_sched::{
    MigrationOverrideReservationError, PreparedMigrationOverride,
};
use dreamvm_resources::{async_bif, native_message_inbox, resource_registry, socket_delivery};
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term};
use dreamvm_trace::flags::{TRACE_SCHED, TRACE_SCHED_EXIT};

#[cfg(feature = "test-observability")]
use crate::fast_resume_observation::FastResumeDeclineReason;
use crate::pool::PreparedDirectTaskAdmission;
use crate::process_kernel::TaskGcOwnerParts;
#[cfg(feature = "test-observability")]
use crate::root_inventory::RootCategory;
use crate::root_inventory::{RootCountPlan, RootInventory, RootScope};
use crate::{DirectSpawnError, EntryPoint, Priority, RunResult, Scheduler, Task};
use helpers::{
    atom_undefined_from_table, build_busy_port_monitor_msg, build_long_schedule_msg,
    check_long_msgq, emit_gc_monitor_messages, max_heap_size_do_kill, maybe_emit_exit_trace,
    mfa_term_at_ip, sched_trace_hook,
};
use module_load::{AutoloadFailure, AutoloadRequest};

/// Slot budget for an armed `init:stop` halt drain (see
/// `SchedulerIo::halt_drain`). Quiescence normally arrives within a handful
/// of slots (the io chain after `q().` is shell -> group -> user_drv ->
/// prim_tty); the budget only matters when a busy-looping process never
/// parks. 100k slots keeps that worst case sub-second-ish in debug builds
/// while leaving generous room for a deep io fan-out.
const HALT_DRAIN_SLOT_BUDGET: u32 = 100_000;
const SAME_PROCESS_CONTINUATION_BURST: u32 = 512;
const SCHED_TRACE_FLAGS: u32 = TRACE_SCHED | TRACE_SCHED_EXIT;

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
/// pool and process table plus joined live/route shard and any static placement
/// metadata. Dropping this private candidate before [`Self::publish`] exposes
/// nothing and returns the `+P` reservation.
struct ReservedBeamProcess<'pool, 'table, 'placement> {
    task_admission: PreparedDirectTaskAdmission<'pool, LatencyPolicy>,
    process: ReservedProcess,
    table: &'table mut dreamvm_process::ProcessTable,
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

impl ReservedBeamProcess<'_, '_, '_> {
    fn prepare_boot_driver(&mut self, preparation: BootDriverPreparation) {
        self.process
            .prepare_boot_driver(preparation.initial_call, preparation.group_leader);
    }

    /// Enter the no-error publication tail.
    ///
    /// Task storage is seated privately first, joined process liveness follows,
    /// and the run-queue token is pushed last. There is intentionally no
    /// `Result` after this method begins.
    fn publish(self) -> DreamPid {
        let Self {
            task_admission,
            process,
            table,
            placement,
            task,
        } = self;
        let pid = process.pid().clone();
        let seated_task = task_admission.seat(pid.clone(), task);
        if let Some(placement) = placement {
            placement.publish();
        }
        let published_pid = process.publish(table);
        assert_eq!(
            published_pid, pid,
            "direct process publication must retain its reserved identity"
        );
        seated_task.publish();
        pid
    }
}

#[cfg(all(test, feature = "fault-inject"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirectAdmissionFailpoint {
    AfterPoolCapacity,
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
    /// `proc` borrow, since `emit_gc_event` needs `&mut ProcessTable`.
    gc_info: dreamvm_process::GcInfoSnapshot,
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
        }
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
    kernel: &crate::process_kernel::ProcessKernel,
    pool: &crate::Pool<LatencyPolicy>,
    pid: &DreamPid,
    x_root_extent: usize,
    y_gc_extent: usize,
) -> Option<RootCountPlan> {
    let task = pool.get_task(pid)?;
    kernel.with_resident(pid, |process| {
        RootCountPlan::running(process, &task.interp, x_root_extent, y_gc_extent)
    })
}

/// RAII guard that clears all VM-global thread-local registries on drop.
///
/// Created once by `install_vm_globals` and held alive across the entire
/// outer scheduler loop (`run` / `run_entry`), so the per-slot
/// `run_one_with_same_process_continuation` no longer pays the set+clear
/// cycle for every registry on each process slot.
struct VmGlobalGuard;

impl Drop for VmGlobalGuard {
    fn drop(&mut self) {
        #[cfg(feature = "unsafe-jit")]
        dreamvm_interp::clear_fast_resume_probe();
        dreamvm_node_substrate::clear_current_native_callback_handle();
        dreamvm_resources::blocking_pool::clear_current();
        async_bif::clear_current_vm_state();
        native_message_inbox::clear_current_inbox();
        dreamvm_bif_inet::clear_current_udp_registry();
        dreamvm_bif_inet::clear_current_tcp_registry();
        dreamvm_bif_inet::clear_current_monitor_registry();
        dreamvm_bif_inet::clear_current_prim_socket_registry();
        dreamvm_bif_ssl::clear_current_tls_registry();
        dreamvm_bif_erlang::clear_current_vm();
        dreamvm_timer::clear_virtual_clock();
        resource_registry::clear_current_registry();
        socket_delivery::clear_current_registry();
    }
}

/// The environment-owned half of the native-resume world-quiet gate: the halt
/// latch, socket and inet delivery, OS signals, module traces,
/// and the observability features (msacc / scheduler_wall_time / system_profile
/// / system_monitor). `env` is never `&mut`-borrowed during a slot (the ctx
/// holds only shared borrows + owned `Arc` clones of it), so the probe reads it
/// safely alongside the context. Mirrors the environment half of
/// [`Scheduler::fast_resume_world_quiet`] exactly.
#[cfg(feature = "unsafe-jit")]
fn fast_resume_env_quiet(env: &crate::Environment) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if env.halt_cell.is_pending() {
        return false;
    }
    if env
        .code_operation_pending
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return false;
    }
    if env.socket_delivery_registry.has_registrations() || !env.native_message_inbox.is_empty() {
        return false;
    }
    if env.vm_registries.os_signal_inbox.has_pending()
        || dreamvm_bif_erlang::trace::has_pending_module_traces()
    {
        return false;
    }
    let vm = &env.vm_registries;
    !(vm.msacc_enabled.load(Relaxed)
        || vm.wall_time_enabled.load(Relaxed)
        || vm.system_profile_active.load(Relaxed)
        || vm.system_monitor_features.load(Relaxed) != 0)
}

/// The type-erased reader installed in the [`dreamvm_interp::FastResumeProbe`].
/// Answers the scheduler-owned and observability half of the native-resume gate:
/// this worker's run queue is empty, its cross-scheduler inboxes / host-op
/// routes / halt drain are idle, and no observer is active. It is the exact
/// subset of [`Scheduler::fast_resume_world_quiet`] whose facts a running
/// process's `ProcessBifCtx` does not mutably borrow (the context-owned remainder
/// -- due timers, staged wakes, traps, ports, pending halt -- is checked by
/// `ProcessBifCtx::fast_resume_ctx_quiet`).
///
/// # Safety
/// `data` must be a `*const Scheduler` produced by `install_fast_resume_probe`
/// on the current thread, dereferenced only while this worker is blocked inside
/// a native region. It reads `pool.in_queue`, the io receivers/routes/halt
/// drain, and the shared `env`. These fields are disjoint from the `&mut table` /
/// `&mut port_table` / `&mut pending_halt` (ctx) and `&mut Task` (pool.tasks)
/// borrows a slot holds -- via narrow projections that never form a
/// `&Scheduler`. See the [`dreamvm_interp::FastResumeProbe`] contract.
#[cfg(feature = "unsafe-jit")]
#[allow(unsafe_code)]
fn fast_resume_scheduler_quiet_erased(data: *const ()) -> bool {
    let sched = data as *const Scheduler;
    // SAFETY: `data` is a live `Scheduler` on this thread (probe contract). Each
    // projection below reads a field disjoint from every `&mut` a slot holds and
    // never materialises a `&Scheduler` / `&Pool` / `&SchedulerIo` overlapping
    // one.
    unsafe {
        if crate::pool::Pool::<LatencyPolicy>::has_runnable_raw(std::ptr::addr_of!((*sched).pool)) {
            return false;
        }
        if !crate::io::SchedulerIo::cross_sched_quiet_raw(std::ptr::addr_of!((*sched).io)) {
            return false;
        }
        if !crate::ProcessKernel::native_drivers_empty_raw(std::ptr::addr_of!((*sched).kernel)) {
            return false;
        }
        // `env` is `Arc<Environment>` and never `&mut`-aliased; form `&Environment`
        // through the Arc without forming a `&Scheduler`.
        fast_resume_env_quiet(&*std::ptr::addr_of!((*sched).env))
    }
}

impl Scheduler {
    /// Whether a published BEAM child still owns execution only through its
    /// spawn intent.
    ///
    /// Pending activation can be suspended and resumed before its `Task` is
    /// seated, so status alone is not authoritative. Restrict the classifier
    /// to the three pre-activation run states: a terminal or lifecycle-only
    /// resident must keep using the ordinary taskless paths even if defensive
    /// cleanup has not cleared a stale intent yet.
    #[inline]
    pub(crate) fn is_pending_spawn_process(process: &Process) -> bool {
        process.spawn_intent.is_some()
            && matches!(
                &process.status,
                ProcessStatus::Created | ProcessStatus::Runnable | ProcessStatus::Suspended
            )
    }

    /// `system_profile(_, [scheduler])` busy edge: this scheduler thread is
    /// about to dispatch a process after being idle. Emit a
    /// `{profile, scheduler, Id, active, NoScheds, Ts}` message and count this
    /// scheduler as active, but only on the idle-to-busy transition, so a
    /// scheduler that runs many back-to-back slots emits `active` exactly once
    /// (OTP `sched_active`, `erl_process.c:2946`), not per slot.
    ///
    /// Free of `&self` so it can be called from `run_one` with disjoint field
    /// borrows while a `&mut Task` from `self.pool` is live. Gated on an attached
    /// profiler so the no-profiler common case pays one relaxed atomic-bool load.
    fn profile_scheduler_busy_edge(
        kernel: &mut crate::process_kernel::ProcessKernel,
        env: &crate::Environment,
        scheduler_id: u32,
        active_flag: &mut bool,
    ) {
        if *active_flag
            || !dreamvm_bif_erlang::trace::system_profile_is_active_on(&env.vm_registries)
        {
            return;
        }
        let no_scheds = env
            .active_scheduler_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        kernel.with_resident_ops(|residents| {
            dreamvm_bif_erlang::system_profile::emit_scheduler(
                &env.vm_registries,
                residents,
                scheduler_id,
                "active",
                no_scheds,
            );
        });
        *active_flag = true;
    }

    /// `system_profile(_, [scheduler])` idle edge: this scheduler thread found
    /// its run queue drained and is about to park. Emit
    /// `{profile, scheduler, Id, inactive, NoScheds, Ts}` and drop this scheduler
    /// from the active count at the busy-to-idle transition (OTP `sched_waiting`,
    /// `erl_process.c:2941`). Gated on the per-scheduler flag alone (not the
    /// profiler), so an enable/disable cycle mid-active cannot strand a phantom
    /// count: the decrement always pairs with the earlier increment. When no
    /// profiler is attached `emit_scheduler` self-suppresses the message.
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
    fn is_system_profiler(pid: &DreamPid, vm: &dreamvm_bif_erlang::VmRegistries) -> bool {
        dreamvm_bif_erlang::trace::system_profile_target_on(vm)
            .is_some_and(|(profiler, _)| &profiler == pid)
    }

    /// Render `pid` as `<{pid:?}>` or `<{pid:?}:registered_name>` if the
    /// process holds a registered name. Used by env-gated traces
    /// (`dreamvm-exception`, `dreamvm-trap-resume`, ...) so a fresh agent
    /// reading the dump can tell `pid=Pid(3)` is `logger_server` without
    /// grepping dispatch lines for the `register_name` call.
    fn fmt_pid(&self, pid: &DreamPid) -> String {
        pid.local_parts(self.kernel.services.identity_domain())
            .expect("formatted scheduler pid must belong to this VM");
        match self.kernel.services.name_of_pid(pid) {
            Some(name) => format!("{pid:?}:{}", name.atom().as_str()),
            None => format!("{pid:?}"),
        }
    }

    /// Resolve where this VM's emulator-generated log events go right now.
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
    fn resolve_system_logger(&mut self) -> Option<DreamPid> {
        let atom_table = &self.env.atom_table;
        let system_flags = &self.env.vm_registries.system_flags;
        let flag = system_flags.system_logger();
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
    fn emit_uncaught_error_report(&mut self, erl_pid: &DreamPid, reason_term: &Term) {
        let atom =
            |name: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(name).expect("static atom"));

        let Some(target) = self.resolve_system_logger() else {
            return;
        };

        // The dying process's identity: the `~p` argument, the metadata `pid`,
        // and its group leader. A process that never had one explicitly set is
        // its own group leader, matching `erlang:group_leader/0`'s fallback.
        let Some((pid_term, gl_term)) = self.kernel.with_resident_ops(|residents| {
            let pid = residents.resident_pid(erl_pid)?;
            let gl = residents
                .group_leader(erl_pid)
                .unwrap_or_else(|| pid.clone());
            Some((Term::from(pid), Term::from(gl)))
        }) else {
            return;
        };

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

    /// Spawn a new process that will execute `entry` against `module`.
    ///
    /// The process is registered in the `ProcessTable` and enqueued on the
    /// latency pool's run queue. Priority is read from `opts.flags.priority`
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

    /// Prepare and publish the embedded boot driver through direct admission.
    ///
    /// Boot-only process observations are installed on the private process
    /// candidate before joined liveness or run-queue membership becomes
    /// visible.
    pub(crate) fn spawn_boot_driver(&mut self, module: DreamModule, entry: EntryPoint) -> DreamPid {
        let preparation =
            BootDriverPreparation::snapshot(&self.env.atom_table, &self.kernel.services);
        let mut reserved = self
            .reserve_direct_beam_process(Arc::new(module), entry, SpawnOpts::default())
            .unwrap_or_else(|error| panic!("direct BEAM spawn failed: {error}"));
        reserved.prepare_boot_driver(preparation);
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::BeforePublication,
            Some(reserved.process.pid()),
        ) {
            panic!("direct BEAM spawn failed: system limit");
        }
        reserved.publish()
    }

    /// Prepare and publish one ordinary direct BEAM child.
    ///
    /// The entry arity and module function are resolved before pool capacity,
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
        let reserved = self.reserve_direct_beam_process(module, entry, opts)?;
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(
            DirectAdmissionFailpoint::BeforePublication,
            Some(reserved.process.pid()),
        ) {
            return Err(DirectSpawnError::SystemLimit);
        }
        Ok(reserved.publish())
    }

    fn reserve_direct_beam_process(
        &mut self,
        module: Arc<DreamModule>,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> Result<ReservedBeamProcess<'_, '_, '_>, DirectSpawnError> {
        let EntryPoint { function, args } = entry;
        let arity = u32::try_from(args.len())
            .map_err(|_| DirectSpawnError::ArityOverflow { arity: args.len() })?;
        let entry_ip = module.resolve_function(&function, arity).ok_or_else(|| {
            DirectSpawnError::UndefinedFunction {
                module: module.name.clone(),
                function: function.clone(),
                arity,
            }
        })?;

        // Derive run-queue priority from opts so the priority expressed by
        // the caller is consistent with what is recorded on the spawned
        // Process. Defaults to Normal when not specified.
        let priority = Priority::from_process_priority(
            opts.priority
                .unwrap_or(dreamvm_process::ProcessPriority::Normal),
        );
        let identity_domain = self.kernel.state().identity_domain().clone();
        let admission_home = self.kernel.state().cross_sched_home();
        let scheduler_count = self.scheduler_count() as usize;
        let placement_directory = &self.env.migration_override;
        // Retain scheduler-local map capacity before +P or pid allocation. The
        // token's exclusive pool borrow prevents another insert from consuming
        // the exact retained slots.
        let task_admission = self
            .pool
            .prepare_direct_task_admission()
            .map_err(|_| DirectSpawnError::SystemLimit)?;
        #[cfg(all(test, feature = "fault-inject"))]
        if direct_admission_failpoint(DirectAdmissionFailpoint::AfterPoolCapacity, None) {
            return Err(DirectSpawnError::SystemLimit);
        }

        let process = self
            .kernel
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
        let task = Task::new(pid.clone(), interp, module, priority);
        Ok(ReservedBeamProcess {
            task_admission,
            process,
            table: &mut self.kernel.table,
            placement,
            task,
        })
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

    /// Return whether this worker may dispatch another slot inline.
    ///
    /// Both same-process continuation after a reduction yield and switching to
    /// a receiver after `receive` use this gate. It depends only on state owned
    /// by this scheduler: sibling work arrives through the inboxes checked here
    /// rather than mutating the worker directly.
    ///
    /// # Fairness (re-checked every slot, including continuation slots)
    ///
    /// The caller invokes this at the tail of every slot before deciding to
    /// continue, so any freshly-staged work stops the continuation on the next
    /// boundary (at most one slot of staleness -- the same reduction-boundary
    /// slack a normal schedule-out carries):
    ///
    /// - `pool.has_runnable()` -- another process is already runnable on this
    ///   worker; round-robin fairness requires it gets the next slot.
    /// - a due timer (`peek_earliest_deadline() <= now`) -- a
    ///   `receive ... after` ticker whose deadline has arrived blocks the run,
    ///   because `expire_timers` only fires on a normal (non-continuation) slot.
    ///   This is the guardrail that keeps a periodic process from being starved
    ///   by a hot compute loop; re-checked every slot, so a timer coming due
    ///   mid-run forces a normal slot within one slot of its deadline. A
    ///   future timer (a `gen_server:call` timeout or net kernel tick) is not due
    ///   and does not block. Removing the due-timer
    ///   test lets the compute loop run past the deadline and starve the ticker
    ///   (proved by the `due_timer` fixtures); reverting to "any armed timer
    ///   blocks" needlessly throttles every timer-bearing workload (proved by the
    ///   `far_future` fixtures).
    /// - `pending_wakeups` / the raw and exact routed scheduler inboxes /
    ///   `dist_inbox_rx` - a staged wake (possibly a higher-priority process,
    ///   possibly a cross-scheduler delivery) must be drained and dispatched
    ///   through the normal path first.
    /// - the `io` / observability guards keep any active port, socket, native
    ///   host, or trace/profile feature on the fully-drained normal path.
    ///
    /// The `SAME_PROCESS_CONTINUATION_BURST` cap bounds an uninterrupted run to a
    /// fixed number of continuation slots before a mandatory normal slot, a
    /// backstop even if every quietness check stays satisfied.
    #[cfg(not(feature = "test-observability"))]
    fn can_fast_resume_inline(&self, continuation_slots: u32) -> bool {
        // `has_runnable` is the only run-queue-dependent guardrail; the rest are
        // in `fast_resume_world_quiet`. The switch-to-receiver decision
        // checks `fast_resume_world_quiet` directly before pulling the receiver
        // off the queue -- so a slot whose world is not quiet (e.g. a
        // gen_server:call caller's timeout timer is armed) declines without the
        // dequeue/reenqueue churn.
        !self.pool.has_runnable() && self.fast_resume_world_quiet(continuation_slots)
    }

    #[cfg(feature = "test-observability")]
    fn can_fast_resume_inline(&mut self, continuation_slots: u32) -> bool {
        // `has_runnable` is the only run-queue-dependent guardrail; the rest are
        // in `fast_resume_world_quiet`. The switch-to-receiver decision
        // checks `fast_resume_world_quiet` directly before pulling the receiver
        // off the queue -- so a slot whose world is not quiet (e.g. a
        // gen_server:call caller's timeout timer is armed) declines without the
        // dequeue/reenqueue churn.
        #[cfg(feature = "test-observability")]
        self.fast_resume_observation.record_attempt();
        if self.pool.has_runnable() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::RunnableProcess);
            return false;
        }
        self.fast_resume_world_quiet_after_attempt(continuation_slots)
    }

    /// The run-queue-independent half of [`Self::can_fast_resume_inline`]: every
    /// fast-resume guardrail except this worker's run-queue emptiness (the burst
    /// cap, halt latch, timers/wakeups/traps, port/socket/native-host I/O,
    /// cross-scheduler inboxes, and the observability features). Split out so the
    /// switch-to-receiver path can evaluate the guardrails before it dequeues the
    /// receiver (the receiver being on the queue would make `has_runnable` true).
    #[cfg(not(feature = "test-observability"))]
    fn fast_resume_world_quiet(&self, continuation_slots: u32) -> bool {
        if continuation_slots >= SAME_PROCESS_CONTINUATION_BURST {
            return false;
        }
        if self.io.halt_drain.is_some()
            || self.io.pending_halt.is_some()
            || self.env.halt_cell.is_pending()
            || self.native_resource_domain.has_pending_finalizers()
        {
            return false;
        }
        // Block fast resume only when a timer is due, not merely armed. A future
        // timeout -- a `gen_server:call` caller's 5s timeout, a daemon's
        // net_kernel ticktime -- no longer throttles the hot path; a due timer
        // still forces a normal slot so `expire_timers` fires it. Because the
        // gate is re-evaluated every fast-resume slot, a timer that comes due
        // mid-run is detected within one slot of its deadline and serviced by the
        // next normal slot -- the same reduction-boundary granularity the strict
        // "any armed timer" check gave, minus the throttling.
        //
        // `now_ms()` (a vDSO monotonic read) is consulted only when this worker
        // has a timer, so the timer-free hot path (ring,
        // raw send/receive) pays zero clock cost -- the common no-timer slot short
        // -circuits at `peek_earliest_deadline() == None`. The wheel is
        // per-scheduler (`self.kernel.table`), so this reads this worker's own timers,
        // the same per-worker principle as every other guardrail here (a timer
        // owned by a process on a sibling scheduler is on the sibling's wheel and
        // is the sibling's gate's concern).
        if self.kernel.state().has_due_timer()
            || self.kernel.has_pending_wakeups()
            || self.kernel.has_pending_trap_candidates()
            // A native `Env::trap_signal` subscription needs its OS watcher armed
            // by the next normal slot's signal drain; block fast-resume
            // until it is (the list drains to empty on that slot, so no busy loop).
            || self.kernel.state().has_pending_signal_arms()
        {
            return false;
        }
        if self.env.socket_delivery_registry.has_registrations()
            || !self.env.native_message_inbox.is_empty()
            || self.io.port_table.has_pending_messages()
            || !self.io.port_table.is_empty()
            || self.io.port_table.has_ip_tracers()
        {
            return false;
        }
        if !self.kernel.native_drivers_are_empty() || !self.io.apply_result_routes.is_empty() {
            return false;
        }
        if !self.io.dist_inbox_rx.is_empty()
            || !self.io.sched_inbox_rx.is_empty()
            || !self.io.routed_pid_inbox_rx.is_empty()
            || !self.io.autoload_rx.is_empty()
            || !self.io.code_operation_rx.is_empty()
        {
            return false;
        }
        if self.env.vm_registries.os_signal_inbox.has_pending()
            || dreamvm_bif_erlang::trace::has_pending_module_traces()
        {
            return false;
        }
        if self
            .env
            .code_operation_pending
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return false;
        }
        let vm = &self.env.vm_registries;
        if vm.msacc_enabled.load(std::sync::atomic::Ordering::Relaxed)
            || vm
                .wall_time_enabled
                .load(std::sync::atomic::Ordering::Relaxed)
            || vm
                .system_profile_active
                .load(std::sync::atomic::Ordering::Relaxed)
            || vm
                .system_monitor_features
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0
        {
            return false;
        }
        true
    }

    #[cfg(feature = "test-observability")]
    fn fast_resume_world_quiet(&mut self, continuation_slots: u32) -> bool {
        #[cfg(feature = "test-observability")]
        self.fast_resume_observation.record_attempt();
        self.fast_resume_world_quiet_after_attempt(continuation_slots)
    }

    /// Evaluate the run-queue-independent guardrails after the caller has
    /// recorded exactly one attempt.
    #[cfg(feature = "test-observability")]
    fn fast_resume_world_quiet_after_attempt(&mut self, continuation_slots: u32) -> bool {
        if continuation_slots >= SAME_PROCESS_CONTINUATION_BURST {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::ContinuationBurstLimit);
            return false;
        }
        if self.io.halt_drain.is_some() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::HaltDrain);
            return false;
        }
        if self.io.pending_halt.is_some() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::PendingHalt);
            return false;
        }
        if self.env.halt_cell.is_pending() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::VmHalt);
            return false;
        }
        if self.native_resource_domain.has_pending_finalizers() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::NativeFinalizer);
            return false;
        }
        // Block fast resume only when a timer is due, not merely armed. A future
        // timeout -- a `gen_server:call` caller's 5s timeout, a daemon's
        // net_kernel ticktime -- no longer throttles the hot path; a due timer
        // still forces a normal slot so `expire_timers` fires it. Because the
        // gate is re-evaluated every fast-resume slot, a timer that comes due
        // mid-run is detected within one slot of its deadline and serviced by the
        // next normal slot -- the same reduction-boundary granularity the strict
        // "any armed timer" check gave, minus the throttling.
        //
        // `now_ms()` (a vDSO monotonic read) is consulted only when this worker
        // has a timer, so the timer-free hot path (ring,
        // raw send/receive) pays zero clock cost -- the common no-timer slot short
        // -circuits at `peek_earliest_deadline() == None`. The wheel is
        // per-scheduler (`self.kernel.table`), so this reads this worker's own timers,
        // the same per-worker principle as every other guardrail here (a timer
        // owned by a process on a sibling scheduler is on the sibling's wheel and
        // is the sibling's gate's concern).
        if self.kernel.state().has_due_timer() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::DueTimer);
            return false;
        }
        if self.kernel.has_pending_wakeups() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::StagedWakeup);
            return false;
        }
        if self.kernel.with_resident_ops(|residents| residents.has_pending_trap_candidates()) {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::PendingTrap);
            return false;
        }
        // A native `Env::trap_signal` subscription needs its OS watcher armed
        // by the next normal slot's signal drain; block fast-resume until it is
        // (the list drains to empty on that slot, so no busy loop).
        if self.kernel.state().has_pending_signal_arms() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::PendingSignalArm);
            return false;
        }
        if self.env.socket_delivery_registry.has_registrations() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::RegisteredSocket);
            return false;
        }
        if !self.env.native_message_inbox.is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::NativeMessageDelivery);
            return false;
        }
        if self.io.port_table.has_pending_messages() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::PendingPortMessage);
            return false;
        }
        if self.io.port_table.has_ip_tracers() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::IpTracer);
            return false;
        }
        if !self.io.port_table.is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::OpenPort);
            return false;
        }
        if !self.kernel.rust_hosts_is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::RustHost);
            return false;
        }
        if !self.kernel.file_device_service_is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::FileDeviceService);
            return false;
        }
        if !self.io.apply_result_routes.is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::ApplyResultRoute);
            return false;
        }
        if !self.io.dist_inbox_rx.is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::DistributionInbox);
            return false;
        }
        if !self.io.sched_inbox_rx.is_empty() || !self.io.routed_pid_inbox_rx.is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::SchedulerInbox);
            return false;
        }
        if !self.io.autoload_rx.is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::AutoloadCompletion);
            return false;
        }
        if !self.io.code_operation_rx.is_empty() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::CodeOperationInbox);
            return false;
        }
        if self.env.vm_registries.os_signal_inbox.has_pending() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::OsSignal);
            return false;
        }
        if dreamvm_bif_erlang::trace::has_pending_module_traces() {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::ModuleTrace);
            return false;
        }
        if self
            .env
            .code_operation_pending
            .load(std::sync::atomic::Ordering::Acquire)
        {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::CodeOperation);
            return false;
        }
        let vm = &self.env.vm_registries;
        if vm.msacc_enabled.load(std::sync::atomic::Ordering::Relaxed) {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::MicrostateAccounting);
            return false;
        }
        if vm
            .wall_time_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::SchedulerWallTime);
            return false;
        }
        if vm
            .system_profile_active
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::SystemProfile);
            return false;
        }
        if vm
            .system_monitor_features
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
        {
            #[cfg(feature = "test-observability")]
            self.fast_resume_observation
                .record_decline(FastResumeDeclineReason::SystemMonitor);
            return false;
        }
        #[cfg(feature = "test-observability")]
        self.fast_resume_observation.record_accept();
        true
    }

    fn entry_cache_matches_process(task: &Task<LatencyPolicy>, proc: &Process) -> bool {
        // The interp cache holds the `sensitive`-masked effective flags (set at
        // slot entry below), so compare against the same masked view -- otherwise
        // a sensitive+traced process would look perpetually stale.
        proc.flags.effective_trace_flags() == task.interp.trace_flags
            && proc.flags.save_calls_depth == task.interp.save_calls_depth
            && proc.pending_introspect_is_empty()
            && proc.rare_opt().is_none_or(|rare| {
                rare.pending_system_code_checks.is_empty() && rare.pending_purge_scan.is_none()
            })
    }

    /// Drain message wakes produced by the just-completed interpreter slot.
    ///
    /// The returned count feeds the single-receiver inline switch. Keeping the
    /// drain as one method also gives focused tests the exact production seam
    /// without driving the later spawn-intent activation in the same slot.
    fn drain_slot_local_message_wakeups(
        &mut self,
        wakeups: &mut Vec<dreamvm_interp::Wake>,
    ) -> usize {
        let mut woken_count = 0usize;
        for wake in wakeups.drain(..) {
            if self
                .kernel.with_resident(&wake.pid, Self::is_pending_spawn_process).unwrap_or(false)
            {
                continue;
            }
            if self.route_fiber_trap_wake(&wake.pid) {
                continue;
            }
            if let Some(prio) = wake.preflipped {
                // The sender already changed Waiting -> Runnable and captured
                // priority under the resident table borrow.
                woken_count += 1;
                if let Some(pid) = self.kernel.resident_pid(&wake.pid) {
                    self.pool
                        .wake_preflipped(pid, Priority::from_process_priority(prio));
                }
                continue;
            }

            let wake_pid = wake.pid;
            let resident_wake_pid = self.kernel.resident_pid(&wake_pid);
            let mut should_wake = false;
            let mut prio = dreamvm_process::ProcessPriority::Normal;
            if let Some((true, priority)) =
                self.kernel.with_rescheduled_resident_mut(&wake_pid, |proc| {
                    let eligible = proc.wake_eligible();
                    if eligible {
                        proc.status = ProcessStatus::Runnable;
                    }
                    (eligible, proc.flags.priority)
                })
            {
                prio = priority;
                should_wake = true;
            }
            if should_wake {
                if let Some(task) = resident_wake_pid
                    .as_ref()
                    .and_then(|pid| self.pool.get_task_mut(pid))
                {
                    task.priority = Priority::from_process_priority(prio);
                }
                woken_count += 1;
                if let Some(pid) = resident_wake_pid {
                    self.pool.wake(pid);
                }
            } else if resident_wake_pid
                .as_ref()
                .is_none_or(|pid| self.pool.get_task(pid).is_none())
            {
                self.drain_taskless_process_work(&wake_pid);
            }
        }
        woken_count
    }

    /// Drain typed-signal wakes produced by the just-completed slot.
    ///
    /// The boolean disables the message-only inline receiver switch when any
    /// signal made a process runnable.
    fn drain_slot_local_signal_wakeups(&mut self, signal_wakeups: &mut Vec<DreamPid>) -> bool {
        let mut signal_woke_any = false;
        for wake_pid in signal_wakeups.drain(..) {
            if self
                .kernel.with_resident(&wake_pid, Self::is_pending_spawn_process).unwrap_or(false)
            {
                continue;
            }
            if self.route_fiber_trap_wake(&wake_pid) {
                continue;
            }
            let (status, wake_eligible) = self
                .kernel.with_resident(&wake_pid, |process| (Some(process.status.clone()), process.wake_eligible()))
                .unwrap_or((None, false));
            match status {
                Some(_) if wake_eligible => {
                    self.kernel.with_rescheduled_resident_mut(&wake_pid, |proc| {
                        proc.status = ProcessStatus::Runnable;
                    });
                    self.sync_task_priority(&wake_pid);
                    signal_woke_any = true;
                    if let Some(pid) = self.kernel.resident_pid(&wake_pid) {
                        self.pool.wake(pid);
                    }
                }
                Some(ProcessStatus::TrapWaiting) => {
                    let interrupt = self
                        .kernel.with_resident(&wake_pid, |p| p.has_pending_trap_interrupt_exit())
                        .unwrap_or(false);
                    if interrupt {
                        self.interrupt_trap_with_exit_signal(&wake_pid);
                    }
                }
                Some(ProcessStatus::Suspended) => {
                    self.service_suspended_process_signals(&wake_pid);
                }
                Some(_)
                    if self
                        .kernel
                        .resident_pid(&wake_pid)
                        .is_none_or(|pid| self.pool.get_task(&pid).is_none()) =>
                {
                    self.drain_taskless_process_work(&wake_pid);
                }
                Some(ProcessStatus::Runnable) => {
                    self.resume_after_timeout(&wake_pid);
                    self.sync_task_priority(&wake_pid);
                    signal_woke_any = true;
                    if let Some(pid) = self.kernel.resident_pid(&wake_pid) {
                        self.pool.wake(pid);
                    }
                }
                _ => {}
            }
        }
        signal_woke_any
    }

    /// Picks the highest-priority runnable process, runs it for one
    /// scheduler slot, and returns the outcome. Returns `RunResult::Drained`
    /// if no runnable processes remain.
    ///
    /// On normal return the process is marked exited and removed from the pool.
    /// On uncaught exception the process is marked exited and the error is
    /// returned. On `WaitingForMessage` the process is parked (left in the task
    /// map but removed from the run queue) until a message wakes it. On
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
        let result = self.run_one_with_same_process_continuation(false);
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
    /// per-slot `run_one_with_same_process_continuation` does not pay the
    /// registry set/clear cycle on every process slot. The test path
    /// (`run_one`) installs its own guard internally.
    fn install_vm_globals(&self) -> VmGlobalGuard {
        // #25 native-resume probe: install a type-erased pointer to THIS worker's
        // Scheduler so the JIT's in-region batch loops can consult the
        // run-queue / cross-scheduler-inbox / observability facts that live in
        // this crate (below the JIT's). Installed here at worker start (this
        // routine runs once per outer loop, with a clean `&self`) and cleared at
        // worker stop by `VmGlobalGuard::drop`. `addr_of!(*self)` produces the
        // pointer as a permissive raw (not invalidated by the intervening
        // `&mut self` between slots); the reader only ever projects to fields
        // disjoint from the borrows a slot holds. See the `FastResumeProbe` and
        // `fast_resume_scheduler_quiet_erased` safety contracts.
        #[cfg(feature = "unsafe-jit")]
        // The pointer targets `self`, which outlives this guard (the owner drives
        // the run loop on it); `fast_resume_scheduler_quiet_erased` honours the
        // disjointness contract. `addr_of!` avoids forming a `&Scheduler` at
        // capture; the raw-pointer deref itself is encapsulated in the reader.
        dreamvm_interp::install_fast_resume_probe(dreamvm_interp::FastResumeProbe::new(
            std::ptr::addr_of!(*self) as *const (),
            fast_resume_scheduler_quiet_erased,
        ));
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
        dreamvm_bif_ssl::set_current_tls_registry(Arc::clone(&self.env.tls_registry));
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
    fn run_one_with_same_process_continuation(
        &mut self,
        allow_same_process_continuation: bool,
    ) -> RunResult {
        let mut continuation_pid: Option<DreamPid> = None;
        let mut continuation_slots = 0u32;
        let _vm_global_guard = if !allow_same_process_continuation {
            Some(self.install_vm_globals())
        } else {
            None
        };

        loop {
            let continuation_slot = continuation_pid.is_some();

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

            // Advance this worker's clock once per logical slot, including
            // same-process continuation slots, so
            // reduction accounting still advances at slot granularity.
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
            let msacc_on = !continuation_slot
                && dreamvm_bif_erlang::msacc::is_enabled_on(&self.env.vm_registries);
            let msacc_aux_start = if msacc_on && !continuation_slot {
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

            if !continuation_slot {
                // Crashdump requests originate off-thread, but every local
                // snapshot is produced by this scheduler at an ownership-safe
                // slot boundary. Keep this lane unthrottled: fault capture has
                // a short deadline and may be the only work waking an idle VM.
                self.drain_crashdump_requests();

                // A fiber may exit while a transient resolver or eval runner is
                // still active. ProcessTable records that ownership before it
                // drops the fiber; reclaim the runner and its result route at
                // the next slot boundary.
                self.drain_fiber_apply_cancels();
                self.drain_native_resource_finalizers();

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
                // into `pending_wakeups`; the `drain_table_signal_wakeups` call below
                // then transitions those targets Waiting -> Runnable before
                // `pool.dequeue`. This runs every slot, so a timer fires on the first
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
                if self.kernel.state().timers().has_scheduled_slots() {
                    let now = dreamvm_timer::now_ms();
                    self.kernel.expire_timers(now);
                }

                // Drain any signal wakeups that were enqueued by exit_process (e.g.
                // DOWN messages delivered when a monitored process exited last slot)
                // or by timer expiry above. This must happen before pool.dequeue() so
                // that processes woken by these are in the run queue before we check
                // for Drained.
                self.drain_table_signal_wakeups();

                // Drain async socket and port messages into owner mailboxes. A
                // delivered message that targets a parked owner unparks it; this runs
                // before pool.dequeue() so a freshly-woken owner is on the run queue
                // before the Drained check (same contract as the wakeup drains above).
                self.deliver_async_io_messages();

                // Serve purge live-frame scans for tasks parked in a trapping BIF before
                // polling trap completions. Ordinary cross-process introspection still
                // runs in the target's interpreter slot.
                self.serve_parked_check_process_code_requests();

                // Resume any process whose blocking-I/O BIF trap has completed: its
                // driver task pushed the result, so write it into X[0] and unpark the
                // process. Same contract as the drains above -- runs before pool.dequeue
                // so a freshly-resumed process is on the run queue before the Drained
                // check. This is the resume half of the BIF trapping convention.
                //
                // Install this VM's socket-delivery registry for the trap-completion
                // poll: a connect trap that arms its socket's default `{active, true}`
                // delivery (`gen_tcp:connect` with no explicit `{active, _}`) calls
                // Registries are set once before the loop by VmGlobalGuard.
                self.enforce_fiber_pending_work_limits();
                self.resume_completed_traps();

                if self
                    .env
                    .code_operation_pending
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    self.drive_code_operations();
                }

                // Drain the persistent DistInbox and apply every queued event to the
                // ProcessTable. Non-blocking: the inbox uses
                // Arc<Mutex<Vec>> and drain() returns immediately with an empty Vec if
                // nothing is queued. Runs before pool.dequeue so events pushed by the
                // dist coordinator in the previous cycle are visible to processes woken
                // in this slot. This matches the BEAM slot-boundary semantics: messages
                // queued externally are not visible until the next slot boundary.
                // Throttle feature-specific drains (module loads, dist, host
                // ops, rust hosts, substrate queries) to every 64th slot while
                // compute work remains in the CONTINUATION path. An empty run
                // queue always drains: an off-thread completion may be the only
                // event capable of making a parked process runnable. The
                // run_one path (tests, one-shot) also always drains.
                // For workloads that don't use distribution or NodeSubstrate
                // (ring, gen_server, most compute), these channels are always
                // empty -- try_recv costs ~6% of ring's cycles.
                // Latency for a real dist/host message is bounded to ~64 slots.
                if !allow_same_process_continuation
                    || self.pool.runnable_count() == 0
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
                // `drain_table_signal_wakeups` below, and it has the same rule:
                // the poll must run after the last reply-producing drain of the
                // slot, not before it. Gated twice so the common slot pays
                // nothing: the drain must have applied something, and some trap
                // must actually be published. `has_pending_trap_candidates` is
                // the no-drain form of that check, so a scheduler with no
                // trapped process never builds the candidate list at all.
                if inbound_signal_applied && self.kernel.has_pending_trap_candidates() {
                    self.resume_completed_traps();
                }

                // The first wakeup drain at the top of this slot ran before the
                // inbound-event drains above
                // (`drain_dist_inbox`, `drain_host_ops`, `drain_substrate_queries`,
                // `drain_scheduler_inbox`). Those drains are Category-B producers: they
                // push a signal / mailbox message and a pid onto
                // `ProcessTable::pending_wakeups` (flipping the target `Waiting ->
                // Runnable` via `deliver_external`, or leaving it `Waiting` for a
                // signal), but they do not call `pool.wake` themselves -- they cannot,
                // because the enqueue is the scheduler's job (`drain_table_signal_wakeups`
                // owns the `&mut self.pool` enqueue + the priority sync). So any wakeup an
                // inbound dist/host/cross-sched event produced this slot would otherwise
                // sit in `pending_wakeups` un-enqueued until the next slot's top-of-loop
                // drain -- and if those are the only runnable processes, `pool.dequeue`
                // below returns `Drained` and the daemon parks, stranding the woken
                // process (e.g. `global_name_server` waking on a nodeup/RegSend at each
                // inbound peer connect) on the `pending_wakeups` Vec until the idle
                // safety-net timeout or the next inbound event happens to re-enter
                // `run_one` call. The debug wedge invariant detects this state, but
                // the second drain is what prevents it in normal execution.
                //
                // Draining again here, after every inbound producer and before
                // `pool.dequeue`, enqueues those wakeups in the same slot, so a
                // process woken by an inbound event is on the run queue before the
                // Drained check, exactly like the top-of-slot timer / async-io / trap
                // wakeups already are. With no inbound traffic this is an empty
                // `pending_wakeups` drain.
                //
                // OTP analogue: `erts_proc_notify_new_sig` enqueues the receiver onto its
                // run queue atomically with the signal append; DREAM defers the enqueue
                // to this drain, so the drain must run after the last signal-append of the
                // slot, not before it.
                self.drain_table_signal_wakeups();

                // Wedge sentinel (debug builds only).
                //
                // Invariant: every process with status `Runnable` must be in the run
                // queue (`pool.in_queue`). A "Runnable but unenqueued" process is the
                // wakeup-loss class of bug -- the producer flipped status without
                // enqueueing, so the scheduler never schedules it and the process
                // hangs silently.
                //
                // This O(n) scan fires at every slot boundary in debug builds. It is
                // cheap relative to the slot itself; skip it in release builds where
                // the overhead would compound over millions of slots.
                //
                // Recovery: auto-enqueue the wedged process so the bug is non-fatal
                // even in a debug build running acceptance tests.
                #[cfg(debug_assertions)]
                self.check_wedge_invariant();

                // Defensive ghost-pid skip: `Pool::remove_task` now calls
                // `PriorityQueue::remove_by_pid` to scrub the run queue at exit time,
                // so ghost entries (a pid in the queue with no backing Task) should
                // not occur under normal operation.  However a `wake` that races past
                // `remove_task` can still inject one, so the skip loop is kept as a
                // fallback.  Skipping a ghost pid is OTP-faithful: a dead pid in the
                // run queue is a no-op for scheduling.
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
                    return RunResult::NodeTerminated(reason.into_term());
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

            let (erl_pid, task) = if let Some(pid) =
                continuation_pid.take().filter(|_| !dispatch_halted)
            {
                let Some(task) = self.pool.get_task_mut(&pid) else {
                    if self.native_resource_domain.has_pending_finalizers() {
                        continue;
                    }
                    self.kernel.finish_quiescence_fences();
                    return RunResult::Drained;
                };
                (pid, task)
            } else {
                loop {
                    let dequeued = self.pool.dequeue();
                    #[cfg(feature = "test-observability")]
                    if dequeued.is_some() {
                        self.work_observation.record_run_queue_dequeue();
                    } else {
                        self.work_observation.record_empty_run_queue_poll();
                    }
                    let candidate = match dequeued.filter(|_| !dispatch_halted) {
                        Some(pid) => pid,
                        None => {
                            // No runnable processes. Check for spawn intents from
                            // prior slots that haven't been drained yet (defensive).
                            self.drain_spawn_intents();

                            // system_profile(_, [scheduler]) idle edge: the run queue is
                            // drained and this scheduler thread is about to park. Emit the
                            // busy->idle `inactive` transition here -- the scheduler-thread
                            // sleep point (OTP `sched_waiting`) -- rather than per process
                            // slot. Covers both the Drained park and the halt-drain return
                            // below (a halting scheduler is going permanently idle).
                            Self::profile_scheduler_idle_edge(
                                &mut self.kernel,
                                &self.env,
                                self.id.get(),
                                &mut self.sched_profile_active,
                            );

                            // A real `user_drv` exits after its prim_tty reader
                            // reports EOF. Do not turn that EOF into a halt until
                            // the run queue is empty: a pipe can deliver the final
                            // command and EOF back-to-back, while the shell still
                            // has the command queued for evaluation. Halting at
                            // slot entry loses that buffered input. The latch is
                            // VM-scoped and ignored for `-noshell` users.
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

                            // Quiescence is where an armed init:stop halt surfaces:
                            // every wakeup / timer / async-io / trap-resume drain
                            // already ran this call, so an empty run queue means the
                            // pending message-driven work (e.g. the shell printing
                            // `ok` after `q().`) genuinely finished -- the same
                            // state OTP's emulator is in when `halt()` fires at the
                            // end of init's shutdown walk.
                            // Applied fences are part of reaching that quiescent
                            // boundary and must settle before the owner sees halt.
                            self.kernel.finish_quiescence_fences();
                            if self.native_resource_domain.has_pending_finalizers() {
                                continue;
                            }
                            if let Some(drain) = self.io.halt_drain.take() {
                                return RunResult::HaltRequested(drain.code);
                            }
                            return RunResult::Drained;
                        }
                    };
                    candidate
                        .local_parts(self.kernel.state().identity_domain())
                        .expect("run-queue pid must belong to this VM");
                    // A stale token can race ahead of pending-spawn activation.
                    // The child has no Task yet, but it is not lifecycle-only:
                    // preserve every accepted signal and frame request until
                    // the intent drain seats execution state.
                    if self
                        .kernel.with_resident(&candidate, Self::is_pending_spawn_process).unwrap_or(false)
                    {
                        continue;
                    }
                    // Suspended (`erlang:suspend_process/1,2`): a process suspended after
                    // it was enqueued -- by another process's BIF this or a prior slot,
                    // possibly on a sibling scheduler (the `SuspendProcess` drain applies
                    // `suspend_target` under our `&mut`) -- is popped here but must NOT
                    // run. `dequeue` already removed it from the run queue, so skipping it
                    // holds it off the CPU; `resume_process` re-enqueues it via
                    // `pending_wakeups` once every suspender's count reaches zero. Without
                    // this skip a runnable/spinning target would run its slot and the
                    // yield arm would reset it to `Runnable`, silently undoing the
                    // suspend. OTP holds a suspended process off the run queue via
                    // `ERTS_PSFLG_SUSPENDED`; this is the DREAM analogue at the dequeue
                    // point.
                    if matches!(
                        self.kernel.with_resident(&candidate, |p| p.status.clone()),
                        Some(ProcessStatus::Suspended)
                    ) {
                        continue;
                    }
                    if self.pool.get_task(&candidate).is_some() {
                        self.apply_autoload_completion(&candidate);
                    }
                    if let Some(task) = self.pool.get_task_mut(&candidate) {
                        break (candidate, task);
                    }
                    // A lifecycle-only process never runs an interpreter slot.
                    // Serve its native signal stream and frame-less introspection
                    // work on this owner thread, then pull the next queue entry.
                    self.drain_taskless_process_work(&candidate);
                }
            };
            // The process selected for this slot is resident in this scheduler's
            // table. Derive its packed local identity once and retain it across the
            // scheduler entry, arena, accounting, and common result paths. The
            // interpreter receives the same key below; no process borrow or
            // lifecycle state is retained across dispatch.
            erl_pid
                .local_parts(self.kernel.state().identity_domain())
                .expect("a scheduler slot always carries this VM's process identity");
            let current_pid_key = self
                .kernel
                .table
                .local_pid_key(&erl_pid)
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
            let sig_limit = self.kernel.effective_pending_work_limit(
                &erl_pid,
                dreamvm_process::PendingWorkKind::PendingSignals,
            );
            let sig_cap = sig_limit
                .map(dreamvm_process::PendingWorkLimit::get)
                .unwrap_or(0);
            let mut signal_queue_len = 0usize;
            let mut sigq_over_cap = false;
            let mut running_slot = RunningSlotContext::default();
            if !continuation_slot || sig_cap > 0 {
                if let Some(proc) = self.kernel.table.get_mut_by_local_key(&current_pid_key) {
                    if !continuation_slot {
                        proc.status = ProcessStatus::Running;
                    }
                    if sig_cap > 0 {
                        signal_queue_len = proc.pending_signal_len();
                        sigq_over_cap = (signal_queue_len as u64) >= sig_cap;
                    }
                    running_slot.pending_introspect = !proc.pending_introspect_is_empty();
                    running_slot.pending_system_code_checks = proc.has_pending_system_code_checks();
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
                    task.interp.save_calls_depth = proc.flags.save_calls_depth;
                } else if !continuation_slot {
                    task.interp.trace_flags = 0;
                    task.interp.save_calls_depth = None;
                }
            } else {
                // A same-process continuation kept the process Running and proved
                // the slot-entry caches current at the prior yield. Avoid the
                // process-table probe here; a trace/save_calls change or rare
                // entry request disables continuation before reaching this path.
            }
            if sigq_over_cap {
                tracing::warn!(
                    pid = %erl_pid,
                    signal_queue_len = signal_queue_len,
                    cap = sig_cap,
                    "signal-queue hard cap (max_signal_queue_len) breached; terminating \
                     process with {{signal_queue_overflow, N}}"
                );
                let overflow_atom = self
                    .env
                    .atom_table
                    .intern("signal_queue_overflow")
                    .expect("atom table cap");
                let reason = Term::tuple(vec![
                    Term::atom_indexed(overflow_atom),
                    Term::int(i64::from(
                        sig_limit.expect("positive cap has a checked limit"),
                    )),
                ]);
                self.pool.remove_task(&erl_pid);
                self.close_owned_ports_with_reason(&erl_pid, &reason);
                self.cleanup_owned_ets_tables(&erl_pid);
                self.cleanup_owned_resources(&erl_pid);
                let node_down = self.apply_application_controller_exit_policy(&erl_pid, &reason);
                self.emit_exit_trace(&erl_pid, reason.clone());
                self.kernel
                    .exit_process(&erl_pid, ExitReason::Abnormal(reason.clone()));
                if let Some(node_reason) = node_down {
                    return RunResult::NodeTerminated(node_reason);
                }
                return RunResult::Exited(erl_pid, ExitReason::Abnormal(reason), Term::from(0i64));
            }

            // The trace-flag and save-calls caches were synced in the entry
            // `ProcessTable` borrow above, next to the Running transition and
            // signal-cap check.

            // Reset reduction budget for this slot.
            task.interp.fcalls = LatencyPolicy::SLOT_BUDGET;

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
            let sched_hook = if task.interp.trace_flags & SCHED_TRACE_FLAGS != 0 {
                sched_trace_hook(&mut self.kernel, &erl_pid, &task.module, task.interp.ip)
            } else {
                None
            };
            if let Some((tracer, exiting, mfa)) = sched_hook {
                let what = if exiting { "in_exiting" } else { "in" };
                self.kernel.with_resident_ops(|residents| {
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
            // `self.kernel.table`, disjoint from `self.pool`) is valid. Gated on a
            // registered `runnable_procs` profiler, so the hot path pays nothing.
            // The self-drop (`is_system_profiler`) reproduces OTP's dispatcher-side
            // `from == receiver` drop: a self-registered profiler observes every
            // process EXCEPT itself. Its own transitions still arm `profile_runnable`
            // (mirroring OTP, where the state is tracked and only the message is
            // dropped at delivery), so the paired schedule-OUT `inactive` is likewise
            // suppressed for the profiler and never leaks a self-message.
            if !continuation_slot
                && dreamvm_bif_erlang::system_profile::runnable_procs_active(
                    &self.env.vm_registries,
                )
                && !task.profile_runnable
                && !Self::is_system_profiler(&erl_pid, &self.env.vm_registries)
            {
                let module = task
                    .interp
                    .dispatch_module
                    .as_deref()
                    .unwrap_or(&*task.module);
                let where_term = mfa_term_at_ip(module, task.interp.ip, &self.env.atom_table);
                let vm_registries = &self.env.vm_registries;
                self.kernel.with_resident_ops(|residents| {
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
            // system_profile(_, [scheduler]) busy edge: this scheduler thread is
            // dispatching a process. Emit `active` only on the idle->busy TRANSITION
            // (OTP `sched_active`, `erl_process.c:2946`) -- a scheduler running many
            // back-to-back slots stays active and emits nothing until it next parks.
            // The paired `inactive` fires at the Drained park above.
            if !continuation_slot {
                Self::profile_scheduler_busy_edge(
                    &mut self.kernel,
                    &self.env,
                    self.id.get(),
                    &mut self.sched_profile_active,
                );
            }

            // Install the running process's young cons Region as this scheduler
            // thread's current arena. Every Term::cons built during the slot then
            // belongs to that process. The unbound guard is an explicitly unsafe
            // scheduler capability: a lexical heap borrow cannot span the slot
            // because BIFs must look this process up through the table again. Its
            // Drop still guarantees context-out on early return or unwind.
            #[cfg(feature = "unsafe-arena")]
            let mut arena_guard = None;
            #[cfg(feature = "unsafe-arena")]
            if let Some(proc) = self.kernel.table.get_mut_by_local_key(&current_pid_key) {
                // SAFETY: this scheduler owns the process exclusively for the
                // slot. `arena_guard` drops before any exit arm can reclaim the
                // heap, and every live term is in the process root
                // set at collection boundaries.
                arena_guard = Some(unsafe { proc.heap.install_arena() });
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
            }
            #[cfg(not(feature = "unsafe-arena"))]
            let _alloc_pressure_guard =
                self.kernel
                    .table
                    .get_by_local_key(&current_pid_key)
                    .map(|proc| {
                        dreamvm_gc::arm_alloc_pressure_cap(
                            proc.heap.young_limit(),
                            proc.heap.young_len(),
                        );
                        SnapshotAllocPressureGuard
                    });
            dreamvm_gc::set_stack_words(task.interp.stack_words);

            let sched_wall_time_on = !continuation_slot
                && dreamvm_bif_erlang::scheduler_wall_time::is_enabled_on(&self.env.vm_registries);
            let long_schedule_timing_on = !continuation_slot
                && dreamvm_bif_erlang::trace::system_monitor_long_schedule_on(
                    &self.env.vm_registries,
                );
            let slot_timing_on = msacc_on || sched_wall_time_on || long_schedule_timing_on;

            // Drive the process for one slot via the dispatcher.
            #[cfg(feature = "test-observability")]
            if continuation_slot {
                self.work_observation.record_inline_process_slot();
            } else {
                self.work_observation.record_normal_process_slot();
            }
            // Wire the ProcessBifCtx so that spawn/send/self BIFs can reach the
            // process table. The block scope ensures `proc_ctx` (and thus the
            // mutable borrow of `self.kernel.table`) is dropped before the subsequent
            // owner-aware process-exit calls below.
            let (
                result,
                mut wakeups,
                mut signal_wakeups,
                mut loaded_modules,
                mut deleted_modules,
                slot_elapsed,
            ) = {
                // Snapshot the read-mostly slot context handles. The cache refreshes
                // only when a generation changed; unchanged compute slots avoid the
                // module/init-args read locks entirely.
                let init_args_arc = self.slot_context_cache.init_args(&self.env);
                let module_table = self.slot_context_cache.module_table(&self.env);
                // Snapshot the runtime scheduler count for this slot's
                // `system_info` replies (Relaxed: set once at boot, never races a
                // reader). Bound before `proc_ctx` so the `&mut self.io`/`&mut
                // self.kernel.table` borrows below do not conflict with the `&self.env`
                // read.
                let scheduler_count = self
                    .env
                    .scheduler_count
                    .load(std::sync::atomic::Ordering::Relaxed);
                let mut proc_ctx = ProcessBifCtx {
                    resident_ops: ResidentOps::bind(
                        &mut self.kernel.table,
                        Some(dreamvm_process::CurrentResident::new(
                            &erl_pid,
                            &current_pid_key,
                        )),
                    ),
                    services: (&self.kernel.services).into(),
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
                    process_bif_table: &self.env.bifs.process_bif_table,
                    atom_table: &self.env.atom_table,
                    prepared_code: Arc::clone(&self.env.vm_registries.prepared_code),
                    code_load_epoch: Arc::clone(&self.env.code_load_epoch),
                    // Seed from the per-scheduler scratch (mem::take leaves an empty
                    // Vec in its place) so the slot reuses the prior slot's capacity
                    // instead of reallocating from zero. The drained buffer is handed
                    // back at the post-dispatch wakeup loops below. Same reuse shape
                    // as `ProcessTable::take_pending_wakeups` / `restore_wakeups_buffer`.
                    wakeups: std::mem::take(&mut self.wakeups_scratch),
                    signal_wakeups: std::mem::take(&mut self.signal_wakeups_scratch),
                    lists_ho_bif_table: Some(&self.env.bifs.lists_ho_bif_table),
                    maps_ho_bif_table: Some(&self.env.bifs.maps_ho_bif_table),
                    ets_bif_table: Some(&self.env.bifs.ets_bif_table),
                    ets_registry: Some(Arc::clone(&self.env.ets_registry)),
                    ets_ho_bif_table: Some(&self.env.bifs.ets_ho_bif_table),
                    ssl_ho_bif_table: Some(&self.env.bifs.ssl_ho_bif_table),
                    // Dispatch snapshot for this slot. Refreshed from the module
                    // registry only when code loading/purge bumped the generation.
                    module_table: Some(module_table),
                    code_server: Some(Arc::clone(&self.env.code_server)),
                    code_path: Some(Arc::clone(&self.env.code_path)),
                    code_service: Some(Arc::clone(&self.code_service)),
                    // Both arms are spelled out. The field is unconditional in
                    // `dreamvm-interp` precisely because this literal cannot
                    // `cfg` on that crate's `test-observability`; leaving the
                    // `not(...)` arm off would reintroduce the missing-field
                    // build break whenever a dependent enables the interpreter's
                    // observability without the scheduler's.
                    #[cfg(feature = "test-observability")]
                    code_service_observation: Some(Arc::clone(&self.env.code_service_observation)),
                    #[cfg(not(feature = "test-observability"))]
                    code_service_observation: None,
                    loaded_modules: std::mem::take(&mut self.loaded_modules_scratch),
                    deleted_modules: std::mem::take(&mut self.deleted_modules_scratch),
                    init_args: Some(init_args_arc),
                    init_started_gate: Arc::clone(&self.env.init_started_gate),
                    // Port BIF dispatch: wire the port table so open_port/2,
                    // port_command/2, port_close/1, port_connect/2, and
                    // port_info/1,2 reach the scheduler's PortTable.
                    port_table: Some(&mut self.io.port_table),
                    halt_request: Some(&mut self.io.pending_halt),
                    // Fresh each slot. `maybe_arm_halt_drain` sets this when
                    // an `erlang:halt` flush-drain call must stop its caller at the
                    // halt site; the interp intercept consumes it within the slot.
                    halt_caller: false,
                    persistent_term_table: Some(Arc::clone(&self.env.persistent_term_table)),
                    native_imports: Some(Arc::clone(&self.env.native_imports)),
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
                        online_count: self
                            .env
                            .vm_registries
                            .online_schedulers
                            .load(std::sync::atomic::Ordering::Relaxed)
                            .min(scheduler_count as usize)
                            as u32,
                        scheduler_id: self.id.get(),
                        // OTP reports `smp_support` at every scheduler count,
                        // including `+S 1`, because SMP has been mandatory since
                        // OTP 21
                        // (`erl_bif_info.c:3249`, `BIF_RET(am_true)` with no count
                        // guard). `multi_scheduling` likewise reports OTP's enabled
                        // default.
                        smp_support: true,
                        dist_buf_busy_limit: self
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
                async_bif::set_slot_pid_only(&self.async_bif_vm_state, current_pid.clone());
                resource_registry::set_current_process(current_pid);
                // Pre-seed `dispatch_module` with the task's Arc on the first slot
                // so `Dispatcher::new` takes the `Some(saved)` path and reuses the
                // shared Arc instead of creating a new one via `Arc::new(module.clone())`.
                // On resume slots the dispatcher already saved its Arc into
                // `dispatch_module` on park, so this is a no-op.
                if task.interp.dispatch_module.is_none() {
                    task.interp.dispatch_module = Some(Arc::clone(&task.module));
                }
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
                    task.interp.bif_table = Some(Arc::clone(&self.env.bifs.bif_table));
                }
                let outcome = Dispatcher::new(
                    &mut task.interp,
                    &task.module,
                    &self.env.bifs.bif_table,
                    Some(&mut proc_ctx),
                )
                .run();
                resource_registry::clear_current_process();
                async_bif::clear_slot_pid_only(&self.async_bif_vm_state);
                // Store elapsed as Duration for sub-ms precision comparison.
                let slot_elapsed = slot_start.map(|start| start.elapsed());
                let wakeups = proc_ctx.wakeups;
                let signal_wakeups = proc_ctx.signal_wakeups;
                // Drain any modules that the `code:ensure_loaded` / `code:load_file`
                // intercepts loaded this slot. The intercepts already spliced
                // them into `proc_ctx.module_table` (the slot's eager snapshot);
                // here we mirror those loads into `Scheduler::module_table` so
                // the *next* slot's `ProcessBifCtx` is cloned from a table that
                // already has them. Without this drain, every cross-slot
                // first-touch of a freshly-loaded module misses, triggers an
                // auto-load roundtrip, and the auto-load hook converges -- the
                // observable behaviour is the same but with an extra round
                // through `error_handler:undefined_function/3`.
                let loaded_modules = std::mem::take(&mut proc_ctx.loaded_modules);
                let deleted_modules = std::mem::take(&mut proc_ctx.deleted_modules);
                (
                    outcome,
                    wakeups,
                    signal_wakeups,
                    loaded_modules,
                    deleted_modules,
                    slot_elapsed,
                )
            };
            #[cfg(feature = "test-observability")]
            self.authority_observation
                .record_schedule_boundary(task.interp.x_regs.len(), task.interp.y_top);
            let post_slot_fcalls = task.interp.fcalls;
            let post_slot_trace_flags = task.interp.trace_flags;
            let post_slot_ip = task.interp.ip;
            let post_sched_trace_module =
                (post_slot_trace_flags & SCHED_TRACE_FLAGS != 0).then(|| Arc::clone(&task.module));
            let post_long_schedule_module = long_schedule_timing_on
                .then(|| Arc::clone(task.interp.dispatch_module.as_ref().unwrap_or(&task.module)));
            // A module reloaded THIS slot wins over a delete this slot, so register
            // the loads first, then remove only the deleted modules that were not
            // reloaded. This keeps a same-slot `code:delete(M)` + auto-reload (the
            // deleted module re-loaded on a follow-up call in the same slot) correct
            // -- M ends up present. The reloaded-name set is built only when a delete
            // actually happened this slot (rare); the common no-delete slot skips it.
            let reloaded: std::collections::HashSet<dreamvm_term::AtomIndex> =
                if deleted_modules.is_empty() {
                    std::collections::HashSet::new()
                } else {
                    loaded_modules.iter().map(|dm| dm.name.clone()).collect()
                };
            for dm in loaded_modules.drain(..) {
                self.register_module_mirror(dm);
            }
            for name in deleted_modules.drain(..) {
                if !reloaded.contains(&name) {
                    self.unregister_module(&name);
                }
            }
            self.loaded_modules_scratch = loaded_modules;
            self.deleted_modules_scratch = deleted_modules;

            // msacc: the dispatch span (`slot_elapsed`, the `Dispatcher::run` call
            // bracketed by `slot_start`/`slot_start.elapsed()` above) is time
            // running BEAM code -- the `emulator` state.
            if msacc_on && let Some(slot_elapsed) = slot_elapsed {
                self.msacc_acc.record(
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
            let spent = (LatencyPolicy::SLOT_BUDGET as i64 - post_slot_fcalls as i64).max(0) as u64;
            self.env.vm_registries.runtime_metrics.add_reductions(spent);
            if let Some(proc) = self.kernel.table.get_mut_by_local_key(&current_pid_key) {
                proc.reductions = proc.reductions.saturating_add(spent);
            }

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
            if let Some(module) = post_sched_trace_module.as_ref()
                && let Some((tracer, exiting, mfa)) =
                    sched_trace_hook(&mut self.kernel, &erl_pid, module, post_slot_ip)
            {
                let what = if exiting { "out_exiting" } else { "out" };
                self.kernel.with_resident_ops(|residents| {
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
            // receives an `inactive` about itself. The flag is still cleared so a
            // later re-activation edge is detected cleanly, but no message is built.
            if !continuation_slot
                && dreamvm_bif_erlang::system_profile::runnable_procs_active(
                    &self.env.vm_registries,
                )
                && !Self::is_system_profiler(&erl_pid, &self.env.vm_registries)
            {
                let stays_runnable = matches!(result, Err(InterpError::Yielded { .. }));
                if !stays_runnable
                    && let Some(task) = self.pool.get_task_mut(&erl_pid)
                    && task.profile_runnable
                {
                    task.profile_runnable = false;
                    let module = task
                        .interp
                        .dispatch_module
                        .as_deref()
                        .unwrap_or(&*task.module);
                    let where_term = mfa_term_at_ip(module, task.interp.ip, &self.env.atom_table);
                    let vm_registries = &self.env.vm_registries;
                    self.kernel.with_resident_ops(|residents| {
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
                    &self.env.vm_registries,
                    self.id.get(),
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
                    &self.env.vm_registries,
                );
                let prev_active = self.env.vm_registries.active_us.load(Ordering::Relaxed);
                let new_active = prev_active.saturating_add(elapsed_us).min(total_us);
                self.env
                    .vm_registries
                    .active_us
                    .store(new_active, Ordering::Relaxed);
                self.env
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
                // threshold=0 this means any slot that takes > 0ns fires.
                let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                    &self.env.vm_registries,
                );
                if let Some(mon_pid) = snap.pid.as_ref() {
                    let threshold = std::time::Duration::from_millis(snap.long_schedule_ms);
                    if snap.long_schedule_ms == 0 && !slot_elapsed.is_zero()
                        || snap.long_schedule_ms > 0 && slot_elapsed > threshold
                    {
                        let in_mfa_term = post_long_schedule_module
                            .as_deref()
                            .map(|module| {
                                mfa_term_at_ip(module, post_slot_ip, &self.env.atom_table)
                            })
                            .unwrap_or_else(|| atom_undefined_from_table(&self.env.atom_table));
                        let elapsed_ms = slot_elapsed.as_millis() as u64;
                        let pid_term = Term::pid(erl_pid.clone());
                        // OTP emits {in, InMfa} for the entry mfa and {out,
                        // undefined} until the long_schedule end-fire (which
                        // DREAM doesn't track separately yet). v7 F4: previously
                        // we passed in_mfa twice, so tools diffing in vs out to
                        // detect stuck functions saw duplicate data.
                        let out_mfa_term = atom_undefined_from_table(&self.env.atom_table);
                        let msg = build_long_schedule_msg(
                            &pid_term,
                            elapsed_ms,
                            &in_mfa_term,
                            &out_mfa_term,
                            &self.env.atom_table,
                        );
                        let mon_pid_clone = mon_pid.clone();
                        mon_pid_clone
                            .local_parts(self.kernel.state().identity_domain())
                            .expect("system monitor target must belong to this VM");
                        self.kernel.with_resident_ops(|residents| residents.send(&mon_pid_clone, msg));
                        // Wake the monitor process if it was parked on receive.
                        if self
                            .kernel.with_resident(&mon_pid_clone, |p| p.wake_eligible())
                            .unwrap_or(false)
                        {
                            self.kernel.with_rescheduled_resident_mut(&mon_pid_clone, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                            self.pool.wake(mon_pid_clone);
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
            if dreamvm_bif_erlang::trace::system_monitor_long_msgq_on(&self.env.vm_registries) {
                let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                    &self.env.vm_registries,
                );
                // The atom-table handle is taken before the visit because the
                // watermark check needs it inside the resident borrow, and a
                // scoped visit holds the owner for its duration. It costs a
                // refcount bump only when `long_message_queue` is actually
                // armed, which the enclosing flag check already established.
                let atom_table = Arc::clone(&self.env.atom_table);
                if let Some(mon_pid) = snap.pid.as_ref()
                    && let Some(Some((_, msg))) =
                        self.kernel.with_resident_mut(&erl_pid, |proc| {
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
                    self.kernel.with_resident_ops(|residents| residents.send(&mon_pid_clone, msg));
                    // Wake the monitor process if it was parked on receive.
                    if self
                        .kernel.with_resident(&mon_pid_clone, |p| p.wake_eligible())
                        .unwrap_or(false)
                    {
                        self.kernel.with_rescheduled_resident_mut(&mon_pid_clone, |proc| {
                            proc.status = ProcessStatus::Runnable;
                        });
                        self.pool.wake(mon_pid_clone);
                    }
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
            {
                let suspends = self.io.port_table.take_busy_suspends();
                if !suspends.is_empty()
                    && dreamvm_bif_erlang::trace::system_monitor_busy_port_on(
                        &self.env.vm_registries,
                    )
                {
                    let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                        &self.env.vm_registries,
                    );
                    if snap.busy_port
                        && let Some(mon_pid) = snap.pid.as_ref()
                    {
                        let mon_pid = mon_pid.clone();
                        mon_pid
                            .local_parts(self.kernel.state().identity_domain())
                            .expect("system monitor target must belong to this VM");
                        for (sus_pid, port) in suspends {
                            if sus_pid
                                .local_parts(self.kernel.state().identity_domain())
                                .is_none()
                            {
                                continue;
                            }
                            let port_term = dreamvm_term::Term::port(port);
                            let msg = build_busy_port_monitor_msg(
                                &sus_pid,
                                port_term,
                                false,
                                &self.env.atom_table,
                            );
                            self.kernel.with_resident_ops(|residents| residents.send(&mon_pid, msg));
                        }
                        // Wake the monitor process if it was parked on receive.
                        if self
                            .kernel.with_resident(&mon_pid, |p| p.wake_eligible())
                            .unwrap_or(false)
                        {
                            self.kernel.with_rescheduled_resident_mut(&mon_pid, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                            self.pool.wake(mon_pid);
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
            self.flush_port_monitor_downs();

            // Enforce the optional mailbox cap at the same boundary as the
            // `long_message_queue` monitor check above. Zero disables the cap.
            // A breach terminates the owner through the normal exit cascade;
            // no message is selectively dropped.
            let limit = self.kernel.effective_pending_work_limit(
                &erl_pid,
                dreamvm_process::PendingWorkKind::PendingMessages,
            );
            let cap = limit
                .map(dreamvm_process::PendingWorkLimit::get)
                .unwrap_or(0);
            let mailbox_over_cap = cap > 0
                && self.kernel.with_resident(&erl_pid, |proc| {
                    (proc.pending_message_len() as u64) >= cap
                        && !matches!(proc.status, ProcessStatus::Exiting(_))
                }).unwrap_or(false);
            if mailbox_over_cap {
                let mq_len = self
                    .kernel.with_resident(&erl_pid, |p| p.pending_message_len())
                    .unwrap_or(0);
                tracing::warn!(
                    pid = %erl_pid,
                    mailbox_len = mq_len,
                    cap = cap,
                    "mailbox hard cap (max_message_queue_len) breached; terminating \
                     process with {{message_queue_overflow, N}}"
                );
                let overflow_atom = self
                    .env
                    .atom_table
                    .intern("message_queue_overflow")
                    .expect("atom table cap");
                let reason = Term::tuple(vec![
                    Term::atom_indexed(overflow_atom),
                    Term::int(i64::from(limit.expect("positive cap has a checked limit"))),
                ]);
                self.pool.remove_task(&erl_pid);
                self.close_owned_ports_with_reason(&erl_pid, &reason);
                self.cleanup_owned_ets_tables(&erl_pid);
                self.cleanup_owned_resources(&erl_pid);
                let node_down = self.apply_application_controller_exit_policy(&erl_pid, &reason);
                self.emit_exit_trace(&erl_pid, reason.clone());
                self.kernel
                    .exit_process(&erl_pid, ExitReason::Abnormal(reason.clone()));
                if let Some(node_reason) = node_down {
                    return RunResult::NodeTerminated(node_reason);
                }
                return RunResult::Exited(erl_pid, ExitReason::Abnormal(reason), Term::from(0i64));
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
            if let Some(code) = self.io.pending_halt.take() {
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
                self.request_global_halt(code, kind);
                if self.io.halt_drain.is_none() {
                    self.io.halt_drain = Some(crate::io::HaltDrain {
                        code,
                        slots_left: HALT_DRAIN_SLOT_BUDGET,
                    });
                }
            }
            // Backstop: a busy-looping process must not postpone the halt
            // forever (OTP guarantees the halt via force-kill in
            // `init.erl::shutdown_pids`). Decrement per completed slot; on
            // exhaustion surface the halt unconditionally.
            if let Some(drain) = self.io.halt_drain.as_mut() {
                drain.slots_left = drain.slots_left.saturating_sub(1);
                if drain.slots_left == 0 {
                    let code = drain.code;
                    self.io.halt_drain = None;
                    return RunResult::HaltRequested(code);
                }
            }

            // Drain in production order. The buffers are returned to their
            // per-scheduler scratch fields so steady-state slots retain their
            // allocation. The message count feeds the single-receiver inline
            // switch; any typed-signal wake disables that optimization.
            let woken_count = self.drain_slot_local_message_wakeups(&mut wakeups);
            // Hand the drained (empty, capacity-preserved) buffer back to the
            // per-scheduler scratch so the next slot's `ProcessBifCtx` reuses it.
            self.wakeups_scratch = wakeups;
            let signal_woke_any =
                self.drain_slot_local_signal_wakeups(&mut signal_wakeups);
            self.signal_wakeups_scratch = signal_wakeups;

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
            let result = match result {
                Ok(v) => Ok(v.copy_into(&mut dreamvm_term::Arena::off_heap())),
                Err(InterpError::Exception(mut exc)) => {
                    exc.detach_from_arena();
                    Err(InterpError::Exception(exc))
                }
                // A higher-order BIF can park with a
                // continuation snapshot (`lists:filtermap`'s `input`/`out`, etc.).
                // That continuation lives in this `result` error value -- NOT yet on
                // `pending_apply_fun` and so NOT in the rootset -- when the
                // slot-boundary GC below fires. Its snapshot terms share this
                // process's young arena cells (the BIF built them by word-copy), so
                // the GC would reclaim them out from under the un-installed
                // continuation (measured: a filtermap `input` element poisoned at
                // park, before any closure ran). Detach it off-heap here, ahead of
                // the GC, exactly as the normal-return and exception arms do for
                // their escaping terms at the slot boundary.
                Err(InterpError::ApplyFunRequested {
                    execution,
                    resume_ip,
                    mut cont,
                }) => {
                    cont.detach_off_heap();
                    Err(InterpError::ApplyFunRequested {
                        execution,
                        resume_ip,
                        cont,
                    })
                }
                other => other,
            };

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

                let (x_root_extent, y_gc_extent): (usize, usize) = self
                    .pool
                    .get_task_mut(&erl_pid)
                    .map(|task| {
                        let live_hint = task.interp.take_gc_live_hint();
                        // The arena collector roots the full allocated X register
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
                        // not used as the bound with arena collection.
                        //
                        // The snapshot collector keeps the recorded-hint model below.
                        #[cfg(feature = "unsafe-arena")]
                        let effective_hint: Option<u16> = {
                            let _ = live_hint;
                            let _ = slot_yielded;
                            // None => `gc_x_root_extent` falls back to the full bank.
                            None::<u16>
                        };
                        #[cfg(not(feature = "unsafe-arena"))]
                        let effective_hint = live_hint;
                        let x_root_extent =
                            crate::gc_x_root_extent(effective_hint, task.interp.x_regs.len());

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
                        #[cfg_attr(feature = "unsafe-arena", allow(unused_variables))]
                        let extent = task.interp.y_top.max(catch_depth);
                        // The arena collector roots the entire allocated y_stack,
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
                        // Conservatively keeping a latent-but-dead cell alive (a minor
                        // memory over-approximation, like the X-register full-file
                        // scan) is correct against a silent UAF. This pairs with not
                        // truncating y_stack under the arena collector below. The
                        // snapshot collector keeps the original extent.
                        #[cfg(feature = "unsafe-arena")]
                        let extent = task.interp.y_stack.len();
                        let y_gc_extent = extent.min(task.interp.y_stack.len());

                        (x_root_extent, y_gc_extent)
                    })
                    .unwrap_or((0, 0));

                let gc_snapshot: RunningGcSnapshot = self
                    .kernel.with_resident(&erl_pid, |p| RunningGcSnapshot {
                        heap_before_gc: p.heap.young_len(),
                        young_limit: p.heap.young_limit(),
                        binary_vheap_full: p.heap.binary_vheap_full(),
                        old_before_gc: p.heap.old_len(),
                        minor_escalates: p.heap.minor_escalates_to_major(),
                        gc_request: p.flags.gc_request,
                        // Masked by `sensitive` so the `gc_minor/major` trace
                        // events are suppressed for a sensitive process, matching
                        // OTP's collapsed `all_trace_flags`.
                        trace_flags: p.flags.effective_trace_flags(),
                        tracer: p.flags.tracer.clone(),
                        gc_info: p.gc_info_snapshot(),
                    })
                    .unwrap_or_default();

                // Only the safe compatibility collector needs a prediction
                // plan. It snapshots every root into its young Vec before
                // deciding whether that push crossed the limit. The production
                // arena collector decides from physical occupancy and does not
                // count or enumerate a non-collecting slot's roots.
                #[cfg(not(feature = "unsafe-arena"))]
                let predicted_root_plan = plan_running_gc_roots(
                    &self.kernel,
                    &self.pool,
                    &erl_pid,
                    x_root_extent,
                    y_gc_extent,
                );
                #[cfg(not(feature = "unsafe-arena"))]
                let predicted_roots_len = predicted_root_plan.map_or(0, RootCountPlan::capacity);

                // Chain B trace + system_monitor hooks both need state from inside
                // the `proc` borrow but consumed OUTSIDE it (since `emit_gc_event`
                // needs `&mut ProcessTable`, conflicting with `&mut Process`).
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
                    gc_snapshot.heap_before_gc > gc_snapshot.young_limit,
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
                    || gc_snapshot.binary_vheap_full;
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
                if will_gc && let Some(tracer_pid) = &gc_tracer {
                    use dreamvm_bif_erlang::trace::emit_gc_event;
                    // OTP's `wordsize` on a `gc_*_start` event is `need` -- the
                    // words the allocation that triggered this collection asked
                    // for (`erl_gc.c:802`, `:827`), NOT a heap size. DREAM's
                    // `need` is the young-heap capacity request the allocator
                    // recorded; an explicit `erlang:garbage_collect/0,1` or a
                    // pure allocation-pressure trigger has none, so 0 -- the same
                    // value OTP reports for `erts_garbage_collect(p, 0, ...)`.
                    self.kernel.with_resident_ops(|residents| {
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
                        &self.kernel,
                        &self.pool,
                        &erl_pid,
                        x_root_extent,
                        y_gc_extent,
                    )
                } else {
                    predicted_root_plan
                };
                let gc_timing_on = will_gc
                    && (msacc_on
                        || dreamvm_bif_erlang::trace::system_monitor_gc_on(
                            &self.env.vm_registries,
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
                // system_monitor hook state, populated inside the proc borrow and
                // consumed after. `gc_elapsed` is nanosecond-precision so the
                // long_gc threshold comparison works for sub-ms GCs.
                let mut gc_did_run = false;
                let mut gc_elapsed = std::time::Duration::ZERO;
                let mut gc_heap_young: usize = 0;
                let mut gc_heap_old: usize = 0;
                let mut completed_system_gcs = Vec::new();

                // Borrow the interpreter task (`self.pool`) and the process
                // (`self.kernel.table`) at the same time. They are disjoint `Scheduler`
                // fields, so both mutable borrows co-exist. This is what lets the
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
                #[cfg(feature = "unsafe-arena")]
                let collection_owner = will_gc.then(|| {
                    self.kernel
                        .split_task_gc_owner(&erl_pid)
                        .expect("an interpreter task cannot share a native execution owner")
                });
                #[cfg(not(feature = "unsafe-arena"))]
                let collection_owner = Some(
                    self.kernel
                        .split_task_gc_owner(&erl_pid)
                        .expect("an interpreter task cannot share a native execution owner"),
                );
                if let Some(TaskGcOwnerParts {
                    table,
                    table_authorities: collection_authorities,
                    native_owner: collection_native_owner,
                }) = collection_owner
                {
                    #[cfg(feature = "unsafe-arena")]
                    let diagnostic_native_owner =
                        collection_native_owner.for_post_collection_diagnostic();
                    #[cfg(feature = "unsafe-arena")]
                    let diagnostic_authorities = table.gc_root_authorities();
                    let interp_task = self.pool.split_task_gc_roots(&erl_pid);
                    let proc_opt = table.get_mut(&erl_pid);
                    if let (Some(proc), Some(mut task)) = (proc_opt, interp_task) {
                        // Drain an explicit self-GC request or a served system task.
                        //
                        // The process GC request is armed by the self-GC BIFs or the
                        // target-owned system-task path. It causes the
                        // GC to run even when `young_len() == 0` (the normal guard below
                        // would skip an empty young generation). Cleared here before the
                        // collection so a subsequent `garbage_collect/0` in the same slot
                        // can re-arm it.
                        //
                        // OTP equivalent: `garbage_collect_0` calls `erts_garbage_collect_nobump`
                        // synchronously. DREAM defers to the slot boundary because the BIF layer
                        // does not own the register file (the root set). The observable result is
                        // identical: the GC runs before the process executes any more instructions
                        // after the BIF returns.
                        //
                        // OTP source: `bif.c` `garbage_collect_0`.
                        let explicit_gc = proc.take_gc_request();

                        // Run GC if the young generation has any content OR an explicit GC
                        // was requested.  `gc_minor` escalates automatically to `gc_major`
                        // when the escalation criteria are met (counter saturation or old-gen
                        // full).
                        //
                        // `ForceCloseResourceDropHook`
                        // Calls `ResourceRef::close()` on any `Repr::Resource` term the GC
                        // collects, ensuring the wrapped Rust value is dropped deterministically
                        // rather than waiting for the Arc refcount to reach zero.
                        //
                        // system_monitor({long_gc, N}) and msacc timing are armed above
                        // only when this slot is predicted to collect and a consumer is
                        // enabled. Disabled compute slots should not pay a clock read.
                        // Fire minor GC on allocation pressure, not every slot.
                        //
                        // C BEAM collects on heap exhaustion: `test_heap`/`allocate`
                        // trigger a GC only when the young heap lacks room for the
                        // requested words (`erl_gc.c::erts_garbage_collect`, driven from
                        // `beam_common.c`'s `test_heap` need-check). It does NOT collect
                        // after every reduction slot. DREAM previously fired `gc_minor`
                        // at every slot boundary where `young_len() > 0`, effectively
                        // every slot for any allocating process. That churns the
                        // generational promotion path (roots promoted to old every slot,
                        // periodically major-swept to dedup) and burns the GC root-clone
                        // + structural-liveness cost documented in
                        // `docs/perf/status.md` (the list/GC lever).
                        //
                        // Gating on `young_full()` matches BEAM's heap-full model.
                        // In the safe compatibility build, root snapshots accumulate
                        // in the young vector across slots. In the arena build, actual
                        // process allocations accumulate in the young region. GC fires
                        // once the selected storage exceeds `young_limit` (BEAM's
                        // 233-word default). An explicit self/system-task GC still
                        // forces collection regardless of occupancy.
                        //
                        // Safe-build heap-full safety: its young generation is a
                        // grow-on-demand `Vec<Term>` (`young_limit` is a trigger, not a
                        // hard cap), so deferred collection leaves additional snapshots
                        // in the vector until a subsequent boundary collects. Build the
                        // complete root set as in-place-rewritable `&mut Term` slots and
                        // keep collection inside this tight scope so the root-slot borrows of
                        // `proc.mailbox` and `task.interp` release before the max-heap
                        // and capture logic below touches `proc` again.
                        //
                        // Order mirrors the historical x_regs-then-y_stack gathering,
                        // extended with the previously-missing roots: pdict (key + value
                        // slots), caught_stacktrace (OTP `c_p->ftrace`), and the on-heap
                        // mailbox. `proc` is split-borrowed: `proc.mailbox` feeds the
                        // root slots while `proc.heap` is allocated into and collected;
                        // they are distinct fields, so the borrow checker permits both.
                        #[cfg_attr(not(feature = "unsafe-arena"), allow(unused_labels))]
                        let should_gc = 'gc_scope: {
                            // Under unsafe-arena (the default), the young gen is
                            // filled by actual heap allocations during the slot,
                            // NOT by root snapshots (the root push is cfg-gated
                            // out). So `young_full()` can be checked before the
                            // expensive rootset construction. For fixnum-heavy
                            // compute workloads (fib, mutual) where no heap
                            // allocation happens, this skips the rootset entirely.
                            #[cfg(feature = "unsafe-arena")]
                            if !should_collect_at_boundary(
                                proc.heap.young_full(),
                                allocation_pressure,
                                explicit_gc.is_some(),
                                heap_capacity_request.is_some(),
                                proc.heap.binary_vheap_full(),
                            ) {
                                break 'gc_scope false;
                            }
                            let current_stack_words = task.interp.stack_words;
                            // The arena reaches this point only on a collecting
                            // slot. Declare every exact typed segment now, after the
                            // physical gate, so the single mutable enumeration can
                            // reserve once and verify its contract before moving.
                            #[cfg(feature = "unsafe-arena")]
                            let root_plan = RootCountPlan::running(
                                proc,
                                task.interp,
                                x_root_extent,
                                y_gc_extent,
                            );
                            #[cfg(not(feature = "unsafe-arena"))]
                            let root_plan = collection_root_plan
                                .expect("a resident process and task have a GC root plan");
                            let (proc_heap, scope) = RootScope::split_running(
                                proc,
                                &mut task,
                                collection_native_owner,
                                x_root_extent,
                                y_gc_extent,
                                collection_authorities,
                            );
                            let mut inventory = RootInventory::collect(scope, root_plan)
                                .expect("the immutable GC root plan must match enumeration");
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
                                    self.gc_root_observation.record_collection(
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
                                self.env.vm_registries.gc_accounting.record(&stats);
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
                            should_gc
                        };
                        if let Some(start) = gc_start {
                            gc_elapsed = start.elapsed();
                        }
                        gc_did_run = should_gc;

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
                            self.env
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

                        // After GC, the optional missed-root diagnostic scans every
                        // term-bearing process field for a cons
                        // pointing into the just-freed region. The rootset verifier only
                        // checks the slots IT rooted, so a field omitted from the rootset
                        // is invisible to it. This scan checks the full field set and
                        // names the omitted root. Gated behind the poison env.
                        #[cfg(feature = "unsafe-arena")]
                        if should_gc && dreamvm_term::leak_poison_enabled() {
                            let self_id = ((erl_pid.id() as u64) << 32) | erl_pid.serial() as u64;
                            let diagnostic_x_extent = task.interp.x_regs.len();
                            let diagnostic_y_extent = task.interp.y_stack.len();
                            let (_, scope) = RootScope::split_running(
                                proc,
                                &mut task,
                                diagnostic_native_owner,
                                diagnostic_x_extent,
                                diagnostic_y_extent,
                                diagnostic_authorities,
                            );
                            RootInventory::diagnose(scope, |category, ordinal, term| {
                                if let Some((owner, freed, addr)) = term.first_foreign_cons(self_id)
                                {
                                    eprintln!(
                                        "C9 MISSED-ROOT: pid {erl_pid:?} field `{}[{ordinal}]` holds \
                                     cons {addr:#x} owner={owner:#x} freed={freed} AFTER its own \
                                     GC; this field was omitted from the GC rootset",
                                        category.name(),
                                    );
                                }
                            });
                            // Scan the OLD region directly: a survivor cell whose interior
                            // the trace failed to rewrite (incl. a boxed interior the
                            // cons-only verifier misses) even if unreachable from a root.
                            if let Some((o, freed, addr)) = proc.heap.scan_old_for_foreign(self_id)
                            {
                                eprintln!(
                                    "C9 MISSED-ROOT: pid {erl_pid:?} OLD-region survivor cell has interior \
                             cons {addr:#x} owner={o:#x} freed={freed} AFTER its own GC -- a \
                             missed interior rewrite (boxed interior the cons-only verifier skips)"
                                );
                            }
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
                                        max_heap_size_do_kill(proc, limit, &self.env.atom_table);
                                }
                            }
                        }

                        // Capture heap sizes for the system_monitor GC hooks below.
                        // Must happen inside this `proc` borrow before the borrow ends.
                        gc_heap_young = proc.heap.young_len();
                        gc_heap_old = proc.heap.old_len();
                        if did_gc_cell.get() {
                            completed_system_gcs = proc.drain_pending_system_gc();
                        }
                    }
                }

                // A successful system-GC notification is causally after the
                // collection and its accounting update. `deliver_send` handles
                // both resident and sibling-owned requesters.
                for request in completed_system_gcs {
                    let reply = Term::tuple(vec![
                        Term::atom(
                            erly_symbols::Atom::from_utf8(b"garbage_collect").expect("static atom"),
                        ),
                        request.request_id.into_term(),
                        Term::atom(erly_symbols::Atom::from_utf8(b"true").expect("static atom")),
                    ]);
                    let _ = self.kernel.with_resident_ops(|residents| residents.deliver_send(
                        &erl_pid,
                        &Term::pid(request.requester),
                        &reply,
                        true,
                    ));
                }

                // system_monitor GC hooks (sm-1: large_heap, sm-2: long_gc).
                //
                // Executed OUTSIDE the `proc` borrow so `self.kernel.table` is available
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
                    && dreamvm_bif_erlang::trace::system_monitor_gc_on(&self.env.vm_registries)
                {
                    let snap = dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(
                        &self.env.vm_registries,
                    );
                    // Call emit if a monitor pid is configured, regardless of
                    // threshold values: the threshold checks inside determine
                    // whether each individual message fires.  A threshold of 0
                    // means "fire on any measurable event", so we always call in
                    // and let the inner checks decide.
                    if let Some(ref mon_pid) = snap.pid {
                        let mon_pid_clone = mon_pid.clone();
                        mon_pid_clone
                            .local_parts(self.kernel.state().identity_domain())
                            .expect("system monitor target must belong to this VM");
                        emit_gc_monitor_messages(
                            &mut self.kernel,
                            &erl_pid,
                            &self.env.atom_table,
                            &snap,
                            gc_heap_young,
                            gc_heap_old,
                            gc_elapsed,
                        );
                        // Wake the monitor process if it is parked on receive.
                        if self
                            .kernel.with_resident(&mon_pid_clone, |p| p.wake_eligible())
                            .unwrap_or(false)
                        {
                            self.kernel.with_rescheduled_resident_mut(&mon_pid_clone, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                            self.pool.wake(mon_pid_clone);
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
                if did_gc_cell.get()
                    && let Some(tracer_pid) = &gc_tracer
                {
                    use dreamvm_bif_erlang::trace::emit_gc_event;
                    let after = self
                        .kernel.with_resident(&erl_pid, |p| p.gc_info_snapshot())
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
                    self.kernel.with_resident_ops(|residents| {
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
                if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                    task.interp.y_stack.truncate(y_gc_extent);
                }

                // msacc: the GC sweep span (`gc_elapsed`, the `gc_minor`/`gc_major`
                // pass bracketed by `gc_start`/`gc_start.elapsed()` above) is the
                // `gc` state. Only charged when a collection actually ran this slot.
                // Recorded inside this block while `gc_did_run` / `gc_elapsed` are
                // in scope.
                if msacc_on && gc_did_run {
                    self.msacc_acc.record(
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

            // Drain spawn intents: create Tasks for all newly-spawned processes.
            self.drain_spawn_intents();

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
            // The exit cascade (ProcessTable::exit_process) pushes DOWN signals to
            // monitors and EXIT signals to linked processes, so observers receive
            // the correct reason rather than never receiving anything.
            if max_heap_killed {
                let killed_atom = Term::atom_indexed(
                    self.env
                        .atom_table
                        .intern("killed")
                        .expect("atom table cap"),
                );
                self.pool.remove_task(&erl_pid);
                self.close_owned_ports_with_reason(&erl_pid, &killed_atom);
                self.cleanup_owned_ets_tables(&erl_pid);
                self.cleanup_owned_resources(&erl_pid);
                let node_down =
                    self.apply_application_controller_exit_policy(&erl_pid, &killed_atom);
                self.emit_exit_trace(&erl_pid, killed_atom.clone());
                self.kernel
                    .exit_process(&erl_pid, ExitReason::Abnormal(killed_atom.clone()));
                if let Some(reason) = node_down {
                    return RunResult::NodeTerminated(reason);
                }
                return RunResult::Exited(
                    erl_pid,
                    ExitReason::Abnormal(killed_atom),
                    Term::from(0i64),
                );
            }

            let mut same_process_continue = false;
            let slot_result = match result {
                Ok(return_value) => {
                    // Process returned normally. Capture X[0] before removing the
                    // task so callers (e.g. `Vm::run_scheduled`) can read the result.
                    // The return value escapes the dying process, but its
                    // cons cells are arena-resident in the heap `exit_process` drops
                    // below, so detach it into the off-heap form first.
                    #[cfg(feature = "unsafe-arena")]
                    let return_value = return_value.copy_into(&mut dreamvm_term::Arena::off_heap());
                    // KA-3 get_until trampoline: if this is a transient file-device
                    // applier, its return value IS the apply result (`{stop, R, Buf}`
                    // or a continuation). Deliver it to the device before the heap
                    // dies. A no-op for every other process.
                    self.route_transient_apply_result(&erl_pid, return_value.clone());
                    self.pool.remove_task(&erl_pid);
                    // Post-mortem #4: close ports owned by this process.
                    // OTP: `erts_do_exit_process` -> `erts_port_release` for each
                    // owned port. We close before `exit_process` so the port resources
                    // are freed before monitors/links see the death signal.
                    self.close_owned_ports(&erl_pid);
                    self.cleanup_owned_ets_tables(&erl_pid);
                    self.cleanup_owned_resources(&erl_pid);
                    // A master exiting `normal` only takes the node down for a
                    // `permanent` app; check before exit_process consumes the pid.
                    let normal_atom = Term::atom_indexed(
                        self.env
                            .atom_table
                            .intern("normal")
                            .expect("atom table cap"),
                    );
                    let node_down =
                        self.apply_application_controller_exit_policy(&erl_pid, &normal_atom);
                    self.emit_exit_trace(&erl_pid, normal_atom.clone());
                    self.kernel.exit_process(&erl_pid, ExitReason::Normal);
                    if let Some(reason) = node_down {
                        return RunResult::NodeTerminated(reason);
                    }
                    RunResult::Exited(erl_pid, ExitReason::Normal, return_value)
                }
                Err(InterpError::WaitingForMessage { resume_ip }) => {
                    // Process blocked on receive. Park it: leave it in the task map
                    // but do not re-enqueue it. The process will be woken when a
                    // message arrives (via a future send that generates a wakeup).
                    if let Some(proc) = self.kernel.table.get_mut_by_local_key(&current_pid_key) {
                        proc.status = ProcessStatus::Waiting;
                    }
                    // Store the resume IP so the process resumes at the correct point.
                    if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                        task.interp.ip = resume_ip;
                    }
                    self.pool.park(&erl_pid);
                    // Delivery-arrived-while-running race (OTP
                    // `erts_proc_notify_new_sig`): a message or signal can land
                    // after this process's last receive scan but before the slot
                    // commits its park. Re-check after parking so the process
                    // cannot sleep over inbox work that is already present.
                    if self.unpark_if_pending_inbox(&erl_pid) {
                        return RunResult::Yielded(erl_pid);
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
                    if let Some(proc) = self.kernel.table.get_mut_by_local_key(&current_pid_key) {
                        proc.status = ProcessStatus::Waiting;
                    }
                    if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                        task.interp.ip = resume_ip;
                    }
                    let deadline = dreamvm_timer::now_ms().saturating_add(timeout_ms);
                    self.kernel
                        .arm_receive_timer(&erl_pid, deadline, timeout_ip);
                    self.pool.park(&erl_pid);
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
                    self.schedule_timer_wake(timeout_ms);
                    // Same delivery-arrived-while-running race as the
                    // `WaitingForMessage` arm. The armed receive timer stays live:
                    // `RemoveMessage` cancels it on a match, or it fires normally
                    // when the pending inbox entry does not satisfy the receive.
                    if self.unpark_if_pending_inbox(&erl_pid) {
                        return RunResult::Yielded(erl_pid);
                    }
                    RunResult::Waiting(erl_pid)
                }
                Err(InterpError::Yielded { resume_ip }) => {
                    // A.3: the process exhausted its reduction budget (or called
                    // `erlang:yield/0`) at a reduction boundary. Unlike a receive,
                    // it stays `Runnable`: re-enqueue it at the tail of its priority
                    // class so every other runnable process at that priority runs
                    // before it resumes. This is what prevents a tight loop in one
                    // process from starving another runnable process.
                    //
                    // `fcalls` is reset to `SLOT_BUDGET` at the top of the next
                    // `run_one` slot that dequeues this PID, so the budget is fresh
                    // on resume.
                    //
                    // OTP: `erts_schedule` re-adds the process to its run queue when
                    // `fcalls` goes non-positive (`erl_process.c`).
                    let mut entry_cache_current = false;
                    if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                        task.interp.ip = resume_ip;
                        if let Some(proc) = self.kernel.table.get_by_local_key(&current_pid_key) {
                            task.priority = Priority::from_process_priority(proc.flags.priority);
                            entry_cache_current = Self::entry_cache_matches_process(task, proc);
                        }
                    }
                    same_process_continue = allow_same_process_continuation
                        && self.can_fast_resume_inline(continuation_slots);
                    if same_process_continue {
                        same_process_continue = entry_cache_current;
                    }
                    if !same_process_continue {
                        if let Some(proc) = self.kernel.table.get_mut_by_local_key(&current_pid_key)
                        {
                            proc.status = ProcessStatus::Runnable;
                        }
                        self.pool.reenqueue(erl_pid.clone());
                    }
                    RunResult::Yielded(erl_pid)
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
                    self.finish_pending_fiber_bootstrap(&erl_pid);
                    self.kernel.install_pending_trap(&erl_pid, future.0);
                    if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                        task.interp.ip = resume_ip;
                    }
                    self.pool.park(&erl_pid);
                    RunResult::Waiting(erl_pid)
                }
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
                        deadline.and_then(|d| self.kernel.arm_await_timeout(&erl_pid, d));
                    self.kernel.with_rescheduled_resident_mut(&erl_pid, |proc| {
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
                    if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                        task.interp.ip = resume_ip;
                    }
                    self.pool.reenqueue(erl_pid.clone());
                    RunResult::Yielded(erl_pid)
                }
                Err(InterpError::MailboxAwaitContinue) => {
                    // Slot-entry resolution found no match and no timeout
                    // (a spurious arrival wake). The `mailbox_await` state stays
                    // installed; re-park `TrapWaiting` WITHOUT re-arming the timer.
                    // The shipped `wake_eligible` sites (mailbox / signal / monitor
                    // / link / `AwaitTimeout` fire) wake it again on the next event.
                    self.kernel.with_rescheduled_resident_mut(&erl_pid, |proc| {
                        proc.status = ProcessStatus::TrapWaiting;
                    });
                    self.pool.park(&erl_pid);
                    RunResult::Waiting(erl_pid)
                }
                Err(InterpError::Hibernate { continuation }) => {
                    // Both hibernate forms use one scheduler operation. The typed
                    // continuation makes the lifecycle difference executable:
                    // hibernate/0 retains the caller and implies one live `ok` X
                    // register; hibernate/3 has already discarded the complete
                    // caller and carries the target MFA arity.
                    self.hibernate_park(&erl_pid, continuation)
                }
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
                            pid = self.fmt_pid(&erl_pid).as_str(),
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
                                self.env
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
                    let caller_took_the_exception = self.route_transient_apply_exception(
                        &erl_pid,
                        exc.class,
                        exc.value.clone(),
                        stacktrace,
                        reason_term.clone(),
                    );
                    self.pool.remove_task(&erl_pid);
                    // Post-mortem #4: close ports owned by this process.
                    self.close_owned_ports_with_reason(&erl_pid, &reason_term);
                    self.cleanup_owned_ets_tables(&erl_pid);
                    self.cleanup_owned_resources(&erl_pid);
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
                            self.apply_application_controller_exit_policy(&erl_pid, &reason_term);
                        self.emit_exit_trace(&erl_pid, reason_term.clone());
                        self.kernel.exit_process(&erl_pid, ExitReason::Normal);
                        if let Some(reason) = node_down {
                            return RunResult::NodeTerminated(reason);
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
                        if !caller_took_the_exception
                            && (exc.class == ExceptionClass::Error || promoted_to_error)
                        {
                            self.emit_uncaught_error_report(&erl_pid, &reason_term);
                        }
                        // An abnormal master exit takes the node down for
                        // permanent/transient apps (the start-type policy).
                        let node_down =
                            self.apply_application_controller_exit_policy(&erl_pid, &reason_term);
                        self.emit_exit_trace(&erl_pid, reason_term.clone());
                        self.kernel
                            .exit_process(&erl_pid, ExitReason::Abnormal(reason_term));
                        if let Some(reason) = node_down {
                            return RunResult::NodeTerminated(reason);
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
                    if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                        task.interp.ip = resume_ip;
                    }
                    let request = if self.env.boot_mode.get() == BootMode::Embedded {
                        // Embedded: skip disk search, arm undef immediately.
                        AutoloadRequest::Failed(AutoloadFailure::Failed("embedded".to_string()))
                    } else {
                        self.request_module_autoload(&module, &erl_pid)
                    };
                    match request {
                        AutoloadRequest::Ready => {
                            dreamvm_interp::trace_autoload_exit(module.atom().as_str(), "ok");
                            if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                                task.interp.failed_autoload = None;
                            }
                            self.kernel.with_rescheduled_resident_mut(&erl_pid, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                            self.pool.reenqueue(erl_pid.clone());
                            RunResult::Yielded(erl_pid)
                        }
                        AutoloadRequest::Failed(completion) => {
                            if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                                match completion {
                                    AutoloadFailure::Failed(detail) => {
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
                                        task.interp.failed_autoload = Some(module.clone());
                                    }
                                }
                            }
                            self.kernel.with_rescheduled_resident_mut(&erl_pid, |proc| {
                                proc.status = ProcessStatus::Runnable;
                            });
                            self.pool.reenqueue(erl_pid.clone());
                            RunResult::Yielded(erl_pid)
                        }
                        AutoloadRequest::Parked => {
                            self.kernel.with_rescheduled_resident_mut(&erl_pid, |proc| {
                                proc.status = ProcessStatus::Waiting;
                            });
                            self.pool.park(&erl_pid);
                            RunResult::Waiting(erl_pid)
                        }
                    }
                }
                Err(InterpError::ApplyFunRequested {
                    execution,
                    resume_ip,
                    cont,
                }) => {
                    // #54 chunks 4-5, #135: a higher-order BIF returned
                    // `NativeOutcome::ApplyFunCall { cont, execution }`.
                    //
                    // `setup_closure_entry` already set up the callback on the
                    // interpreter (sentinel on call_stack plus either a
                    // bytecode entry IP or a pending native registry handle).
                    // Push the continuation onto the interpreter's LIFO stack
                    // so the next slot runs the callback through normal
                    // dispatch. Nested HO BIF calls push additional entries;
                    // each sentinel pop removes the innermost one.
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
                        self.kernel.with_resident(&erl_pid, |p| p.pending_trap.is_none())
                            .unwrap_or(true),
                        "ApplyFunRequested with pending_trap already set -- Q5 invariant violated"
                    );
                    // The continuation's held terms were already detached
                    // off-heap at the top of `run_one` (the
                    // `ApplyFunRequested` arm of the pre-GC escape detach), so
                    // no collection can relocate or reclaim them out from
                    // under the parked HO BIF.
                    self.kernel.with_rescheduled_resident_mut(&erl_pid, |proc| {
                        // The closure hasn't run yet -- it will run on the next slot.
                        proc.status = ProcessStatus::Runnable;
                    });
                    // Point the interpreter at the closure entry and install the
                    // sole continuation owner in `pending_apply_fun` so that
                    // handle_sentinel_with_pending_apply_fun can find it during the
                    // next slot.
                    if let Some(task) = self.pool.get_task_mut(&erl_pid) {
                        if let dreamvm_error::ApplyFunExecution::Bytecode { entry_ip } = execution {
                            task.interp.ip = entry_ip;
                        }
                        task.interp.pending_apply_fun.push(PendingApplyFun {
                            continuation: *cont,
                            execution,
                            resume_ip,
                        });
                    }
                    self.pool.reenqueue(erl_pid.clone());
                    RunResult::Yielded(erl_pid)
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
                    // released, but the process table removal is done via
                    // `remove_process_halted` which skips signal propagation.
                    self.pool.remove_task(&erl_pid);
                    self.close_owned_ports(&erl_pid);
                    self.cleanup_owned_ets_tables(&erl_pid);
                    self.cleanup_owned_resources(&erl_pid);
                    self.kernel.remove_process_halted(&erl_pid);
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
                    if let Some(drain) = self.io.halt_drain.take() {
                        return RunResult::HaltRequested(drain.code);
                    }
                    RunResult::Exited(erl_pid, ExitReason::Normal, Term::nil())
                }
                Err(other_err) => {
                    // Interpreter fault (framework invariant violation).
                    // Fail fast per docs/stewardship/resilience.md.
                    let (ip, dispatch_module, entry_module, y_stack_len, instr_desc, call_depth) =
                        if let Some(task) = self.pool.get_task(&erl_pid) {
                            let dm = task
                                .interp
                                .dispatch_module
                                .as_ref()
                                .map(|m| m.name.atom().as_str().to_string());
                            let em = task
                                .interp
                                .module
                                .as_ref()
                                .map(|m| m.name.atom().as_str().to_string());
                            let active = task
                                .interp
                                .dispatch_module
                                .as_ref()
                                .or(task.interp.module.as_ref());
                            let instr = active
                                .and_then(|m| m.instructions.get(task.interp.ip))
                                .map(|i| format!("{:?}", i))
                                .unwrap_or_else(|| "<no-instr>".into());
                            (
                                task.interp.ip,
                                dm,
                                em,
                                task.interp.y_top,
                                instr,
                                task.interp.call_stack.len(),
                            )
                        } else {
                            (0, None, None, 0, "<no-task>".into(), 0)
                        };
                    panic!(
                        "interpreter fault in process {:?} at ip={ip} dispatch_module={:?} entry_module={:?} y_stack_len={y_stack_len} call_depth={call_depth} instr={instr_desc}: {:?}",
                        erl_pid, dispatch_module, entry_module, other_err
                    );
                }
            };
            self.finish_autoload_hook(&slot_result);
            self.finish_code_operation_hook(&slot_result);
            if same_process_continue && let RunResult::Yielded(pid) = &slot_result {
                continuation_pid = Some(pid.clone());
                continuation_slots = continuation_slots.saturating_add(1);
                continue;
            }

            // Switch to the receiver when a slot parked its process on `receive`
            // and woke EXACTLY ONE other process -- with that receiver now the
            // sole runnable process on this worker -- runs the receiver next
            // INLINE, skipping the park/enqueue/dequeue round-trip and the full
            // pre-dispatch drain. This is the ping-pong / gen_server / ring
            // token-hop steady state (A waits, B runs, B waits, A runs, ...).
            //
            // The fairness bound is identical to the same-process continuation:
            // the shared `can_fast_resume_inline` gate (quiet world -- no armed
            // timer, no staged signal wake, empty cross-scheduler inbox -- within
            // the burst cap), re-evaluated here on every hop. A `receive ... after`
            // park arms a timer, so the caller's own timeout leaves a timer on the
            // wheel and the gate declines -- switch-to-receiver serves the
            // timer-free message rows (ring, raw send/receive); the timer-armed
            // gen_server:call caller falls to the normal path.
            if allow_same_process_continuation
                && matches!(slot_result, RunResult::Waiting(_))
                && woken_count == 1
                && !signal_woke_any
                && self.pool.runnable_count() == 1
                && self.fast_resume_world_quiet(continuation_slots)
                && let Some(receiver) = self.pool.dequeue()
            {
                #[cfg(feature = "test-observability")]
                self.work_observation.record_run_queue_dequeue();
                // `runnable_count() == 1` with exactly one message-wake this slot
                // means the sole runnable process IS the freshly-woken receiver
                // (a residual or spawned child would push the count past 1), so
                // the `dequeue` above pulls it off the run queue -- both making
                // the world-quiet gate applicable (the receiver on the queue
                // would make `has_runnable` true) and ensuring the continuation
                // slot is the receiver's sole dispatch (never a double-run). The
                // guardrails were already checked via `fast_resume_world_quiet`
                // ABOVE, so a workload whose switch always declines (a
                // timer-armed gen_server:call caller) never reaches this dequeue.
                //
                // The continuation-slot path skips the normal slot-entry cache
                // sync and the Runnable->Running flip, so require the receiver's
                // caches to already match its process flags (the same guard the
                // same-process path uses) and set it Running here before
                // re-entering.
                let local = receiver
                    .local_parts(self.kernel.state().identity_domain())
                    .is_some();
                let cache_current = match self.pool.get_task(&receiver) {
                    Some(task) if local => self
                        .kernel
                        .with_resident(&receiver, |proc| {
                            Self::entry_cache_matches_process(task, proc)
                        })
                        .unwrap_or(false),
                    _ => false,
                };
                if cache_current {
                    self.kernel.with_rescheduled_resident_mut(&receiver, |proc| {
                        proc.status = ProcessStatus::Running;
                    });
                    continuation_pid = Some(receiver);
                    continuation_slots = continuation_slots.saturating_add(1);
                    continue;
                }
                // Cache stale (the receiver was traced / had pending introspect
                // since its last normal slot): restore it and take the normal
                // return (a full slot re-syncs its caches).
                self.pool.reenqueue(receiver);
            }
            return slot_result;
        }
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
        let Some(deadline) = self.kernel.state_mut().next_timer_deadline() else {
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

    /// The shared `erlang:hibernate/{0,3}` scheduler step: OTP's
    /// `erts_hibernate` (`beam_common.c:1568`).
    ///
    /// The interpreter has already prepared the resume context (for
    /// `hibernate/3`: stack discarded, `x_regs` = the MFA args, `resume_ip` =
    /// the MFA entry; for `hibernate/0`: stack intact, `x_regs[0]` = `ok`,
    /// `resume_ip` = the instruction after the call). The heap lives on the
    /// `Process`, so the shrink happens here, and it happens the same way for
    /// both spellings -- `i_hibernate` (`emu/trace_instrs.tab:123`) calls the
    /// very same `erts_hibernate`.
    ///
    /// Two OTP behaviours matter here:
    ///
    /// - **The non-empty-mailbox guard.** `erts_hibernate` runs the shrink only
    ///   `if (!erts_proc_sig_fetch(c_p))`; with anything already queued it
    ///   leaves `ERTS_PSFLG_ACTIVE` set, so the process is rescheduled at once
    ///   and runs its continuation. Parking unconditionally would wedge the
    ///   process: the message was already delivered, so no later wake-on-send
    ///   would arrive.
    /// - **The full sweep roots live state, not a value copy.** OTP roots
    ///   `p->arg_reg[0..arity]` plus the whole rootset that
    ///   `garbage_collect_hibernate` walks (stack, dictionary, message queue --
    ///   `erl_gc.c:973`). The typed continuation carries no term copy. The
    ///   collector instead receives the mutable `x_regs`, `y_stack`, and other
    ///   slots that will actually resume, so a copying collection rewrites the
    ///   live state rather than an abandoned duplicate.
    ///
    /// The continuation derives the live X extent: the replacement MFA arity
    /// for `hibernate/3`, or one `ok` result for `hibernate/0`. There is no
    /// independent count that can disagree with the lifecycle. OTP's hibernate
    /// roots exactly `p->arg_reg[0..p->arity]`; every X register above that is
    /// dead by the BEAM calling convention because live values were spilled to
    /// Y. DREAM's X bank is a fixed array that the GC otherwise roots whole, so
    /// hibernate clears the tail explicitly. Otherwise a stale large term in
    /// `x5` would survive the full sweep whose purpose is to release it.
    ///
    /// Returns the [`RunResult`] for the slot: `Yielded` when the guard applies
    /// (runnable, re-enqueued), `Waiting` when the process parked.
    fn hibernate_park(
        &mut self,
        erl_pid: &DreamPid,
        continuation: HibernateContinuation,
    ) -> RunResult {
        erl_pid
            .local_parts(self.kernel.state().identity_domain())
            .expect("hibernate target must belong to this VM");
        let resume_ip = continuation.resume_ip();
        let live_x = continuation.live_x();
        // The resume point is where the process re-enters either way.
        if let Some(task) = self.pool.get_task_mut(erl_pid) {
            task.interp.assert_hibernate_handoff(continuation);
            assert!(
                live_x <= task.interp.x_regs.len(),
                "hibernate live X-register prefix exceeds the allocated bank"
            );
            task.interp.ip = resume_ip;
            // Retire the logically dead X tail before the pending-work guard.
            // The immediate-runnable branch skips the hibernate sweep, but its
            // next ordinary collection still roots the full register bank.
            for x in task.interp.x_regs.iter_mut().skip(live_x) {
                *x = Term::nil();
            }
        }

        // OTP's `if (!erts_proc_sig_fetch(c_p))` guard: a fetch folds pending
        // signals into the message queue, so "already has something to see" is
        // queued messages OR pending signals.
        let has_work = self
            .kernel.with_resident(erl_pid, |p| !p.inbox.message_is_empty() || p.has_pending_signals())
            .unwrap_or(false);
        if has_work {
            self.kernel.with_rescheduled_resident_mut(erl_pid, |proc| {
                proc.status = ProcessStatus::Runnable;
            });
            self.sync_task_priority(erl_pid);
            self.pool.reenqueue(erl_pid.clone());
            return RunResult::Yielded(erl_pid.clone());
        }

        {
            let TaskGcOwnerParts {
                table,
                table_authorities,
                native_owner,
            } = self
                .kernel
                .split_task_gc_owner(erl_pid)
                .expect("an interpreter task cannot share a native execution owner");
            let proc = table.get_mut(erl_pid);
            let task = self.pool.split_task_gc_roots(erl_pid);
            if let (Some(proc), Some(mut task)) = (proc, task) {
                let hook = ForceCloseResourceDropHook;
                // The hibernate full sweep charges reductions. OTP
                // `erts_garbage_collect_hibernate` (`erl_gc.c:1098-1102`) calls
                // `BUMP_REDS(p, gc_cost(final_size, final_size))`;
                // `hibernate_reduction_cost` reproduces that over `total_kept`.
                let root_plan = RootCountPlan::hibernate(proc, task.interp, continuation);
                let stats = {
                    let (heap, scope) = RootScope::split_hibernate(
                        proc,
                        &mut task,
                        native_owner,
                        continuation,
                        table_authorities,
                    );
                    let mut inventory = RootInventory::collect(scope, root_plan)
                        .expect("the immutable hibernate root plan must match enumeration");
                    heap.hibernate_roots(inventory.rootset_mut(), Some(&hook))
                };
                self.env.vm_registries.gc_accounting.record(&stats);
                let hib_reds = stats.hibernate_reduction_cost();
                if hib_reds > 0 {
                    let scaled = (hib_reds as u64)
                        .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR as u64)
                        / LatencyPolicy::COST_MULTIPLIER_DENOMINATOR as u64;
                    proc.reductions = proc.reductions.saturating_add(scaled);
                    self.env
                        .vm_registries
                        .runtime_metrics
                        .add_reductions(scaled);
                }
                // Parked as `Waiting`, not a distinct `Hibernated` status: OTP
                // exposes no separate hibernated status to Erlang
                // (`process_info(Pid, status)` answers `waiting`), and reusing
                // `Waiting` reuses the message/signal wake machinery verbatim.
                proc.status = ProcessStatus::Waiting;
            }
        }

        self.pool.park(erl_pid);
        // Delivery-arrived-while-running race, exactly as the
        // `WaitingForMessage` arm handles it: inbox work can land during the
        // tail of this slot, after the guard above read an empty queue.
        if self.unpark_if_pending_inbox(erl_pid) {
            return RunResult::Yielded(erl_pid.clone());
        }
        RunResult::Waiting(erl_pid.clone())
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
    /// no notify) still exits the park and re-checks the pool for liveness.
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
    /// Loops over scheduler slots until `Drained` is returned: the pool is
    /// empty and no more processes can run. `Exited` and `Exception` results
    /// are consumed internally. A process that exits or raises is removed from
    /// the pool by the slot runner; this method keeps driving the remaining
    /// processes until the pool is fully empty.
    ///
    /// When the run queue empties but a `receive ... after` / `start_timer`
    /// timer is still pending, the loop parks on the nearest deadline
    /// (`park_until_next_timer`) instead of returning, so an otherwise-idle
    /// node still fires its timers.
    ///
    /// The drive loop may coalesce same-process continuation slots when no
    /// boundary work is pending. Use `run_one()` directly when you need to
    /// observe individual process exits or exceptions before the pool drains.
    pub fn run(&mut self) -> RunResult {
        let _vm_global_guard = self.install_vm_globals();
        // Once node-down is determined, keep draining already-runnable work
        // before surfacing the first termination reason.
        let mut node_termination: Option<Term> = None;
        loop {
            match self.run_one_with_same_process_continuation(true) {
                RunResult::Drained => {
                    // Run queue empty: park on the next timer if one is pending,
                    // otherwise the system is genuinely idle.
                    if node_termination.is_none() && self.park_until_next_timer() {
                        continue;
                    }
                    // Port/socket idle-poll gap fix: even with no pending timer,
                    // alive waiting processes may unblock on async I/O that has
                    // not yet arrived in the channel. If the pool still has tasks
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
                    if node_termination.is_none() && !self.pool.is_empty() {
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
                // Both terminal-for-this-process states: keep driving
                // until the pool is fully drained.
                RunResult::Exited(_, _, _) | RunResult::Exception(_, _) => continue,
                // Process is parked on receive; keep driving the pool's
                // other runnable processes until they finish too. The
                // parked process is woken when its mailbox receives a
                // matching message (via ProcessTable::send + Pool::wake).
                RunResult::Waiting(_) => continue,
                // A permanent/transient app's master died and the
                // start-type policy takes the node down. Record the reason and
                // keep draining so the controller teardown sweep runs; surface
                // it once the pool empties.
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
    pub fn run_entry(&mut self, entry_pid: &DreamPid) -> Result<Term, InterpError> {
        let _vm_global_guard = self.install_vm_globals();
        // A node-down verdict enqueues `exit(Master, shutdown)` to the remaining
        // masters. Keep draining so the teardown trees run, then
        // surface the termination once the pool empties. The first reason wins.
        let mut node_termination: Option<Term> = None;
        loop {
            match self.run_one_with_same_process_continuation(true) {
                RunResult::Drained => {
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
                    if node_termination.is_none() && !self.pool.is_empty() {
                        self.park_for_io(10);
                        continue;
                    }
                    // Node went down: surface it as an exit-class exception
                    // carrying the `{application_terminated, App, Reason}` term.
                    if let Some(reason) = node_termination {
                        return Err(InterpError::Exception(dreamvm_error::Exception::exit(
                            reason,
                        )));
                    }
                    // The run queue and the timer wheel both drained without the
                    // entry ever exiting: a scheduler invariant violation. Fail
                    // fast.
                    return Err(InterpError::UnsupportedInstruction {
                        opcode: 0,
                        name: "scheduler_drain_without_entry_exit",
                    });
                }
                RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry_pid => {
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
                // The node went down (a permanent/transient
                // app's master died). Record the reason and keep draining so the
                // controller teardown sweep runs (every remaining app gets its
                // orderly `terminate/1`); surface it as an exit-class exception
                // once the pool empties.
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
                    return Err(InterpError::Exception(dreamvm_error::Exception::exit(
                        dreamvm_term::Term::int(code as i64),
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod emulator_logger_tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;

    #[test]
    fn live_pid_logger_does_not_intern_fallback_name_at_atom_cap() {
        let mut scheduler = Scheduler::new(AtomTable::new(1_024), BifTable::new());
        assert!(
            scheduler.atom_table().existing("logger").is_none(),
            "the bare scheduler fixture set must not pre-admit the fallback name"
        );
        let logger = scheduler.process_table_mut().spawn(SpawnOpts::default());
        let dying = scheduler.process_table_mut().spawn(SpawnOpts::default());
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
        scheduler.emit_uncaught_error_report(
            &dying,
            &Term::atom(erly_symbols::Atom::from_utf8(b"boom").expect("static atom")),
        );

        assert_eq!(
            scheduler
                .process_table()
                .get(&logger)
                .expect("live logger remains resident")
                .inbox
                .peek_all()
                .len(),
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
mod hibernate_lifecycle_tests {
    #[cfg(feature = "unsafe-arena")]
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    #[cfg(feature = "unsafe-arena")]
    use dreamvm_error::{ApplyFunContinuation, ApplyFunExecution};
    use dreamvm_interp::HibernateContinuation;
    use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets};
    #[cfg(feature = "unsafe-arena")]
    use dreamvm_process::PendingApplyFun;
    use dreamvm_process::{MsgToken, SpawnOpts};
    use dreamvm_term::Term;

    use super::*;

    fn parked_process(scheduler: &mut Scheduler) -> DreamPid {
        let name = scheduler
            .atom_table()
            .intern("hibernate_root_test")
            .unwrap();
        let function = scheduler.atom_table().intern("run").unwrap();
        let mut labels = LabelOffsets::new();
        labels.insert(Label(1), 0);
        let module = DreamModule::with_defaults(
            name,
            vec![FunctionIr {
                name: function.clone(),
                arity: 0,
                entry: Label(1),
            }],
            vec![Instruction::Label { n: 1 }, Instruction::Return],
            labels,
        );
        scheduler.spawn(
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
    #[cfg(feature = "unsafe-arena")]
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

    /// OTP's pending-work guard skips the hibernate sweep, but its live-X
    /// contract still applies. Retiring the tail before the guard prevents a
    /// later ordinary collection from retaining stale values as live roots.
    #[test]
    fn pending_work_retires_dead_x_tail_before_reenqueue() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let pid = parked_process(&mut scheduler);
        let task = scheduler
            .pool
            .get_task_mut(&pid)
            .expect("spawned task remains resident");
        let ok = Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("ok is a valid atom"));
        task.interp.x_regs[0] = ok.clone();
        task.interp.x_regs[1] = Term::int(41);
        task.interp.x_regs[7] = Term::int(99);
        scheduler
            .kernel
            .with_resident_mut(&pid, |process| {
                process.inbox.push_message(Term::int(1), MsgToken::Undefined);
            })
            .expect("spawned process remains resident");

        let result =
            scheduler.hibernate_park(&pid, HibernateContinuation::ResumeCaller { resume_ip: 1 });

        assert!(matches!(result, RunResult::Yielded(runnable) if runnable == pid));
        let task = scheduler
            .pool
            .get_task_mut(&pid)
            .expect("reenqueued task remains resident");
        assert_eq!(task.interp.x_regs[0], ok);
        assert!(
            task.interp.x_regs[1..].iter().all(Term::is_nil),
            "the pending-work branch must retire every X register above live_x"
        );
    }

    /// H0 can park from inside a higher-order callback. The callback's unique
    /// nested value is reachable only through `pending_apply_fun`, so a moving
    /// hibernate sweep must rewrite that exact slot before reclaiming from-space.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    #[allow(unsafe_code)]
    fn hibernate0_rewrites_pending_higher_order_roots() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let pid = parked_process(&mut scheduler);
        let expected = Term::cons(
            Term::int(41),
            Term::cons(Term::int(42), Term::cons(Term::int(43), Term::nil())),
        );

        let nested = {
            let process = scheduler
                .kernel.table.get_mut(&pid)
                .expect("spawned process remains resident");
            // SAFETY: this test owns the scheduler and its process exclusively;
            // the guard ends before the scheduler performs the collection.
            let arena = unsafe { process.heap.install_arena() };
            let value = Term::cons(
                Term::int(41),
                Term::cons(Term::int(42), Term::cons(Term::int(43), Term::nil())),
            );
            assert!(value.first_arena_resident().is_some());
            drop(arena);
            value
        };
        let old_word = nested.clone();

        let task = scheduler
            .pool
            .get_task_mut(&pid)
            .expect("spawned task remains resident");
        let caller_module = Arc::clone(&task.module);
        task.interp.x_regs[0] =
            Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("ok is a valid atom"));
        task.interp.pending_apply_fun.push(PendingApplyFun {
            continuation: ApplyFunContinuation::MapsUpdateWith3 {
                pairs: vec![(Term::int(1), nested)],
                key: Term::int(1),
                idx: 0,
            },
            execution: ApplyFunExecution::Bytecode { entry_ip: 0 },
            resume_ip: 1,
        });
        task.interp.ho_caller_modules.push(caller_module);

        let result =
            scheduler.hibernate_park(&pid, HibernateContinuation::ResumeCaller { resume_ip: 1 });
        assert!(matches!(result, RunResult::Waiting(waiting) if waiting == pid));

        let task = scheduler
            .pool
            .get_task_mut(&pid)
            .expect("hibernating task remains resident");
        let ApplyFunContinuation::MapsUpdateWith3 { pairs, .. } =
            &task.interp.pending_apply_fun[0].continuation
        else {
            unreachable!("test installed a maps:update_with/3 continuation")
        };
        let rewritten = &pairs[0].1;
        assert!(
            !rewritten.has_same_tagged_word(&old_word),
            "hibernate collection must rewrite the continuation's young pointer"
        );
        assert_eq!(
            rewritten, &expected,
            "rewritten continuation value must preserve its nested structure"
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
mod same_process_continuation_tests {
    //! Same-process continuation and switch-to-receiver fairness tests.
    //!
    //! These drive one scheduler directly (no sibling threads): `set_scheduler_count(N)`
    //! makes this worker believe it is one of N, which is exactly the state the
    //! relaxed gate must handle: its predicate is a function of this worker's
    //! own `pool`/`table`/`io` only, so a single instance is a deterministic
    //! probe of the N>1 decision.

    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{
        DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
    };

    /// A tight `Label(1); CallOnly Label(1)` self tail call -- the shape
    /// `loop() -> loop().` compiles to. It burns a full `SLOT_BUDGET` of
    /// reductions per slot and never returns, so every slot ends on a
    /// budget-exhaustion `Yielded` -- the same-process continuation path.
    ///
    /// The self *call* is load-bearing: reductions are charged per call, so a
    /// bare `Jump` back to the label would charge nothing and end its slot on
    /// the `SLOT_STEP_CAP` safety valve instead of the reduction boundary.
    fn spinner_module(atoms: &AtomTable, name: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
        let mod_name = atoms.intern(name).unwrap();
        let func = atoms.intern("run").unwrap();
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::CallOnly {
                arity: 0,
                label: Label(1),
            },
        ];
        let mut label_offsets = LabelOffsets::new();
        for (i, instr) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instr {
                label_offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: func.clone(),
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        );
        (module, func)
    }

    fn new_scheduler() -> Scheduler {
        Scheduler::new(AtomTable::default(), BifTable::new())
    }

    fn spawn_spinner(sched: &mut Scheduler, name: &str) -> DreamPid {
        let (module, func) = spinner_module(sched.atom_table(), name);
        sched.spawn(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        )
    }

    fn reductions_of(sched: &Scheduler, pid: &DreamPid) -> u64 {
        pid.local_parts(sched.kernel.state().identity_domain())
            .expect("test pid belongs to scheduler");
        sched
            .kernel.with_resident(pid, |p| p.reductions)
            .unwrap_or(0)
    }

    fn status_of(sched: &Scheduler, pid: &DreamPid) -> Option<ProcessStatus> {
        pid.local_parts(sched.kernel.state().identity_domain())
            .expect("test pid belongs to scheduler");
        sched.kernel.with_resident(pid, |p| p.status.clone())
    }

    #[derive(Clone, Copy, Debug)]
    enum PendingSpawnState {
        Created,
        Runnable,
        Suspended,
    }

    impl PendingSpawnState {
        fn status(self) -> ProcessStatus {
            match self {
                Self::Created => ProcessStatus::Created,
                Self::Runnable => ProcessStatus::Runnable,
                Self::Suspended => ProcessStatus::Suspended,
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum PendingSpawnWakePath {
        TableSignal,
        SlotMessage,
        SlotSignal,
        DirectSignal,
    }

    struct PendingSpawnProbe {
        child: DreamPid,
        reply: dreamvm_resources::cross_sched::IntrospectReply,
    }

    fn pending_spawn_probe(
        sched: &mut Scheduler,
        state: PendingSpawnState,
        ref_id: u32,
    ) -> PendingSpawnProbe {
        use dreamvm_process::ProcessPriority;
        use dreamvm_resources::cross_sched::{IntrospectItems, IntrospectReply};

        let module = sched.atom_table().intern("erlang").unwrap();
        let function = sched.atom_table().intern("node").unwrap();
        let child = sched
            .process_table_mut()
            .try_spawn_beam(
                SpawnOpts {
                    priority: Some(ProcessPriority::High),
                    ..SpawnOpts::default()
                },
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args: Vec::new(),
                },
            )
            .expect("pending BEAM child admission");
        let suspender = sched.process_table_mut().spawn(SpawnOpts::default());

        match state {
            PendingSpawnState::Created => {}
            PendingSpawnState::Runnable | PendingSpawnState::Suspended => {
                assert_eq!(
                    sched
                        .process_table_mut()
                        .suspend_target(&suspender, &child),
                    1
                );
                if matches!(state, PendingSpawnState::Runnable) {
                    assert_eq!(
                        sched
                            .process_table_mut()
                            .resume_target(&suspender, &child),
                        Some(0)
                    );
                    let mut staged = sched.process_table_mut().take_pending_wakeups();
                    assert_eq!(staged.as_slice(), std::slice::from_ref(&child));
                    staged.clear();
                    sched
                        .process_table_mut()
                        .restore_wakeups_buffer(staged);
                }
            }
        }
        assert_eq!(status_of(sched, &child), Some(state.status()));

        // A stale timeout marker catches any accidental passage through the
        // pre-flipped Runnable arms. Pending activation must not consume it.
        sched
            .process_table_mut()
            .get_mut(&child)
            .expect("pending child remains resident")
            .receive_timed_out = Some(777);

        let reply = IntrospectReply::new();
        let req_ref = sched
            .process_table()
            .identity_domain()
            .mint_ref([ref_id, 0, 0])
            .expect("valid pending-spawn introspection ref");
        assert!(sched.process_table_mut().push_pending_introspect(
            &child,
            dreamvm_process::PendingIntrospect {
                requester: child.clone(),
                req_ref,
                items: IntrospectItems::CurrentFunction,
                reply: reply.clone(),
            },
        ));

        PendingSpawnProbe { child, reply }
    }

    fn assert_node_current_function(result: &Term) {
        let ReprView::Tuple(outer) = result.view() else {
            panic!("current_function reply must be a tuple: {result:?}");
        };
        assert_eq!(outer.len(), 2, "current_function reply arity");
        assert!(matches!(
            outer[0].view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "current_function"
        ));
        let ReprView::Tuple(mfa) = outer[1].view() else {
            panic!("current_function must be task-backed: {result:?}");
        };
        assert_eq!(mfa.len(), 3, "MFA tuple arity");
        assert!(matches!(
            mfa[0].view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "erlang"
        ));
        assert!(matches!(
            mfa[1].view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "node"
        ));
        assert!(matches!(mfa[2].view(), ReprView::Int(0)));
    }

    fn assert_pending_spawn_wake_is_inert(
        sched: &Scheduler,
        probe: &PendingSpawnProbe,
        state: PendingSpawnState,
        path: PendingSpawnWakePath,
    ) {
        use dreamvm_process::ProcessPriority;

        let process = sched
            .process_table()
            .get(&probe.child)
            .expect("pending child remains resident");
        assert_eq!(process.status, state.status(), "{state:?} via {path:?}");
        assert_eq!(
            process.flags.priority,
            ProcessPriority::High,
            "priority changed for {state:?} via {path:?}"
        );
        assert_eq!(
            process.receive_timed_out,
            Some(777),
            "timeout marker consumed for {state:?} via {path:?}"
        );
        assert!(process.spawn_intent.is_some());
        assert!(
            !process.pending_introspect_is_empty(),
            "frame request consumed for {state:?} via {path:?}"
        );
        assert!(probe.reply.take().is_none());
        assert!(!sched.pool.has_task(&probe.child));
        assert!(!sched.pool.is_in_queue(&probe.child));
        assert_eq!(sched.pool.runnable_count(), 0);
    }

    fn assert_pending_spawn_activation(
        sched: &mut Scheduler,
        probe: &PendingSpawnProbe,
        state: PendingSpawnState,
    ) {
        use dreamvm_process::ProcessPriority;

        // The synthetic timeout marker was only a wake-path tripwire.
        sched
            .process_table_mut()
            .get_mut(&probe.child)
            .unwrap()
            .receive_timed_out = None;
        sched.drain_spawn_intents();

        let expected_status = if matches!(state, PendingSpawnState::Suspended) {
            ProcessStatus::Suspended
        } else {
            ProcessStatus::Runnable
        };
        let process = sched.process_table().get(&probe.child).unwrap();
        assert_eq!(process.status, expected_status);
        assert_eq!(process.flags.priority, ProcessPriority::High);
        assert!(process.spawn_intent.is_none());
        let task = sched.pool.get_task(&probe.child).expect("Task is seated");
        assert_eq!(task.priority, Priority::High);

        if matches!(state, PendingSpawnState::Suspended) {
            assert!(!sched.pool.is_in_queue(&probe.child));
            assert_eq!(sched.pool.runnable_count(), 0);
            sched.serve_parked_check_process_code_requests();
            let result = probe
                .reply
                .take()
                .expect("suspended Task serves current_function off-slot");
            assert_node_current_function(&result);
        } else {
            assert!(sched.pool.is_in_queue(&probe.child));
            assert_eq!(sched.pool.runnable_count(), 1);
            let result = sched.run_one();
            assert!(
                matches!(result, RunResult::Exited(ref pid, ExitReason::Normal, _) if pid == &probe.child),
                "activated child must run normally: {result:?}"
            );
            let result = probe
                .reply
                .take()
                .expect("Runnable Task serves current_function in-slot");
            assert_node_current_function(&result);
        }
    }

    /// Every owner-local wake classifier must recognize all observable
    /// pre-activation run states and leave the intent as the sole execution
    /// authority until activation seats a Task.
    #[test]
    fn pending_spawn_states_are_inert_across_every_wake_path() {
        use dreamvm_process::ProcessPriority;

        let states = [
            PendingSpawnState::Created,
            PendingSpawnState::Runnable,
            PendingSpawnState::Suspended,
        ];
        let paths = [
            PendingSpawnWakePath::TableSignal,
            PendingSpawnWakePath::SlotMessage,
            PendingSpawnWakePath::SlotSignal,
            PendingSpawnWakePath::DirectSignal,
        ];

        for (state_index, state) in states.into_iter().enumerate() {
            for (path_index, path) in paths.into_iter().enumerate() {
                let mut sched = new_scheduler();
                let probe = pending_spawn_probe(
                    &mut sched,
                    state,
                    9_100 + (state_index * paths.len() + path_index) as u32,
                );

                match path {
                    PendingSpawnWakePath::TableSignal => {
                        sched
                            .process_table_mut()
                            .pending_wakeups
                            .push(probe.child.clone());
                        sched.drain_table_signal_wakeups();
                    }
                    PendingSpawnWakePath::SlotMessage => {
                        let wake = if matches!(state, PendingSpawnState::Runnable) {
                            dreamvm_interp::Wake::preflipped(
                                probe.child.clone(),
                                ProcessPriority::Low,
                            )
                        } else {
                            dreamvm_interp::Wake::plain(probe.child.clone())
                        };
                        assert_eq!(
                            sched.drain_slot_local_message_wakeups(&mut vec![wake]),
                            0
                        );
                    }
                    PendingSpawnWakePath::SlotSignal => {
                        assert!(!sched.drain_slot_local_signal_wakeups(&mut vec![
                            probe.child.clone()
                        ]));
                    }
                    PendingSpawnWakePath::DirectSignal => {
                        sched.wake_for_signal(probe.child.clone());
                    }
                }

                assert_pending_spawn_wake_is_inert(&sched, &probe, state, path);
                assert_pending_spawn_activation(&mut sched, &probe, state);
            }
        }
    }

    /// A pre-activation resume can leave a Runnable token ahead of Task
    /// seating. Defensive dequeue must discard that stale token without
    /// consuming taskless frame work; activation then publishes exactly one
    /// replacement token at the process's true priority.
    #[test]
    fn pending_spawn_runnable_stale_token_waits_for_activation() {
        let mut sched = new_scheduler();
        let probe = pending_spawn_probe(&mut sched, PendingSpawnState::Runnable, 9_200);
        sched
            .pool
            .inject_stale_runnable_token(probe.child.clone(), Priority::Low);

        assert!(matches!(sched.run_one(), RunResult::Drained));
        assert!(probe.reply.take().is_none());
        let process = sched.process_table().get(&probe.child).unwrap();
        assert_eq!(process.status, ProcessStatus::Runnable);
        assert_eq!(process.receive_timed_out, Some(777));
        assert!(!process.pending_introspect_is_empty());
        assert!(sched.pool.has_task(&probe.child));
        assert_eq!(sched.pool.get_task(&probe.child).unwrap().priority, Priority::High);
        assert!(sched.pool.is_in_queue(&probe.child));
        assert_eq!(sched.pool.runnable_count(), 1);

        sched
            .process_table_mut()
            .get_mut(&probe.child)
            .unwrap()
            .receive_timed_out = None;
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Exited(ref pid, ExitReason::Normal, _) if pid == &probe.child),
            "activated child must run normally: {result:?}"
        );
        assert_node_current_function(
            &probe
                .reply
                .take()
                .expect("stale-token child serves task-backed current_function"),
        );
    }

    /// A message can land after a process's last receive scan but before the
    /// scheduler commits its `Running -> Waiting` park. The park-side recheck
    /// must then restore the process to the run queue. Signals already had this
    /// protection; ordinary messages need the same ownership rule.
    #[test]
    fn receive_park_rechecks_a_message_delivered_while_running() {
        let mut sched = new_scheduler();
        let pid = spawn_spinner(&mut sched, "park_race");

        assert_eq!(sched.pool.dequeue().as_ref(), Some(&pid));
        sched
            .kernel
            .with_rescheduled_resident_mut(&pid, |process| {
                process.status = ProcessStatus::Running;
                process.push_with_token(Term::from(42i64), None);

                // This is the slot-tail ordering: the delivery could not wake a
                // Running process, then the receive result commits the park.
                process.status = ProcessStatus::Waiting;
            })
            .expect("process is live");
        sched.pool.park(&pid);

        assert!(
            sched.unpark_if_pending_inbox(&pid),
            "a process must not sleep over a message delivered during its slot"
        );
        assert_eq!(status_of(&sched, &pid), Some(ProcessStatus::Runnable));
        assert!(sched.pool.is_in_queue(&pid));
    }

    /// A selective receive may sleep with messages which it has already
    /// rejected. Those messages are not new work and must not create a
    /// scheduler spin at the park boundary.
    #[test]
    fn receive_park_does_not_requeue_an_already_scanned_message() {
        let mut sched = new_scheduler();
        let pid = spawn_spinner(&mut sched, "selective_receive");

        assert_eq!(sched.pool.dequeue().as_ref(), Some(&pid));
        sched
            .kernel
            .with_rescheduled_resident_mut(&pid, |process| {
                process.status = ProcessStatus::Running;
                process.push_with_token(Term::from(42i64), None);
                process.inbox.advance_save();

                process.status = ProcessStatus::Waiting;
            })
            .expect("process is live");
        sched.pool.park(&pid);

        assert!(
            !sched.unpark_if_pending_inbox(&pid),
            "an already-rejected message must leave selective receive parked"
        );
        assert_eq!(status_of(&sched, &pid), Some(ProcessStatus::Waiting));
        assert!(!sched.pool.is_in_queue(&pid));
    }

    /// `resume_target` owns the Suspended -> Runnable flip and leaves queue
    /// publication to the scheduler. A resume produced inside a BIF slot moves
    /// that obligation into the slot-local signal buffer rather than the table
    /// buffer consumed at the top of `run_one`.
    #[test]
    fn slot_local_preflipped_resume_wake_publishes_queue_token() {
        let mut sched = new_scheduler();
        let target = spawn_spinner(&mut sched, "slot_resume_target");
        let suspender = spawn_spinner(&mut sched, "slot_resume_suspender");

        assert_eq!(sched.pool.dequeue().as_ref(), Some(&target));
        assert_eq!(sched.kernel.with_resident_ops(|residents| residents.suspend_target(&suspender, &target)), 1);
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert_eq!(sched.kernel.with_resident_ops(|residents| residents.resume_target(&suspender, &target)), Some(0));
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Runnable));
        assert!(!sched.pool.is_in_queue(&target));

        sched.signal_wakeups_scratch = sched.kernel.take_pending_wakeups();
        assert_eq!(
            sched.signal_wakeups_scratch.as_slice(),
            std::slice::from_ref(&target)
        );

        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Yielded(ref pid) if pid == &suspender),
            "the suspender drives the slot-local signal drain: {result:?}"
        );
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Runnable));
        assert!(
            sched.pool.is_in_queue(&target),
            "the pre-flipped resume wake must publish the missing queue token"
        );
    }

    /// A receiver that blocks on `receive`, consumes the first message, then
    /// returns `ok` (exits normally). Parks on `Wait` while the mailbox is
    /// empty.
    fn spawn_receiver_then_exit(sched: &mut Scheduler, name: &str) -> DreamPid {
        let atoms = sched.atom_table();
        let mod_name = atoms.intern(name).unwrap();
        let func = atoms.intern("run").unwrap();
        let ok = atoms.intern("ok").unwrap();
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::LoopRec {
                fail: Label(2),
                dst: Register::X(0),
            },
            Instruction::RemoveMessage,
            Instruction::Move {
                src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::atom_indexed(ok))),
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
            mod_name,
            vec![FunctionIr {
                name: func.clone(),
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        );
        sched.spawn(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        )
    }

    /// An exact routed wake is immediate scheduler work. It must stop the
    /// continuation gate, drain before an idle return, and wake the parked
    /// receiver whose payload is already staged in its stable producer.
    #[test]
    fn exact_routed_wake_is_immediate_work_and_unstrands_receiver() {
        use dreamvm_resources::cross_sched::CrossSchedSignal;

        let mut schedulers = crate::SchedulerSet::build(new_scheduler(), 2).into_schedulers();
        let receiver = spawn_receiver_then_exit(&mut schedulers[0], "exact_wake_receiver");
        assert!(matches!(
            schedulers[0].run_one(),
            RunResult::Waiting(ref pid) if pid == &receiver
        ));

        assert!(
            schedulers[1]
                .process_table()
                .try_route_cross_sched(CrossSchedSignal::Send {
                    target: receiver.clone(),
                    msg: dreamvm_term::OffHeapTerm::detach(&Term::from(41_i64)),
                    token: dreamvm_resources::StagedToken::Preserve,
                    priority: false,
                },)
        );
        assert!(
            !schedulers[0].cross_sched_inbox_is_empty(),
            "an exact queued wake must be visible as immediate work"
        );
        assert!(
            !schedulers[0].fast_resume_world_quiet(0),
            "an exact queued wake must stop same-process continuation"
        );

        assert!(matches!(
            schedulers[0].run_one(),
            RunResult::Exited(ref pid, ExitReason::Normal, _) if pid == &receiver
        ));
        assert!(schedulers[0].cross_sched_inbox_is_empty());
    }

    /// A sender that sends `ping` to the pid in X0 (its entry arg), then blocks
    /// on `receive` forever (the target never replies). It parks on `Wait`,
    /// leaving the target as the sole freshly-woken process.
    fn spawn_sender_then_wait(sched: &mut Scheduler, name: &str, target: &DreamPid) -> DreamPid {
        let target_term = Term::pid(target.clone());
        let atoms = sched.atom_table();
        let mod_name = atoms.intern(name).unwrap();
        let func = atoms.intern("run").unwrap();
        let ping = atoms.intern("ping").unwrap();
        let instructions = vec![
            Instruction::Label { n: 1 },
            // X0 = target pid (entry arg); put the message in X1 and send it.
            Instruction::Move {
                src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::atom_indexed(ping))),
                dst: Register::X(1),
            },
            Instruction::Send,
            Instruction::Label { n: 2 },
            Instruction::LoopRec {
                fail: Label(3),
                dst: Register::X(0),
            },
            Instruction::RemoveMessage,
            Instruction::Return,
            Instruction::Label { n: 3 },
            Instruction::Wait { start: Label(2) },
        ];
        let mut label_offsets = LabelOffsets::new();
        for (i, instr) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instr {
                label_offsets.insert(Label(*n), i);
            }
        }
        let module = DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: func.clone(),
                arity: 1,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        );
        sched.spawn(
            module,
            EntryPoint {
                function: func,
                args: vec![target_term],
            },
            SpawnOpts::default(),
        )
    }

    /// The ordinary interpreter `Send` path records a plain entry in
    /// `ProcessBifCtx::wakeups` when its target is Created/PendingSpawn. The
    /// slot-tail drain must leave frame work parked until spawn activation
    /// installs the child's Task; it must not answer through Taskless.
    #[test]
    fn slot_local_message_wake_preserves_pending_spawn_introspection() {
        use dreamvm_resources::cross_sched::{IntrospectItems, IntrospectReply};

        let mut sched = new_scheduler();
        let module = sched.atom_table().intern("erlang").unwrap();
        let function = sched.atom_table().intern("node").unwrap();
        let child = sched
            .process_table_mut()
            .try_spawn_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args: Vec::new(),
                },
            )
            .expect("pending BEAM child admission");

        let reply = IntrospectReply::new();
        let req_ref = sched
            .process_table()
            .identity_domain()
            .mint_ref([9_002, 0, 0])
            .expect("valid pending-spawn introspection ref");
        assert!(sched.process_table_mut().push_pending_introspect(
            &child,
            dreamvm_process::PendingIntrospect {
                requester: child.clone(),
                req_ref,
                items: IntrospectItems::CurrentFunction,
                reply: reply.clone(),
            },
        ));
        let sender = spawn_sender_then_wait(&mut sched, "pending_spawn_sender", &child);

        // The sender's real bytecode `Send` produces `ctx.wakeups`; the same
        // run_one tail drains that vector before it activates spawn intents.
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Waiting(ref pid) if pid == &sender),
            "the sender must park after producing the slot-local wake: {result:?}"
        );
        assert!(
            reply.take().is_none(),
            "the ctx.wakeups path must not answer through Taskless"
        );
        assert_eq!(
            sched.process_table().get(&child).unwrap().status,
            ProcessStatus::Runnable
        );
        assert!(
            sched.pool.has_task(&child),
            "Runnable publication must follow Task installation"
        );

        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Exited(ref pid, ExitReason::Normal, _) if pid == &child),
            "the activated child must run normally: {result:?}"
        );
        let result = reply
            .take()
            .expect("the task-backed child serves pending introspection");
        assert!(
            !matches!(
                result.view(),
                ReprView::Tuple(items)
                    if matches!(items.get(1).map(Term::view), Some(ReprView::Atom(atom)) if atom.atom().as_str() == "undefined")
            ),
            "task-backed current_function must not use the frameless fallback: {result:?}"
        );
    }

    /// At a multi-worker count, a quiet compute process continues inline across
    /// multiple slots instead of paying a scheduler round trip for each slot.
    #[test]
    fn continuation_engages_at_default_multi_scheduler_count() {
        let mut sched = new_scheduler();
        sched.set_scheduler_count(4);
        let spinner = spawn_spinner(&mut sched, "spinner");

        let result = sched.run_one_with_same_process_continuation(true);
        assert!(
            matches!(result, RunResult::Yielded(ref p) if p == &spinner),
            "an infinite loop must yield, got {result:?}"
        );

        let reds = reductions_of(&sched, &spinner);
        let slots = reds / LatencyPolicy::SLOT_BUDGET as u64;
        assert!(
            reds > (LatencyPolicy::SLOT_BUDGET as u64) * 8,
            "R2a: at N>1 a quiet compute process must continue in-place across \
             many slots per drive; only ~{slots} slot(s) ({reds} reductions) ran"
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn work_observation_separates_normal_and_inline_process_slots() {
        let mut sched = new_scheduler();
        sched.set_scheduler_count(4);
        spawn_spinner(&mut sched, "observed_spinner");

        assert!(matches!(
            sched.run_one_with_same_process_continuation(true),
            RunResult::Yielded(_)
        ));

        let observed = sched.take_scheduler_work_observation();
        assert_eq!(observed.normal_process_slots(), 1);
        assert!(observed.inline_process_slots() > 1);
        assert_eq!(
            observed.useful_process_slots(),
            observed
                .normal_process_slots()
                .saturating_add(observed.inline_process_slots())
        );
        assert_eq!(observed.run_queue_dequeues(), 1);
        assert_eq!(observed.empty_run_queue_polls(), 0);
        assert_eq!(
            sched.scheduler_work_observation(),
            crate::work_observation::SchedulerWorkSnapshot::default()
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn authority_observation_exposes_resident_register_extents_at_slot_boundaries() {
        let mut sched = new_scheduler();
        let pid = spawn_spinner(&mut sched, "authority_observed_spinner");
        let expected_x_slots = sched
            .pool
            .get_task(&pid)
            .expect("spawned task")
            .interp
            .x_regs
            .len() as u64;

        assert!(matches!(sched.run_one(), RunResult::Yielded(_)));

        let observed = sched.take_scheduler_authority_observation();
        assert_eq!(observed.schedule_boundaries(), 1);
        assert_eq!(observed.boundary_x_register_slots(), expected_x_slots);
        assert_eq!(observed.boundary_live_y_register_words(), 0);
        assert_eq!(
            sched.scheduler_authority_observation(),
            crate::authority_observation::SchedulerAuthoritySnapshot::default()
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn work_observation_counts_empty_polls_and_park_entries() {
        let mut sched = new_scheduler();

        assert!(matches!(sched.run_one(), RunResult::Drained));
        sched.park_for_io(0);

        let observed = sched.scheduler_work_observation();
        assert_eq!(observed.useful_process_slots(), 0);
        assert_eq!(observed.run_queue_dequeues(), 0);
        assert_eq!(observed.empty_run_queue_polls(), 1);
        assert_eq!(observed.park_attempts(), 1);
    }

    #[cfg(feature = "test-observability")]
    /// The gate predicate at N>1: permitted under quiescence, and each fairness
    /// guardrail independently suppresses it. Each `assert!` here is a
    /// regression pin -- deleting the guardrail it names flips the asserted
    /// value, which is the "starvation fixture must fail if the guardrail is
    /// removed" proof at the decision point.
    #[test]
    fn continuation_gate_honours_fairness_guardrails_at_multi_scheduler() {
        let mut sched = new_scheduler();
        sched.set_scheduler_count(4);
        let spinner = spawn_spinner(&mut sched, "spinner");
        let ticker = spawn_spinner(&mut sched, "ticker");

        // Model the running compute process + a parked `receive ... after`
        // ticker: pull both off the run queue (the compute process holds the
        // slot; the ticker is blocked), so `has_runnable()` is false and the
        // TIMER guardrail is the sole discriminator below.
        assert_eq!(sched.pool.dequeue().as_ref(), Some(&spinner));
        assert_eq!(sched.pool.dequeue().as_ref(), Some(&ticker));
        assert!(!sched.pool.has_runnable());

        // A quiet worker permits continuation at any scheduler count.
        assert!(
            sched.can_fast_resume_inline(0),
            "R2a: the gate must permit fast resume at N>1 under quiescence"
        );

        // Burst cap (bounded budget): a fully quiet world still must yield the
        // scheduler after the cap so the drains run. Removing the cap check
        // flips this to `true`.
        assert!(
            !sched.can_fast_resume_inline(SAME_PROCESS_CONTINUATION_BURST),
            "the burst cap must bound uninterrupted continuation"
        );

        // Check both sides of the deadline-aware timer guardrail:
        //
        // (a) A FAR-FUTURE timer (a gen_server:call 5s timeout, a net_kernel
        //     ticktime) is NOT due, so it must NOT block fast resume. Reverting
        //     the check to `has_scheduled_slots()` (any armed timer blocks)
        //     flips this to `false`.
        let far = dreamvm_timer::now_ms().saturating_add(30_000);
        sched.kernel.arm_receive_timer(&ticker, far, 0);
        assert!(
            sched.can_fast_resume_inline(0),
            "R2c: a far-future timer must not throttle fast resume"
        );

        // (b) A due timer must block, so a normal
        //     slot runs and `expire_timers` fires it. Arming it on the spinner
        //     keeps the ticker's far-future timer live too; the heap root is the
        //     earlier (due) deadline, so the gate sees "a timer is due".
        //     Removing the due-timer test flips this to `true` and lets a hot
        //     loop run past a ticker whose deadline has arrived.
        let due = dreamvm_timer::now_ms().saturating_sub(1);
        sched.kernel.arm_receive_timer(&spinner, due, 0);
        assert!(
            !sched.can_fast_resume_inline(0),
            "anti-starvation: a DUE timer must suppress fast resume"
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn idle_registered_socket_has_its_own_first_decline_reason() {
        use crate::fast_resume_observation::FastResumeDeclineReason;
        use dreamvm_resources::socket_delivery::SocketKind;

        let mut sched = new_scheduler();
        let registration = sched
            .env
            .socket_delivery_registry
            .register(
                sched.runtime_helper_pid.clone(),
                Term::nil(),
                SocketKind::Tcp,
            )
            .expect("the runtime helper belongs to this VM");

        assert!(
            !sched.can_fast_resume_inline(0),
            "an idle passive socket retains the current fast-resume veto"
        );
        let observed = sched.fast_resume_observation();
        assert_eq!(observed.attempts(), 1);
        assert_eq!(observed.accepts(), 0);
        assert_eq!(observed.declined(), 1);
        assert_eq!(
            observed.declines(FastResumeDeclineReason::RegisteredSocket),
            1,
            "registration must not be conflated with pending delivery"
        );
        assert_eq!(
            observed.declines(FastResumeDeclineReason::NativeMessageDelivery),
            0
        );
        assert_eq!(
            observed.declines(FastResumeDeclineReason::PendingPortMessage),
            0
        );

        sched.env.socket_delivery_registry.deregister(registration);
        assert!(
            sched.can_fast_resume_inline(0),
            "the same quiet worker accepts after the idle registration is removed"
        );
        let taken = sched.take_fast_resume_observation();
        assert_eq!(taken.attempts(), 2);
        assert_eq!(taken.accepts(), 1);
        assert_eq!(taken.declined(), 1);
        assert_eq!(sched.fast_resume_observation().attempts(), 0);
    }

    /// With a ticker's timer already due, a single drive runs the compute loop
    /// for roughly one slot: the
    /// first (normal) slot's `expire_timers` fires the due ticker, and the gate
    /// then declines to fast-resume the compute loop. So the ticker is serviced
    /// within slot granularity, NOT after the ~512-slot burst.
    #[test]
    fn due_timer_bounds_compute_to_one_slot_per_drive() {
        let mut sched = new_scheduler();
        sched.set_scheduler_count(4);
        let spinner = spawn_spinner(&mut sched, "spinner");
        let ticker = spawn_spinner(&mut sched, "ticker");

        // Compute process stays runnable; ticker is parked (blocked in
        // `receive ... after`) with a deadline already in the past (DUE).
        assert_eq!(sched.pool.dequeue().as_ref(), Some(&spinner));
        assert_eq!(sched.pool.dequeue().as_ref(), Some(&ticker));
        sched.pool.reenqueue(spinner.clone());
        sched
            .kernel
            .with_rescheduled_resident_mut(&ticker, |proc| {
                proc.status = ProcessStatus::Waiting;
            });
        let due = dreamvm_timer::now_ms().saturating_sub(1);
        sched.kernel.arm_receive_timer(&ticker, due, 0);

        let result = sched.run_one_with_same_process_continuation(true);
        assert!(
            matches!(result, RunResult::Yielded(ref p) if p == &spinner),
            "the compute loop must yield, got {result:?}"
        );
        let reds = reductions_of(&sched, &spinner);
        let slots = reds / LatencyPolicy::SLOT_BUDGET as u64;
        assert!(
            reds <= (LatencyPolicy::SLOT_BUDGET as u64) * 2,
            "R2c: a DUE ticker timer must bound the compute loop to ~one slot per \
             drive; it ran ~{slots} slot(s) ({reds} reductions) -- the ticker was \
             not serviced within slot granularity"
        );
        // The ticker WAS serviced: its due receive timer fired, waking it.
        assert_ne!(
            status_of(&sched, &ticker),
            Some(ProcessStatus::Waiting),
            "the due ticker timer must have fired (ticker re-scheduled)"
        );
    }

    /// A future timer does not throttle fast resume.
    /// The `gen_server:call`-shaped case -- a caller parked on `receive ... after
    /// 5000` while a co-resident compute process runs -- now fast-resumes the
    /// full burst in one drive instead of one slot. Reverting the guardrail to
    /// "any armed timer blocks" (`has_scheduled_slots`) makes this run ~one slot
    /// and the assertion fails.
    #[test]
    fn far_future_timer_allows_full_burst() {
        let mut sched = new_scheduler();
        sched.set_scheduler_count(4);
        let spinner = spawn_spinner(&mut sched, "spinner");
        let waiter = spawn_spinner(&mut sched, "waiter");

        assert_eq!(sched.pool.dequeue().as_ref(), Some(&spinner));
        assert_eq!(sched.pool.dequeue().as_ref(), Some(&waiter));
        sched.pool.reenqueue(spinner.clone());
        sched
            .kernel
            .with_rescheduled_resident_mut(&waiter, |proc| {
                proc.status = ProcessStatus::Waiting;
            });
        // A 5s timeout, as gen_server:call arms -- far from due during the test.
        let far = dreamvm_timer::now_ms().saturating_add(5_000);
        sched.kernel.arm_receive_timer(&waiter, far, 0);

        let result = sched.run_one_with_same_process_continuation(true);
        assert!(matches!(result, RunResult::Yielded(ref p) if p == &spinner));
        let reds = reductions_of(&sched, &spinner);
        let slots = reds / LatencyPolicy::SLOT_BUDGET as u64;
        assert!(
            reds > (LatencyPolicy::SLOT_BUDGET as u64) * 8,
            "R2c: a far-future timer must not throttle fast resume; the compute \
             process ran only ~{slots} slot(s) ({reds} reductions) in one drive"
        );
    }

    /// `receive after` stays timely under a
    /// hot co-resident loop). A process parked in `receive ... after 20` while a
    /// sibling compute loop fast-resumes must still fire at ~20 ms, not late by a
    /// burst. The far-from-due timer lets the compute loop fast-resume, but the
    /// gate re-checks the deadline every slot, so the first normal slot at/after
    /// the deadline fires it. Generous CI bound: the assertion is designed to
    /// catch a seconds-late (or never-fires) starvation regression, not to pin
    /// sub-millisecond accuracy on a loaded box.
    ///
    /// Legs: FINITE is exercised here; ZERO (`after 0`) is a DUE timer at arm
    /// time -- covered by `due_timer_bounds_compute_to_one_slot_per_drive`;
    /// INFINITY arms no timer, so it is the no-timer hot path already covered by
    /// `continuation_engages_at_default_multi_scheduler_count`.
    #[test]
    fn receive_after_fires_on_time_under_a_hot_co_resident_loop() {
        use std::time::Instant;
        let mut sched = new_scheduler();
        sched.set_scheduler_count(4);
        let spinner = spawn_spinner(&mut sched, "hot");
        let waiter = spawn_spinner(&mut sched, "waiter");

        assert_eq!(sched.pool.dequeue().as_ref(), Some(&spinner));
        assert_eq!(sched.pool.dequeue().as_ref(), Some(&waiter));
        sched.pool.reenqueue(spinner.clone());
        sched
            .kernel
            .with_rescheduled_resident_mut(&waiter, |proc| {
                proc.status = ProcessStatus::Waiting;
            });
        const AFTER_MS: u64 = 20;
        let armed_at = Instant::now();
        sched
            .kernel
            .arm_receive_timer(&waiter, dreamvm_timer::now_ms() + AFTER_MS, 0);

        // Budget/bound are deliberately loose: this asserts a correct impl fires
        // ~promptly (a real regression is either never-fires or seconds-late,
        // since the burst cap bounds an un-rechecked chain to << 1s of wall
        // time), NOT sub-ms accuracy. The wide margins absorb OS descheduling of
        // this test thread under a heavily parallel `nextest` run.
        let mut fired_after = None;
        while armed_at.elapsed().as_millis() < 3_000 {
            sched.run_one_with_same_process_continuation(true);
            if status_of(&sched, &waiter) != Some(ProcessStatus::Waiting) {
                fired_after = Some(armed_at.elapsed());
                break;
            }
        }
        let fired = fired_after.expect(
            "receive ... after must fire even under a hot fast-resuming loop -- a \
             None here is a total-starvation regression",
        );
        assert!(
            fired.as_millis() < 1_000,
            "receive ... after {AFTER_MS} fired {}ms after arming under a hot loop \
             -- fast resume must not delay a timer past its deadline by more than \
             slot granularity",
            fired.as_millis()
        );
    }

    /// A slot that parks its process on `receive` after waking exactly one
    /// other process runs that receiver inline in the same drive, skipping the
    /// park/enqueue/dequeue round-trip. The sender parks, the woken receiver
    /// then runs to completion within the same `run_one_with_same_process_continuation`
    /// call -- so the drive returns the receiver's exit, not the sender's park.
    #[test]
    fn switch_to_receiver_runs_woken_process_inline() {
        let mut sched = new_scheduler();
        sched.set_scheduler_count(4);
        // B spawned first (FIFO) so drive 1 dequeues it; it parks on receive.
        let b = spawn_receiver_then_exit(&mut sched, "pong");
        let a = spawn_sender_then_wait(&mut sched, "ping", &b);

        // Drive 1: B runs first, finds an empty mailbox, parks on receive.
        let d1 = sched.run_one_with_same_process_continuation(true);
        assert!(
            matches!(d1, RunResult::Waiting(ref p) if p == &b),
            "the receiver must park on receive first, got {d1:?}"
        );

        // Drive 2: A is dequeued, sends `ping` to the now-parked B (waking it)
        // and parks on its own receive. B is the sole runnable process, so the
        // runs it inline in THIS drive; B consumes the message and exits. The
        // drive therefore returns B's exit -- proof the switch fired without a
        // scheduler round-trip.
        let d2 = sched.run_one_with_same_process_continuation(true);
        assert!(
            matches!(d2, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &b),
            "R2b: the woken receiver must run inline in the same drive; got {d2:?}"
        );
        assert_eq!(
            status_of(&sched, &a),
            Some(ProcessStatus::Waiting),
            "the sender must be parked on its own receive"
        );
    }

    /// On the continuation-disabled path (`run_one`, the
    /// test/one-shot driver), the same send-then-park slot returns the sender's
    /// park and the receiver runs only on a subsequent drive -- one slot per
    /// drive. This isolates the switch as the cause of the inline receiver run.
    #[test]
    fn without_continuation_receiver_runs_on_the_next_drive() {
        let mut sched = new_scheduler();
        sched.set_scheduler_count(4);
        let b = spawn_receiver_then_exit(&mut sched, "pong");
        let a = spawn_sender_then_wait(&mut sched, "ping", &b);

        // Drive 1: B parks on receive.
        assert!(matches!(sched.run_one(), RunResult::Waiting(ref p) if p == &b));
        // Drive 2: A sends + parks. With continuation OFF there is no switch,
        // so the drive returns A's park; B has NOT run yet.
        assert!(matches!(sched.run_one(), RunResult::Waiting(ref p) if p == &a));
        // Drive 3: only now is B dequeued and run to completion.
        assert!(
            matches!(sched.run_one(), RunResult::Exited(ref p, ExitReason::Normal, _) if p == &b),
            "without R2b the receiver runs only on a later drive"
        );
    }
}

/// Tests the scheduler-owned half of the native-resume world-quiet probe.
///
/// `fast_resume_scheduler_quiet_erased` is the
/// scheduler-only half of the world-quiet gate the JIT's in-region batch loops
/// (`try_call` / `resume_native_recursion`) consult before EVERY `fcalls`
/// re-arm. The complementary ctx-reachable half
/// (`ProcessBifCtx::fast_resume_ctx_quiet`: due timers, staged wakes, traps,
/// ports, halt) is exercised by the `far_future_timer`, `due_timer`, and
/// `receive_after` fixtures above (they now share the `has_due_timer` predicate)
/// and by `dreamvm-process`'s `has_due_timer` unit test.
///
/// Each guardrail must suppress the batch. In particular, the running process
/// context cannot observe a sibling's wake, so the scheduler probe must reject
/// a non-empty cross-scheduler inbox.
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

#[cfg(feature = "unsafe-jit")]
#[cfg(test)]
mod native_resume_probe_tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets};
    use dreamvm_resources::cross_sched::CrossSchedSignal;

    fn new_scheduler() -> Scheduler {
        Scheduler::new(AtomTable::default(), BifTable::new())
    }

    /// A tight `Label(1); CallOnly Label(1)` self-tail-call loop module:
    /// spawned to place a runnable process on this worker's run queue.
    fn spinner(atoms: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
        let mod_name = atoms.intern("nr_probe_spinner").unwrap();
        let func = atoms.intern("run").unwrap();
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::CallOnly {
                arity: 0,
                label: Label(1),
            },
        ];
        let mut label_offsets = LabelOffsets::new();
        label_offsets.insert(Label(1), 0);
        let module = DreamModule::with_defaults(
            mod_name,
            vec![FunctionIr {
                name: func.clone(),
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        );
        (module, func)
    }

    /// Install this scheduler's probe, read the scheduler-quiet fact through the
    /// installed thread-local (exactly what the JIT loop consults), then drop the
    /// guard so the probe does not leak into sibling tests.
    fn scheduler_quiet(sched: &Scheduler) -> bool {
        let _guard = sched.install_vm_globals();
        dreamvm_interp::fast_resume_scheduler_quiet()
    }

    /// A bare, never-scheduled pid for a well-formed cross-scheduler signal. It
    /// is never delivered -- only the inbox's non-emptiness is under test -- so it
    /// does not touch the run queue.
    fn bare_local_pid(sched: &Scheduler) -> dreamvm_term::Pid {
        sched
            .process_table()
            .identity_domain()
            .mint_pid(999_001, 0)
            .expect("active scheduler identity domain")
    }

    #[test]
    fn idle_worker_reports_quiet() {
        let sched = new_scheduler();
        assert!(
            scheduler_quiet(&sched),
            "a fully idle worker (empty queue, empty inboxes, no observer) must \
             report quiet so the native-resume batch may run"
        );
    }

    #[test]
    fn cross_scheduler_wake_breaks_the_batch() {
        // THE new fairness risk of #25: a sibling scheduler delivering to this
        // worker's `sched_inbox` is a fact the RUNNING ctx cannot observe (it is
        // not on the ctx's `&mut table`); only the probe's
        // `sched_inbox_rx.is_empty()` catches it. Because the batch loop
        // re-consults the probe before every refill, a wake landing mid-batch
        // breaks the batch within one slot instead of starving the woken process
        // for up to the full continuation burst.
        let sched = new_scheduler();
        assert!(
            scheduler_quiet(&sched),
            "precondition: idle worker is quiet"
        );
        sched
            .cross_sched_inbox_sender()
            .send(CrossSchedSignal::Send {
                target: bare_local_pid(&sched),
                msg: dreamvm_term::OffHeapTerm::detach(&Term::from(1i64)),
                token: dreamvm_resources::StagedToken::Preserve,
                priority: false,
            });
        assert!(
            !scheduler_quiet(&sched),
            "a pending cross-scheduler wake must break the batch (not quiet)"
        );
    }

    #[test]
    fn exact_routed_wake_breaks_the_native_batch() {
        use dreamvm_resources::cross_sched::CrossSchedSignal;

        let mut schedulers = crate::SchedulerSet::build(new_scheduler(), 2).into_schedulers();
        let target = schedulers[0]
            .process_table_mut()
            .spawn(SpawnOpts::default());
        assert!(
            scheduler_quiet(&schedulers[0]),
            "a table-only resident leaves the scheduler-owned probe quiet"
        );

        assert!(
            schedulers[1]
                .process_table()
                .try_route_cross_sched(CrossSchedSignal::Send {
                    target,
                    msg: dreamvm_term::OffHeapTerm::detach(&Term::from(1_i64)),
                    token: dreamvm_resources::StagedToken::Preserve,
                    priority: false,
                },)
        );
        assert!(
            !scheduler_quiet(&schedulers[0]),
            "an exact routed wake must break the native batch"
        );
    }

    #[test]
    fn a_runnable_sibling_process_breaks_the_batch() {
        // Round-robin fairness: another runnable process on this worker must get
        // the next slot, so the batch must not monopolise the scheduler.
        let mut sched = new_scheduler();
        assert!(
            scheduler_quiet(&sched),
            "precondition: idle worker is quiet"
        );
        let (module, func) = spinner(sched.atom_table());
        sched.spawn(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        assert!(
            !scheduler_quiet(&sched),
            "a runnable process on the run queue must break the batch (not quiet)"
        );
    }

    #[test]
    fn an_armed_halt_breaks_the_batch() {
        let sched = new_scheduler();
        assert!(
            scheduler_quiet(&sched),
            "precondition: idle worker is quiet"
        );
        sched.request_global_halt(0, crate::environment::HaltKind::Drain);
        assert!(
            !scheduler_quiet(&sched),
            "a pending halt must break the batch so shutdown drains promptly"
        );
    }

    #[test]
    fn an_active_observer_breaks_the_batch() {
        // Observability (constraint 2): while an observer is active the normal
        // (unwinding) slot path emits the per-slot schedule events; the batch
        // loop must step aside so those edges still fire.
        use std::sync::atomic::Ordering::Relaxed;
        let sched = new_scheduler();
        assert!(
            scheduler_quiet(&sched),
            "precondition: idle worker is quiet"
        );
        sched.env.vm_registries.msacc_enabled.store(true, Relaxed);
        let quiet = scheduler_quiet(&sched);
        sched.env.vm_registries.msacc_enabled.store(false, Relaxed);
        assert!(
            !quiet,
            "an active msacc observer must break the batch (not quiet)"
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
        let mod_name = atoms.intern(name).expect("intern module");
        let func = atoms.intern("run").expect("intern run");
        let ok_idx = atoms.intern("ok").expect("intern ok");
        let instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::LoopRec {
                fail: Label(2),
                dst: Register::X(0),
            },
            Instruction::RemoveMessage,
            Instruction::Move {
                src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::atom_indexed(
                    ok_idx,
                ))),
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
            mod_name,
            vec![FunctionIr {
                name: func.clone(),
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
        let pid = sched.spawn(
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
        sched.kernel.with_resident(pid, |p| p.status.clone())
    }

    fn reductions_of(sched: &Scheduler, pid: &DreamPid) -> u64 {
        sched.kernel.with_resident(pid, |p| p.reductions).unwrap_or(0)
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
        let suspender = sched.process_table_mut().spawn(SpawnOpts::default());
        let requester = sched.process_table_mut().spawn(SpawnOpts::default());

        assert_eq!(sched.kernel.with_resident_ops(|residents| residents.suspend_target(&suspender, &target)), 1);
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));

        let queued = sched.kernel.with_resident_ops(|residents| {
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
        sched.drain_table_signal_wakeups();

        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert!(
            !sched.pool.is_in_queue(&target),
            "a served system task must not publish the suspended task"
        );
        assert!(
            !sched.kernel.has_pending_self_system_task(),
            "the parked serve must consume the system-task one-shot it armed"
        );
        sched
            .kernel
            .with_resident(&target, |target_proc| {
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
            .kernel
            .with_resident(&requester, |requester| requester.inbox.peek_all())
            .expect("requester is live");
        assert_eq!(replies, vec![expected_reply.clone()]);
        assert!(
            reductions_of(&sched, &target) > reds_before,
            "the collection's reduction cost is charged to the parked process"
        );

        // A second pass over the same resident must find nothing to serve.
        sched.service_suspended_process_signals(&target);
        let replies = sched
            .kernel
            .with_resident(&requester, |requester| requester.inbox.peek_all())
            .expect("requester is live");
        assert_eq!(replies, vec![expected_reply], "no double service");
    }

    /// An untrappable exit reaching a suspended parked process tears it down
    /// immediately: no resume, no bytecode, task and table entry both gone.
    #[test]
    fn suspended_fatal_exit_terminates_without_running_bytecode() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_kill_target");
        let suspender = sched.process_table_mut().spawn(SpawnOpts::default());
        assert_eq!(sched.kernel.with_resident_ops(|residents| residents.suspend_target(&suspender, &target)), 1);

        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        let from = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 999, 0, 0));
        sched
            .kernel
            .with_resident_mut(&target, |target| {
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
        sched.kernel.queue_wakeup(target.clone());
        sched.drain_table_signal_wakeups();

        assert!(
            !sched.kernel.contains_resident(&target),
            "a killed suspended process leaves the table without resuming"
        );
        assert!(sched.pool.get_task(&target).is_none());
        assert!(!sched.pool.is_in_queue(&target));
    }

    /// Trappable exits and monitor DOWNs fold into the suspended process's
    /// mailbox at their arrival slots, interleaved with ordinary messages in
    /// true arrival order, while the process stays `Suspended` and unpublished.
    #[test]
    fn suspended_trappable_signals_convert_in_arrival_order() {
        let mut sched = new_scheduler();
        let target = park_receiver(&mut sched, "svc_order_target");
        let suspender = sched.process_table_mut().spawn(SpawnOpts::default());
        let peer = sched.process_table_mut().spawn(SpawnOpts::default());
        let mref = sched
            .kernel
            .state()
            .identity_domain()
            .mint_ref([77, 0, 0])
            .expect("mint monitor ref");
        sched
            .kernel
            .with_resident_ops(|residents| residents.monitor(&target, &peer, mref.clone()))
            .expect("place target's monitor on the peer");
        sched
            .kernel
            .with_resident_mut(&target, |target| target.flags.trap_exit = true)
            .expect("target is live");
        assert_eq!(sched.kernel.with_resident_ops(|residents| residents.suspend_target(&suspender, &target)), 1);

        let die = Term::atom_indexed(sched.atom_table().intern("die").expect("intern"));
        let bye = Term::atom_indexed(sched.atom_table().intern("bye").expect("intern"));
        sched
            .kernel
            .with_resident_mut(&target, |proc| {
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
        sched.kernel.queue_wakeup(target.clone());
        sched.drain_table_signal_wakeups();

        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert!(!sched.pool.is_in_queue(&target));
        assert!(
            sched.kernel.take_pending_wakeups().is_empty(),
            "converting signals for a held process publishes no wake"
        );
        let mailbox = sched
            .kernel
            .with_resident(&target, |target| target.inbox.peek_all())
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
        let suspender = sched.process_table_mut().spawn(SpawnOpts::default());
        assert_eq!(sched.kernel.with_resident_ops(|residents| residents.suspend_target(&suspender, &target)), 1);

        assert!(sched.kernel.with_resident_ops(|residents| residents.send(&target, Term::from(1_i64))));
        assert_eq!(status_of(&sched, &target), Some(ProcessStatus::Suspended));
        assert!(
            !sched.kernel.has_pending_wakeups(),
            "delivery under the hold must not queue a wake"
        );

        assert_eq!(
            sched.kernel.with_resident_ops(|residents| residents.resume_target(&suspender, &target)),
            Some(0)
        );
        assert_eq!(
            sched.kernel.pending_wakeup_nominations(),
            std::slice::from_ref(&target),
            "the last resume queues exactly one wake"
        );

        sched.drain_table_signal_wakeups();
        assert!(sched.pool.is_in_queue(&target));
        assert_eq!(sched.pool.runnable_count(), 1);
        assert!(sched.kernel.take_pending_wakeups().is_empty());

        let slot = sched.run_one();
        assert!(
            matches!(slot, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &target),
            "the resumed receive consumes the retained message: {slot:?}"
        );
    }
}
