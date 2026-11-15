//! The `-s/-run/-S/-eval` shim and dynamic-distribution worker lane.

use super::on_demand::finish_on_demand_dist;
use super::*;

/// Bound for dynamic-distribution worker activation and applied quiescence.
///
/// The bridge applies the same bound independently to endpoint acknowledgements
/// and the VM-wide scheduler fence. The CLI owner never waits indefinitely for
/// a worker which has stopped driving control work.
pub(super) const DYNAMIC_DIST_TRANSITION_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

pub(super) const DYNAMIC_DIST_PRIMARY_SLOT_QUANTUM: usize = 64;

pub(super) struct DynamicDistPrimaryCadence {
    slots_until_check: usize,
}

impl DynamicDistPrimaryCadence {
    pub(super) fn new() -> Self {
        Self {
            slots_until_check: 0,
        }
    }

    pub(super) fn check_due(&self) -> bool {
        self.slots_until_check == 0
    }

    pub(super) fn complete_primary_slot(&mut self) {
        self.slots_until_check = if self.slots_until_check == 0 {
            DYNAMIC_DIST_PRIMARY_SLOT_QUANTUM - 1
        } else {
            self.slots_until_check - 1
        };
    }
}

/// Owner-visible state for the dormant dynamic-distribution worker lane.
///
/// Worker loops distinguish a normal non-distributed VM, activation commands,
/// active serving, quiescence, and terminal teardown.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DynamicDistWorkerPhase {
    Dormant = 0,
    Activating = 1,
    Running = 2,
    Quiescing = 3,
    Terminal = 4,
}

impl DynamicDistWorkerPhase {
    fn from_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Dormant,
            1 => Self::Activating,
            2 => Self::Running,
            3 => Self::Quiescing,
            4 => Self::Terminal,
            _ => unreachable!("dynamic distribution worker phase is private and validated"),
        }
    }
}

/// CLI-owned control for the dynamic worker bridge.
///
/// The sibling-thread owner retains one clone for its lifetime. An activated
/// [`OnDemandDist`] retains another so network teardown cannot outrun worker
/// quiescence and the final primary drain.
#[derive(Clone)]
pub(super) struct DynamicDistWorkers {
    bridge: DistributionWorkerBridge,
    phase: Arc<std::sync::atomic::AtomicU8>,
    endpoint_notifies: Arc<Vec<Arc<tokio::sync::Notify>>>,
}

impl DynamicDistWorkers {
    fn phase(&self) -> DynamicDistWorkerPhase {
        DynamicDistWorkerPhase::from_raw(self.phase.load(std::sync::atomic::Ordering::Acquire))
    }

    fn set_phase(&self, phase: DynamicDistWorkerPhase) {
        self.phase
            .store(phase as u8, std::sync::atomic::Ordering::Release);
        self.wake_endpoints();
    }

    pub(super) fn begin_activation(&self) -> Result<(), String> {
        self.phase
            .compare_exchange(
                DynamicDistWorkerPhase::Dormant as u8,
                DynamicDistWorkerPhase::Activating as u8,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map(|_| self.wake_endpoints())
            .map_err(|raw| {
                format!(
                    "dynamic distribution worker lane is {:?}, not dormant",
                    DynamicDistWorkerPhase::from_raw(raw)
                )
            })
    }

    pub(super) fn restore_dormant(&self) {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Activating);
        self.set_phase(DynamicDistWorkerPhase::Dormant);
    }

    pub(super) async fn activate(
        &self,
        runtime: &mut DistributionRuntime,
        primary: &mut Scheduler,
    ) -> Result<(), String> {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Activating);
        let transition = self
            .bridge
            .activate(runtime, primary)
            .map_err(|error| format!("distribution worker activation failed: {error}"))?;
        let outcome = loop {
            if let Some(outcome) = transition.try_wait() {
                break outcome
                    .map_err(|error| format!("distribution worker activation failed: {error}"))?;
            }
            // Activation endpoints install identity before publishing their
            // first scheduler-owned operation batch. A full bounded FIFO
            // retains that batch and deliberately delays the endpoint ack.
            // Make capacity while polling the transition, but do not run a
            // BEAM slot until every sibling has acknowledged the live
            // identity and capability.
            runtime
                .drive_dynamic_worker_ops(primary)
                .await
                .map_err(|error| format!("distribution worker activation drain failed: {error}"))?;
            tokio::task::yield_now().await;
        };
        match outcome {
            DistributionWorkerTransitionOutcome::Activated(_) => {
                self.set_phase(DynamicDistWorkerPhase::Running);
                Ok(())
            }
            DistributionWorkerTransitionOutcome::Quiesced(_) => {
                Err("distribution worker activation returned quiescence".to_owned())
            }
            DistributionWorkerTransitionOutcome::IncarnationReset(_) => {
                Err("distribution worker activation returned incarnation reset".to_owned())
            }
        }
    }

    pub(super) fn begin_quiescence(
        &self,
    ) -> Result<dreamvm_node::DistributionWorkerTransition, String> {
        self.phase
            .compare_exchange(
                DynamicDistWorkerPhase::Running as u8,
                DynamicDistWorkerPhase::Quiescing as u8,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map_err(|raw| {
                format!(
                    "dynamic distribution worker lane is {:?}, not running",
                    DynamicDistWorkerPhase::from_raw(raw)
                )
            })?;
        self.wake_endpoints();
        self.bridge
            .quiesce()
            .map_err(|error| format!("distribution worker quiescence failed: {error}"))
    }

    pub(super) fn finish_quiescence_terminal(&self) {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Quiescing);
        self.set_phase(DynamicDistWorkerPhase::Terminal);
    }

    pub(super) fn finish_stop(&self) {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Quiescing);
        self.set_phase(DynamicDistWorkerPhase::Dormant);
    }

    pub(super) fn begin_incarnation_reset(
        &self,
    ) -> Result<dreamvm_node::DistributionWorkerTransition, String> {
        debug_assert_eq!(self.phase(), DynamicDistWorkerPhase::Quiescing);
        self.bridge
            .reset_incarnation()
            .map_err(|error| format!("distribution worker incarnation reset failed: {error}"))
    }

    pub(super) fn fail_terminal(&self) {
        self.set_phase(DynamicDistWorkerPhase::Terminal);
    }

    fn wake_endpoints(&self) {
        for notify in self.endpoint_notifies.iter() {
            notify.notify_one();
        }
    }
}

/// The N-1 sibling scheduler threads assembled before synchronous `-eval`,
/// `-run`, or `-s` execution at `+S N`.
///
/// The threads keep the final scheduler topology and cross-scheduler control
/// lanes live across the boot-to-serving transition. They are wound down only
/// at final shutdown by [`ShimSiblings::shutdown`].
///
/// Inert (all fields empty) at `N == 1`, on the distributed path, or when the
/// shim requested halt (the siblings were already torn down).
pub(super) struct ShimSiblings {
    /// Stop flag shared with every sibling thread (set to wind them down).
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Each sibling's cross-scheduler inbox notify, poked on shutdown so a sibling
    /// parked in `park_for_io` wakes immediately and observes `stop`.
    inbox_notifies: Vec<std::sync::Arc<tokio::sync::Notify>>,
    /// The running sibling thread join handles.
    handles: Vec<std::thread::JoinHandle<StoppedRuntimeObservation>>,
    /// Dynamic-distribution bridge for the exact scheduler set these threads
    /// own. Absent at `N == 1`.
    dynamic_dist: Option<DynamicDistWorkers>,
}

impl ShimSiblings {
    /// An inert handle (no siblings) -- the N=1 / dist / halt case.
    pub(super) fn none() -> Self {
        ShimSiblings {
            stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inbox_notifies: Vec::new(),
            handles: Vec::new(),
            dynamic_dist: None,
        }
    }

    /// Whether any sibling threads are running.
    pub(super) fn is_active(&self) -> bool {
        !self.handles.is_empty()
    }

    pub(super) fn dynamic_dist(&self) -> Option<&DynamicDistWorkers> {
        self.dynamic_dist.as_ref()
    }

    /// Wind the sibling threads down: set `stop`, poke every inbox notify so a
    /// parked sibling wakes and returns, then join (bounded -- a genuinely wedged
    /// sibling must not hang shutdown, so on the deadline we detach and let process
    /// exit reap it).
    pub(super) fn shutdown_in_place(&mut self, observations: &mut Vec<StoppedRuntimeObservation>) {
        use std::sync::atomic::Ordering;
        if let Some(dynamic_dist) = &self.dynamic_dist {
            dynamic_dist.set_phase(DynamicDistWorkerPhase::Terminal);
        }
        self.stop.store(true, Ordering::Relaxed);
        for n in &self.inbox_notifies {
            n.notify_one();
        }
        let join_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        for h in std::mem::take(&mut self.handles) {
            while !h.is_finished() && std::time::Instant::now() < join_deadline {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            if h.is_finished()
                && let Ok(observation) = h.join()
            {
                observations.push(observation);
            }
        }
    }

    pub(super) fn shutdown(mut self, observations: &mut Vec<StoppedRuntimeObservation>) {
        if let Some(dynamic_dist) = &self.dynamic_dist {
            debug_assert!(matches!(
                dynamic_dist.phase(),
                DynamicDistWorkerPhase::Dormant | DynamicDistWorkerPhase::Terminal
            ));
        }
        self.shutdown_in_place(observations);
    }
}

impl Drop for ShimSiblings {
    fn drop(&mut self) {
        if !self.handles.is_empty() {
            self.shutdown_in_place(&mut Vec::new());
        }
    }
}

/// Spawn the OS thread driving sibling scheduler `index + 2` (the primary is 1).
///
/// The thread is entered into the live tokio runtime so `park_for_io_public`
/// has a reactor, and loops over scheduler work until `stop` or the shared halt
/// is observed. With `dynamic` set it also drives the sibling's distribution
/// endpoint through the worker phases; without it the sibling always runs
/// ordinary slots and winds down on any final halt.
pub(super) fn spawn_sibling_scheduler(
    index: usize,
    mut sib: Scheduler,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: tokio::runtime::Handle,
    dynamic: Option<(DynamicDistWorkers, DistributionWorkerEndpoint)>,
) -> std::thread::JoinHandle<StoppedRuntimeObservation> {
    use dreamvm_sched::RunResult;

    let scheduler_number = index + 2;
    let accounting = sib
        .vm_registries()
        .memory_accounting
        .context(dreamvm_alloc::AllocationCategory::Other);
    std::thread::Builder::new()
        .name(format!("dreamvm-scheduler-{scheduler_number}"))
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            // Scheduler threads keep explicit thread caches for the origins
            // they allocate in; other threads use the cacheless path.
            dreamvm_alloc::use_thread_caches();
            accounting.with_scope(move || {
                let _guard = handle.enter();
                // #158: pin this scheduler thread to its assigned logical CPU
                // when a bind type (`+stbt` / `+sbt`) is set. No-op when unbound.
                let _affinity = dreamvm_sched::affinity::enter_scheduler_thread(
                    &sib.vm_registries(),
                    scheduler_number,
                );
                let (dynamic_dist, mut endpoint) = match dynamic {
                    Some((workers, endpoint)) => (Some(workers), Some(endpoint)),
                    None => (None, None),
                };
                let phase_now = || {
                    dynamic_dist
                        .as_ref()
                        .map_or(DynamicDistWorkerPhase::Dormant, DynamicDistWorkers::phase)
                };
                {
                    let mut sib = sib.drive_context();
                    loop {
                        if forced_scheduler_stop_requested(&stop, &sib) {
                            break;
                        }
                        // The distribution phase is a bounded VM transition fence,
                        // not a `schedulers_online` drive gate. During activation or
                        // quiescence the primary actively drains retained worker
                        // batches, and the bridge either reaches its next phase
                        // within the transition timeout or fails the VM closed.
                        // `Terminal` is entered only after final quiescence or
                        // immediately before fail-closed exit.
                        let phase = phase_now();
                        let mut run_ordinary_slot = match phase {
                            DynamicDistWorkerPhase::Dormant => true,
                            DynamicDistWorkerPhase::Terminal => false,
                            DynamicDistWorkerPhase::Activating
                            | DynamicDistWorkerPhase::Running
                            | DynamicDistWorkerPhase::Quiescing => {
                                let endpoint = endpoint.as_mut().expect("dynamic phase has endpoint");
                                match endpoint.drive(sib.scheduler_mut()) {
                                    Ok(DistributionWorkerEndpointDrive::Ready) => {
                                        phase == DynamicDistWorkerPhase::Running
                                            || (phase == DynamicDistWorkerPhase::Quiescing
                                                && endpoint.is_active())
                                    }
                                    Ok(DistributionWorkerEndpointDrive::Backpressured) => false,
                                    Err(error) => {
                                        if let Some(workers) = &dynamic_dist {
                                            workers.fail_terminal();
                                        }
                                        fail_closed_dynamic_distribution(format!(
                                            "scheduler {scheduler_number} could not drive its distribution endpoint: {error}"
                                        ));
                                    }
                                }
                            }
                        };
                        if !run_ordinary_slot {
                            // No alternate loop owns this scheduler. Pausing here is
                            // safe only because the primary makes bounded transition
                            // or FIFO progress while this endpoint retains no newly
                            // generated ordinary work.
                            if forced_scheduler_stop_requested(&stop, &sib) {
                                break;
                            }
                            sib.park_for_io_public(10);
                            continue;
                        }
                        // Pinned residency requires one complete local slot on every
                        // physical worker. `schedulers_online` remains reporting
                        // state until complete owner transfer exists.
                        let result = sib.run_one();
                        if phase != DynamicDistWorkerPhase::Dormant {
                            let endpoint = endpoint.as_mut().expect("dynamic phase has endpoint");
                            match endpoint.drive(sib.scheduler_mut()) {
                                Ok(DistributionWorkerEndpointDrive::Ready) => {}
                                Ok(DistributionWorkerEndpointDrive::Backpressured) => {
                                    run_ordinary_slot = false;
                                }
                                Err(error) => {
                                    if let Some(workers) = &dynamic_dist {
                                        workers.fail_terminal();
                                    }
                                    fail_closed_dynamic_distribution(format!(
                                        "scheduler {scheduler_number} could not publish distribution work: {error}"
                                    ));
                                }
                            }
                        }
                        if !run_ordinary_slot {
                            if forced_scheduler_stop_requested(&stop, &sib) {
                                break;
                            }
                            sib.park_for_io_public(10);
                            continue;
                        }
                        match result {
                            RunResult::ProcessCapacityWait(wait) => {
                                sib.park_for_process_capacity(wait);
                            }
                            RunResult::ResidentActionWait(_)
                            | RunResult::ProfileDeliveryWait
                            | RunResult::TraceLifecycleWait => {
                                if forced_scheduler_stop_requested(&stop, &sib) {
                                    break;
                                }
                                sib.park_for_io_public(10);
                            }
                            // An empty process batch can retain native work. Keep it
                            // on the busy cadence while preserving a bounded park for
                            // cross-scheduler signals and stop.
                            RunResult::Drained => {
                                if forced_scheduler_stop_requested(&stop, &sib) {
                                    break;
                                }
                                let wait = if sib.has_runnable_work() { 1 } else { 10 };
                                sib.park_for_io_public(wait);
                            }
                            // The Heart owner must keep serving until the primary
                            // finishes application shutdown and the retained stop.
                            RunResult::HaltRequested(_) if sib.has_pending_init_stop() => {}
                            // A sibling that observes the final shared halt winds
                            // down, unless an active dynamic node still owes worker
                            // quiescence.
                            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_)
                                if phase_now() == DynamicDistWorkerPhase::Dormant =>
                            {
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                stopped_runtime_observation(&sib)
            })
        })
        .expect("spawn sibling scheduler thread")
}

/// Run the OTP erl-shim flags with the final N-thread topology already live.
///
/// The shim drives the primary scheduler synchronously until the eval/run driver
/// process reaches a terminal state. At `N > 1` the sibling schedulers and their
/// control lanes already run on their final OS threads, so the boot-to-serving
/// handoff never rebuilds the topology.
///
/// At `N <= 1` it is byte-identical to a bare `run_erl_shim_flags` call: no
/// siblings are created and an inert handle is returned.
pub(super) fn run_erl_shim_flags_scaled(
    mut scheduler: Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    scheduler_counts: SchedulerCounts,
    on_demand_dist: &mut Option<OnDemandDist>,
) -> Result<(Scheduler, Option<u8>, ShimSiblings), DaemonError> {
    use dreamvm_sched::SchedulerSet;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let n = scheduler_counts.total;
    if n <= 1 {
        // Single-scheduler: no siblings to spawn -- byte-identical to the
        // pre-K-A synchronous shim path.
        let exit = run_erl_shim_flags(
            &mut scheduler,
            args,
            effective_vm_args,
            on_demand_dist,
            None,
        )?;
        return Ok((scheduler, exit, ShimSiblings::none()));
    }

    // Build one owned set so the worker bridge, scheduler routes, endpoint
    // assignments, and primary ReplyScope all come from the same assembly
    // object.
    let set = SchedulerSet::build_with_online(scheduler, n, scheduler_counts.online);
    let (bridge, endpoints) = DistributionWorkerBridge::new(&set, DYNAMIC_DIST_TRANSITION_TIMEOUT);
    let mut schedulers = set.into_schedulers();
    let mut scheduler = schedulers.remove(0);
    let siblings = schedulers;

    // Drive each sibling on its own OS thread, entered into the live tokio runtime
    // so `park_for_io_public`'s `block_on(sleep)` has a reactor. The thread loops
    // over scheduler work and parks while its fixed resident set is idle.
    let stop = Arc::new(AtomicBool::new(false));
    let handle = tokio::runtime::Handle::current();
    let inbox_notifies: Vec<Arc<tokio::sync::Notify>> = siblings
        .iter()
        .map(|s| s.scheduler_inbox_notify())
        .collect();
    let endpoint_notifies = Arc::new(inbox_notifies.clone());
    let dynamic_dist = DynamicDistWorkers {
        bridge,
        phase: Arc::new(std::sync::atomic::AtomicU8::new(
            DynamicDistWorkerPhase::Dormant as u8,
        )),
        endpoint_notifies,
    };
    let handles: Vec<std::thread::JoinHandle<StoppedRuntimeObservation>> = siblings
        .into_iter()
        .zip(endpoints)
        .enumerate()
        .map(|(i, (sib, endpoint))| {
            spawn_sibling_scheduler(
                i,
                sib,
                Arc::clone(&stop),
                handle.clone(),
                Some((dynamic_dist.clone(), endpoint)),
            )
        })
        .collect();

    let shim_siblings = ShimSiblings {
        stop,
        inbox_notifies,
        handles,
        dynamic_dist: Some(dynamic_dist),
    };

    // Run the shim synchronously on the primary while the final sibling topology
    // remains available for routed control work.
    let exit = match run_erl_shim_flags(
        &mut scheduler,
        args,
        effective_vm_args,
        on_demand_dist,
        shim_siblings.dynamic_dist(),
    ) {
        Ok(exit) => exit,
        Err(err) => {
            if let Some(distribution) = on_demand_dist.take() {
                tokio::task::block_in_place(|| {
                    finish_on_demand_dist(
                        distribution,
                        &mut scheduler,
                        &tokio::runtime::Handle::current(),
                    );
                });
            }
            shim_siblings.shutdown(&mut Vec::new());
            return Err(err);
        }
    };

    // Keep siblings alive after a halt result. An active dynamic node still
    // owes worker quiescence and its final primary drain before teardown.
    Ok((scheduler, exit, shim_siblings))
}

/// Execute the OTP erl-shim flags (`-s`, `-run`, `-eval`) that were passed on
/// the command line or in the `--vm-args` file. These are OTP's "start own
/// processes" and "evaluate expression" boot instructions, analogous to the
/// `{s, ...}` / `{run, ...}` / `{eval, ...}` instructions OTP's `init.erl`
/// extracts from `parse_boot_args/1` and executes after the boot script.
///
/// Returns `Ok(None)` on normal completion, `Ok(Some(exit_code))` when
/// `erlang:halt/0,1,2` or `init:stop/0,1` was called during execution (the
/// caller must exit with that OS code), or `Err(DaemonError)` on failure.
///
/// ## Source order
///
/// OTP processes all three flag types in the order they appear on the command
/// line (init.erl § "Processes specified with -s or -run are finally started").
/// DREAM preserves that order: flags from `--vm-args` come first (the file
/// rung), then the inline `erl_flags` tokens.
///
/// ## Flags handled
///
/// | Flag                   | Action                                            |
/// |------------------------|---------------------------------------------------|
/// | `-s M`                 | `Apply(M, start, [])`                             |
/// | `-s M F`               | `Apply(M, F, [[]])`  (empty list, OTP convention) |
/// | `-s M F A1 A2 ...`     | `Apply(M, F, [[A1, A2, ...]])` (args as atom-list)|
/// | `-run M`               | `Apply(M, start, [])`                             |
/// | `-run M F`             | `Apply(M, F, [])`    (no args, OTP convention)    |
/// | `-run M F A1 A2 ...`   | `Apply(M, F, [A1, A2, ...])` (args as strings)    |
/// | `-noshell`             | No-op here (already in InitArgs; daemon has no    |
/// |                        | interactive shell to suppress).                    |
/// | `-eval Expr`           | `Apply(dreamvm_boot_driver, eval, [ExprBinary])`  |
///
/// ## `-eval`
///
/// `-eval Expr` is dispatched as
/// `Apply(dreamvm_boot_driver, eval, [ExprBinary])`. The helper runs the OTP
/// scan+parse+eval pipeline and re-raises failures like `init:start_it/1`;
/// `erl_eval:eval_str/1` cannot be used because it converts failures to an
/// ordinary `{error, String}` return that boot-script apply semantics discard.
/// `-eval` is also recorded in `init_args` so `init:get_argument(eval)`
/// answers correctly. See `run_erl_shim_inner` for the dispatch.
///
/// ## Interpreter execution
///
/// The dispatch mechanism is the same `BootExecutor::run` that `run_start_apps`
/// uses. `-s`, `-run`, and `-eval` always execute through the embedded BEAM
/// interpreter; a boot-executor failure fails the launch rather than skipping
/// a requested action.
pub(super) fn run_erl_shim_flags(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    on_demand_dist: &mut Option<OnDemandDist>,
    dynamic_dist: Option<&DynamicDistWorkers>,
) -> Result<Option<u8>, DaemonError> {
    let s_entries = collect_shim_entries(args, effective_vm_args)?;
    if s_entries.is_empty() {
        return Ok(None);
    }
    run_erl_shim_inner(
        scheduler,
        &s_entries,
        on_demand_dist,
        dynamic_dist,
        args.shutdown_time,
    )
}

/// Whether any `-s` / `-run` / `-S` / `-eval` entry will run after boot.
pub(super) fn startup_flags_follow(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<bool, DaemonError> {
    let entries = collect_shim_entries(args, effective_vm_args)?;
    Ok(!shim_entries_to_mfas(&entries)?.is_empty())
}

/// Collect the ordered stream of `-s` / `-run` / `-S` / `-eval` / `-noshell` flags from
/// both sources (vm.args file first, then inline `erl_flags`), preserving
/// inter-flag order. Shared by the synchronous shim ([`run_erl_shim_flags`], the
/// non-distributed path) and the deferred distributed runner
/// ([`spawn_erl_shim_flags_concurrent`], the distributed path).
pub(super) fn collect_shim_entries(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<Vec<(String, Vec<String>)>, DaemonError> {
    let mut s_entries: Vec<(String, Vec<String>)> = Vec::new(); // (kind, raw_args)

    let flags = args.effective_flags(effective_vm_args)?;
    if let Some(parsed) = &flags.vm_args {
        for flag in &parsed.flags {
            if matches!(
                flag.name.as_str(),
                "-s" | "-run" | "-S" | "-eval" | "-noshell"
            ) {
                s_entries.push((flag.name.clone(), flag.args.clone()));
            }
        }
    }
    for flag in &flags.inline.flags {
        if matches!(
            flag.name.as_str(),
            "-s" | "-run" | "++S" | "-eval" | "-noshell"
        ) {
            let kind = if flag.name == "++S" { "-S" } else { &flag.name };
            s_entries.push((kind.to_owned(), flag.args.clone()));
        }
    }

    Ok(s_entries)
}

/// Execute the collected `-s`/`-run`/`-S`/`-eval`/`-noshell` entries.
///
/// Returns `Ok(None)` when all entries ran without requesting a halt,
/// or `Ok(Some(exit_code))` when `erlang:halt` / `init:stop` fired during
/// execution (the caller must exit the process with that OS code).
///
/// ## `-eval` implementation
///
/// `-eval Expr` is dispatched as
/// `Apply(dreamvm_boot_driver, eval, [ExprBinary])`. The embedded helper mirrors
/// OTP `init:start_it/1`: it scans, parses, and evaluates directly so an
/// exception propagates out of the boot apply instead of being converted to
/// the successful `{error, String}` return of `erl_eval:eval_str/1`.
///
/// ## Halt propagation
///
/// If any of the dispatched expressions calls `erlang:halt/0,1,2` or
/// `init:stop/0,1`, the scheduler surfaces `RunResult::HaltRequested(code)`.
/// The BootExecutor converts this to `BootExecError::HaltRequested(code)`,
/// which this function converts to `Ok(Some(os_exit_code))`. The caller must
/// exit the process with that code rather than continuing to the idle/serve loop.
///
/// OTP reference: `init.erl::start_em/1` + `start_it/1` (the OTP equivalents
/// of this function); `erts/preloaded/src/init.erl` lines 1539-1590.
pub(super) fn run_erl_shim_inner(
    scheduler: &mut Scheduler,
    entries: &[(String, Vec<String>)],
    on_demand_dist: &mut Option<OnDemandDist>,
    dynamic_dist: Option<&DynamicDistWorkers>,
    shutdown_time_ms: Option<u64>,
) -> Result<Option<u8>, DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::{BootExecError, BootExecutor};

    let mfas = shim_entries_to_mfas(entries)?;
    if mfas.is_empty() {
        return Ok(None);
    }

    // Each entry is dispatched as a synchronous `Apply(M, F, Args)` on the boot
    // driver process: the driver runs them in source order, inline, exactly as
    // OTP's `init:start_em/1` evaluates each shim entry to completion before the
    // next. (The distributed path uses `spawn_erl_shim_flags_concurrent` instead,
    // which wraps each in `erlang:spawn/3` so the serve loop drives them.)
    let instructions: Vec<BootInstruction> = mfas
        .into_iter()
        .map(|(module, function, args)| {
            BootInstruction::Apply(ApplyEntry {
                module,
                function,
                args,
            })
        })
        .collect();

    let script = BootScript {
        name: "erl_shim_flags".into(),
        version: "1.0".into(),
        instructions,
    };

    // Install the on-demand `net_kernel:start` drain hook so a boot-eval
    // expression that calls `net_kernel:start/1,2` directly (the boot driver
    // traps inline) brings distribution up + resolves rather than hanging. The
    // hook captures `on_demand_dist` (handed back to the idle/serve loop so a
    // non-halting `-noshell` node keeps distribution) and the runtime handle
    // (the bring-up is async). On the daemon's own boot directives this code is
    // never reached -- only the `-eval`/`-s`/`-run` shim installs the hook.
    let handle = tokio::runtime::Handle::current();
    let net_kernel_start_queue = scheduler.net_kernel_start_queue();
    let net_kernel_stop_queue = scheduler.net_kernel_stop_queue();
    let mut idle_hook = move |sched: &mut Scheduler| {
        pump_on_demand_dist_boot(
            sched,
            on_demand_dist,
            dynamic_dist,
            &handle,
            &net_kernel_start_queue,
            &net_kernel_stop_queue,
        )
    };

    match BootExecutor::new(scheduler)
        .with_init_status_lifecycle()
        .with_idle_hook(&mut idle_hook)
        .run(&script)
    {
        Ok(()) => Ok(None),
        Err(BootExecError::HaltRequested(code)) => {
            // halt() / init:stop() was called during shim execution. This is
            // the normal exit path for `erl -noshell -eval 'halt().'` and
            // `erl -noshell -s init stop`. Map to the OS exit code and return
            // to the caller so it can exit the process cleanly without entering
            // the idle/serve loop.
            //
            // OTP correspondence: init.erl's `start_em` loop runs the exprs
            // then the system halts because `init:stop` sends `{stop, stop}`
            // to init, which calls `do_stop` -> `erl_prim_loader:stop` -> OS
            // exit. DREAM's halt-drain path surfaces the exit code here.
            let code = settle_cli_observed_halt(scheduler, shutdown_time_ms).unwrap_or(code);
            let os_code = halt_code_for_exit(code);
            daemon_enote!(
                "dreamvm daemon: halt requested during erl shim (code={code}, os={os_code})"
            );
            Ok(Some(os_code))
        }
        Err(e @ BootExecError::NodeTerminated(_)) => {
            // A non-`temporary` application's top process crashed mid-script and
            // the OTP `application_controller` (the `kernel` pid) stopped,
            // taking the node down. OTP's `init:terminate` -> `init:crash`
            // prints `Kernel pid terminated (application_controller) (Reason)`
            // and halts with OS exit code 1. Reproduce that observable here so
            // `dreamvm escript` / `dreamvm erl -run ...` match OTP, rather than
            // surfacing the generic boot-load error (exit 3) with a raw Rust
            // debug dump of the reason term.
            //
            // `BootExecError::NodeTerminated`'s Display already renders the full
            // `Kernel pid terminated (application_controller) (Reason)` line, so
            // print it verbatim. This is a node-halting event, not a launcher
            // usage error, so it goes to stderr unconditionally (OTP always
            // prints this line; the generic `error: ...` wrapper below would
            // mislabel it).
            //
            // OTP source: `erts/preloaded/src/init.erl::terminate/3` ->
            // `crash("Kernel pid terminated", [Name, Reason])` ->
            // `halt(halt_string(...))` (OS status 1).
            eprintln!("{e}");
            Ok(Some(1))
        }
        Err(
            ref e @ BootExecError::ApplyFailed {
                ref module,
                ref function,
                arity,
                ..
            },
        ) if module == "dreamvm_boot_driver" && function == "eval" && arity == 1 => {
            // OTP's init process re-raises an unhandled `-eval` exception and
            // terminates the emulator with status 1. The BEAM helper has
            // already printed the `Error! Failed to eval` diagnostic; keep the
            // launcher from wrapping this node-level failure as a usage/load
            // error with its generic exit status.
            daemon_enote!("dreamvm daemon: {e}");
            Ok(Some(1))
        }
        Err(e) => Err(DaemonError::load(format!("erl shim flag: {e}"))),
    }
}

/// Convert the collected `-s`/`-run`/`-S`/`-eval`/`-noshell` entries into the ordered
/// `(module, function, args)` MFAs they dispatch. `-noshell` produces nothing
/// (it is a flag, not an MFA). Shared by the synchronous shim
/// ([`run_erl_shim_inner`], which wraps each in `Apply(M, F, Args)`) and the
/// deferred distributed runner ([`spawn_erl_shim_flags_concurrent`], which
/// gives the ordered applies to one tracked boot driver), so the `-eval`
/// dot-terminator handling and the `-s`/`-run` argument shaping live in one
/// place.
pub(super) fn shim_entries_to_mfas(
    entries: &[(String, Vec<String>)],
) -> Result<Vec<ShimMfa>, DaemonError> {
    let mut mfas = Vec::new();

    for (flag, raw_args) in entries {
        match flag.as_str() {
            "-noshell" => {
                // No-op: already recorded in InitArgs; the daemon has no
                // interactive shell to suppress. `init:get_argument(noshell)`
                // answers `{ok, [[]]}` via the InitArgs the configure_init_args
                // pass already stored.
            }
            "-eval" => {
                // Dispatch through the embedded boot driver's direct evaluator.
                //
                // OTP reference: init.erl::start_it({eval, Bin}) calls
                //   erl_scan:string(Str) + erl_parse:parse_exprs(Tokens)
                //   -> erl_eval:exprs(Expr, erl_eval:new_bindings()).
                //
                // Unlike `erl_eval:eval_str/1`, which catches evaluation
                // exceptions and returns `{error, String}`, the helper follows
                // init and re-raises. That distinction is what makes an
                // unhandled `-eval` terminate the node with status 1.
                //
                // The expression string is joined from the raw_args tokens
                // (OTP's fold_eval_args accumulates multiple -eval tokens into
                // one expression; the parser has already done this for us via
                // the vm_args/erl_flags parse, so each entry here carries the
                // full expression for one -eval flag).
                //
                // Preserve the original expression bytes. The BEAM helper
                // performs OTP's token-level optional-dot insertion after
                // scanning; changing the binary here would also change the
                // exact `Error! Failed to eval:` diagnostic on failure.
                let expr = raw_args.join(" ");
                let expr_atom = erly_symbols::Atom::from_utf8(b"dreamvm_boot_driver")
                    .expect("dreamvm_boot_driver atom is ascii");
                let eval_atom = erly_symbols::Atom::from_utf8(b"eval").expect("eval atom is ascii");
                mfas.push((
                    expr_atom,
                    eval_atom,
                    vec![erly_etf::Term::Binary(expr.into_bytes())],
                ));
            }
            "-s" => {
                // -s M [F [A1 A2 ...]] -- M:F(ArgsAsList)
                // OTP: init.erl run_args_to_mfa / bs2as -> atoms.
                // With zero args: -s M -> M:start([])
                // With one arg:   -s M F -> M:F([])
                // With 2+ args:   -s M F A1 A2 -> M:F([[A1, A2]])
                mfas.extend(s_flag_to_mfa(raw_args)?);
            }
            "-run" => {
                // -run M [F [A1 A2 ...]] -- M:F(A1, A2, ...)
                // OTP: init.erl run_args_to_mfa / bs2ss -> charlist strings.
                // With zero args: -run M -> M:start()
                // With one arg:   -run M F -> M:F()
                // With 2+ args:   -run M F A1 A2 -> M:F([A1, A2]) as charlists
                mfas.extend(run_flag_to_mfa(raw_args)?);
            }
            "-S" => {
                // Command-line -S consumes the rest of argv and always calls
                // the selected function with one list of string arguments,
                // including an empty list when only M or M:F was supplied.
                mfas.push(terminal_s_flag_to_mfa(raw_args)?);
            }
            _ => {}
        }
    }

    Ok(mfas)
}

/// Spawn the deferred `-eval`/`-s`/`-run` shim MFAs on the DISTRIBUTED path, to
/// run CONCURRENTLY with the daemon serve loop (`run_until_signal`).
///
/// # Why concurrent, and why deferred to here
///
/// OTP brings `net_kernel` up from `-name`/`-sname` as part of kernel-app start,
/// BEFORE `init` runs any `-eval`/`-s`/`-run` MFA
/// (`erts/preloaded/src/init.erl::do_boot/3` runs the boot script, then
/// `start_em/1` runs the shim entries). DREAM brings native distribution up in
/// `run_node`'s dist block (qualify name -> `install_native_net_kernel_host` ->
/// `seed_node_alive(true)` -> bind the dist listener -> kernel startup); the
/// synchronous shim ([`run_erl_shim_flags`]) runs only on the non-distributed
/// path. On the distributed path the MFAs are dispatched HERE -- after that whole
/// block -- so an MFA observes `is_alive() = true`, `whereis(net_kernel) =/=
/// undefined`, and a `net_kernel:connect_node/1` that actually dials (the serve
/// loop services the parked connect), matching OTP.
///
/// One `dreamvm_boot_driver:run/1` process receives the complete apply script
/// and runs it alongside the serve loop. This keeps distribution available to
/// an MFA that parks on node work while preserving `init:start_em/1`'s strict
/// source ordering: each entry returns before the next starts. The runner
/// inherits the outer boot driver's `user` group leader, so `io:format` reaches
/// stdout exactly as it does on the synchronous path. A `halt()`/`init:stop`
/// surfaces through `run_until_signal`'s `HaltRequested` branch and exits the
/// process.
pub(super) fn spawn_erl_shim_flags_concurrent(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<Option<dreamvm_term::Pid>, DaemonError> {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_sched::BootExecutor;

    let entries = collect_shim_entries(args, effective_vm_args)?;
    let mfas = shim_entries_to_mfas(&entries)?;
    if mfas.is_empty() {
        return Ok(None);
    }

    // Start one ordered boot-driver runner without pumping it. The serve loop
    // drives it alongside distribution and tracks its exact pid, so a fatal
    // apply cannot disappear as an unobserved worker exception.
    //
    // Running the entries through `dreamvm_boot_driver` is load-bearing: its
    // `handle_apply` calls `apply(M, F, Args)`, exactly like the synchronous
    // shim. The interp's
    // call-dispatch intercepts (`dispatch_init` for `init:stop/0,1` and
    // `init:reboot/0`, and the other module intercepts) fire only on the
    // call/`apply` dispatch path. A bare spawned `M:F` entry would bypass them.
    // The single runner also preserves OTP's strict inter-entry ordering; in
    // particular ct_run's trailing `-s erlang halt` cannot overtake
    // `ct_run:script_start/0` and discard its help output.
    let instructions = mfas
        .into_iter()
        .map(|(module, function, args)| {
            BootInstruction::Apply(ApplyEntry {
                module,
                function,
                args,
            })
        })
        .collect();

    let script = BootScript {
        name: "erl_shim_flags_spawn".into(),
        version: "1.0".into(),
        instructions,
    };

    let runner = BootExecutor::start_concurrent_completing_init_status(scheduler, &script)
        .map_err(|e| DaemonError::load(format!("erl shim flag spawn: {e}")))?;

    daemon_note!(
        "dreamvm daemon: ordered erl-shim flags (-eval/-s/-run) started with dist serve loop"
    );
    Ok(Some(runner))
}

/// Build the MFA OTP builds for a `-s M [F [A1 A2...]]` entry.
///
/// OTP `init.erl::run_args_to_mfa/1` semantics (verified against OTP source):
///
/// ```erlang
/// run_args_to_mfa([M])         -> {b2a(M), start, []};      %% arity-0 call
/// run_args_to_mfa([M, F])      -> {b2a(M), b2a(F), []};     %% arity-0 call
/// run_args_to_mfa([M, F | A])  -> {b2a(M), b2a(F), [A]}.    %% arity-1 call, [atoms]
/// ```
///
/// The `map(bs2as/1, Args)` step converts each element in the outer args list
/// from binary to atom; for arity-0 calls `Args = []` so `map` is a no-op.
/// For arity-1 calls `Args = [[A1, A2, ...]]` so after `bs2as` conversion:
/// `apply(M, F, [[atom(A1), atom(A2), ...]])` -- a single atom-list argument.
///
/// - `-s M`         -> `apply(M, start, [])` i.e. `M:start()`    (arity 0)
/// - `-s M F`       -> `apply(M, F,     [])` i.e. `M:F()`        (arity 0)
/// - `-s M F A1...` -> `apply(M, F, [[atom(A1), ...]])` i.e. `M:F([atom(A1), ...])` (arity 1)
pub(super) fn s_flag_to_mfa(raw_args: &[String]) -> Result<Option<ShimMfa>, DaemonError> {
    use erly_etf::Term as EtfTerm;

    // `-s` with no tokens emits nothing. OTP's
    // `run_args_to_start_instructions([], _)` returns `[]`, so there is no
    // `{apply, M, F, A}` instruction for `init:start_em/1` to run.
    if raw_args.is_empty() {
        return Ok(None);
    }

    let module = shim_atom("-s", &raw_args[0])?;
    let function = match raw_args.get(1) {
        Some(name) => shim_atom("-s", name)?,
        None => erly_symbols::Atom::from_utf8(b"start").expect("static atom"),
    };

    // Extra args beyond M and F.
    let extra: &[String] = raw_args.get(2..).unwrap_or(&[]);

    if extra.is_empty() {
        // `-s M` and `-s M F`: arity-0 call -- no arguments at all.
        // OTP: run_args_to_mfa([M]) -> {M, start, []}
        //      run_args_to_mfa([M, F]) -> {M, F, []}
        // apply(M, F, []) dispatches M:F() with arity 0.
        Ok(Some((module, function, vec![])))
    } else {
        // `-s M F A1 A2...`: arity-1 call with a single atom-list argument.
        // OTP: run_args_to_mfa([M, F | A]) -> {M, F, [A]}
        //      then map(bs2as/1, [A]) = [bs2as(A)] = [[atom(A1), atom(A2), ...]]
        // apply(M, F, [[atom(A1), ...]]) dispatches M:F([atom(A1), ...]) with arity 1.
        let atom_list: Vec<EtfTerm> = extra
            .iter()
            .map(|s| shim_atom("-s", s).map(EtfTerm::Atom))
            .collect::<Result<_, _>>()?;
        let arg = EtfTerm::List {
            elements: atom_list,
            tail: Box::new(EtfTerm::Nil),
        };
        Ok(Some((module, function, vec![arg])))
    }
}

/// One `{Module, Function, Args}` shim entry, ready for `BootInstruction::Apply`.
pub(super) type ShimMfa = (erly_symbols::Atom, erly_symbols::Atom, Vec<erly_etf::Term>);

/// Convert one `-s` / `-S` command-line token into an atom, or report why not.
///
/// OTP converts these tokens with `init:b2a/1`, which is `list_to_atom/1`:
/// a token longer than the 255-character atom limit raises `system_limit`
/// inside `init:parse_boot_args/4` and the node never finishes booting.
/// Dropping the token instead would hand `M:F/1` a short argument list and run
/// the wrong call, so DREAM refuses the boot and names the token.
pub(super) fn shim_atom(flag: &str, token: &str) -> Result<erly_symbols::Atom, DaemonError> {
    erly_symbols::Atom::from_utf8(token.as_bytes()).map_err(|error| {
        DaemonError::usage(format!(
            "{flag} argument {token:?} is not a valid atom: {error}"
        ))
    })
}

/// Build the MFA OTP builds for a `-run M [F [A1 A2...]]` entry.
///
/// OTP `init.erl::bs2ss/1` converts each argument to a charlist string:
/// - `-run M`         -> `M:start()`        (no args at all)
/// - `-run M F`       -> `M:F()`            (no args at all)
/// - `-run M F A1...` -> `M:F([A1, A2, ...])` (args as charlist list)
///
/// Reference: `init.erl::run_args_to_mfa/1` with `bs2ss/1`.
pub(super) fn run_flag_to_mfa(raw_args: &[String]) -> Result<Option<ShimMfa>, DaemonError> {
    use erly_etf::Term as EtfTerm;

    // As for `-s`: no tokens means no instruction
    // (`run_args_to_start_instructions([], _) -> []`).
    if raw_args.is_empty() {
        return Ok(None);
    }

    let module = shim_atom("-run", &raw_args[0])?;
    let function = match raw_args.get(1) {
        Some(name) => shim_atom("-run", name)?,
        None => erly_symbols::Atom::from_utf8(b"start").expect("static atom"),
    };

    // For `-run M F A1 A2 ...` the args are passed as a list of charlists.
    // For `-run M` / `-run M F`, there are no args (OTP calls M:start() / M:F()).
    let args: Vec<EtfTerm> = if raw_args.len() >= 3 {
        let arg_strings: Vec<EtfTerm> = raw_args
            .get(2..)
            .unwrap_or(&[])
            .iter()
            .map(|value| etf_charlist(value))
            .collect();
        vec![EtfTerm::List {
            elements: arg_strings,
            tail: Box::new(EtfTerm::Nil),
        }]
    } else {
        vec![]
    };

    Ok(Some((module, function, args)))
}

pub(super) fn etf_charlist(value: &str) -> erly_etf::Term {
    use erly_etf::Term as EtfTerm;

    EtfTerm::List {
        elements: value
            .chars()
            .map(|codepoint| {
                let codepoint = codepoint as u32;
                if codepoint <= u8::MAX as u32 {
                    EtfTerm::SmallInteger(codepoint as u8)
                } else {
                    EtfTerm::Integer(codepoint as i32)
                }
            })
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

/// Build the terminal command-line `-S M [F [A1 A2...]]` MFA.
///
/// Unlike `-run`, `-S` consumes every remaining argv token and always calls
/// the selected function with one list of strings. With no explicit arguments
/// that list is empty: `-S M F` invokes `M:F([])`, not `M:F()`.
///
/// `-S` with no module at all is a usage error. OTP's `init:run_args_to_mfa/1`
/// has an explicit `[]` clause that prints "The -S option must be followed by
/// at least a module to start" and calls `halt()`. The erlexec frontend path
/// answers that shape before the VM is assembled (see
/// [`terminal_s_missing_module`], which reproduces OTP's message and exit
/// status). A `-S` reaching here came from a `vm.args` file, which the
/// frontend check does not read, so it is reported as a startup usage error
/// with the same diagnostic.
pub(super) fn terminal_s_flag_to_mfa(raw_args: &[String]) -> Result<ShimMfa, DaemonError> {
    use erly_etf::Term as EtfTerm;
    use erly_symbols::Atom;

    let Some(module) = raw_args.first() else {
        return Err(DaemonError::usage(
            "the -S option must be followed by at least a module to start, such as \
             `-S Module` or `-S Module Function` to start with a function",
        ));
    };
    let module = shim_atom("-S", module)?;
    let function = match raw_args.get(1) {
        Some(name) => shim_atom("-S", name)?,
        None => Atom::from_utf8(b"start").expect("static atom"),
    };
    let elements = raw_args
        .get(2..)
        .unwrap_or(&[])
        .iter()
        .map(|value| {
            let value = if value == "\\--" {
                "--"
            } else {
                value.as_str()
            };
            etf_charlist(value)
        })
        .collect();

    Ok((
        module,
        function,
        vec![EtfTerm::List {
            elements,
            tail: Box::new(EtfTerm::Nil),
        }],
    ))
}

/// Evaluate the OTP per-user startup file `$HOME/.erlang` on the lazy-load boot
/// path, matching OTP's default `erl`.
///
/// OTP's default boot script ends with `{apply, {c, erlangrc, []}}`, evaluated
/// by `init` during `do_boot` -- BEFORE `init:start_em/1` runs the
/// `-s`/`-eval`/`-run` command-line MFAs. `c:erlangrc/0` searches `$HOME` (then
/// the user-config basedir) and, for each `.erlang` it finds, opens it and
/// evaluates every term via `file:path_eval/2` -> `erl_eval:exprs/2`. An absent
/// file returns `{error, enoent}` silently; a parse/eval error is logged via
/// `error_logger` but does not abort boot (`lib/stdlib/src/c.erl::erlangrc/0` +
/// `f_p_e/2`).
///
/// DREAM's bare `daemon`/`erl` lazy-load path (no `--boot`) is the
/// OTP-default-`erl` equivalent, so it dispatches the same `c:erlangrc/0` here.
/// The stdlib `c`/`file`/`erl_eval` chain lazy-loads from the (embedded) code
/// path on first call through the interpreter's `error_handler` auto-load hook
/// -- the same mechanism the `-eval` shim relies on for `erl_eval` (see
/// [`run_erl_shim_inner`]).
///
/// The caller gates this on `!boot_script_ran`: a real OTP `.boot` already ends
/// with the erlangrc apply (run via `BootExecutor::run` inside `run_boot_script`),
/// and `-boot no_dot_erlang` (the Elixir family / erlc / escript) deliberately
/// omits it -- both cases set `--boot`, so this hook must not double-fire.
///
/// As in OTP, the boot driver's `handle_apply/3` discards the applied
/// return value (mirroring `init.erl::eval_script`), so the common absent-file
/// `{error, enoent}` is a no-op. Only a raised exception surfaces as a
/// `BootExecError`, which we log and swallow -- `.erlang` evaluation is never
/// allowed to abort boot.
pub(super) fn read_erlang_startup_file(
    scheduler: &mut Scheduler,
    boot_distribution: Option<&mut BootDistribution>,
) {
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use erly_symbols::Atom;

    let script = BootScript {
        name: "erlang_rc".into(),
        version: "1.0".into(),
        instructions: vec![BootInstruction::Apply(ApplyEntry {
            module: Atom::from_utf8(b"c").expect("c atom is ascii"),
            function: Atom::from_utf8(b"erlangrc").expect("erlangrc atom is ascii"),
            args: vec![],
        })],
    };

    if let Err(e) =
        run_boot_executor_with_distribution(scheduler, &script, boot_distribution, false)
    {
        tracing::warn!(
            "$HOME/.erlang evaluation via c:erlangrc/0 failed (non-fatal, boot continues): {e}"
        );
    }
}
