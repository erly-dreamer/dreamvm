//! The serve loops, signal-driven drain and halt settlement.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ServeRunObservation {
    Drained,
    ProcessCapacityWait(dreamvm_sched::ProcessCapacityWait),

    ResidentActionWait,

    ProfileDeliveryWait,
    Continue,
    Stop(u8),
}

/// Apply the serve loop's terminal-result policy to every scheduler drive
/// point, including custom-EPMD callback pumps.
pub(super) fn observe_serve_run_result(
    result: dreamvm_sched::RunResult,
    shim_runner: &mut Option<dreamvm_term::Pid>,
) -> ServeRunObservation {
    use dreamvm_sched::RunResult;

    match result {
        RunResult::ProcessCapacityWait(wait) => ServeRunObservation::ProcessCapacityWait(wait),

        RunResult::ResidentActionWait(_) => ServeRunObservation::ResidentActionWait,

        RunResult::ProfileDeliveryWait | RunResult::TraceLifecycleWait => {
            ServeRunObservation::ProfileDeliveryWait
        }
        RunResult::Drained => ServeRunObservation::Drained,
        RunResult::NodeTerminated(reason) => {
            daemon_enote!("dreamvm daemon: node terminated: {reason:?}");
            ServeRunObservation::Stop(1)
        }
        RunResult::HaltRequested(code) => {
            let os_code = halt_code_for_exit(code);
            daemon_enote!("dreamvm daemon: halt requested (init exit code={code}, os={os_code})");
            ServeRunObservation::Stop(os_code)
        }
        RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, _)
            if shim_runner.as_ref() == Some(&pid) =>
        {
            *shim_runner = None;
            ServeRunObservation::Continue
        }
        RunResult::Exited(pid, reason, _) if shim_runner.as_ref() == Some(&pid) => {
            daemon_enote!("dreamvm daemon: distributed erl-shim runner exited: {reason:?}");
            ServeRunObservation::Stop(1)
        }
        RunResult::Exception(pid, error) if shim_runner.as_ref() == Some(&pid) => {
            daemon_enote!("dreamvm daemon: distributed erl-shim runner failed: {error:?}");
            ServeRunObservation::Stop(1)
        }
        _ => ServeRunObservation::Continue,
    }
}

/// Callback scheduler pump that forwards every terminal serve-loop result.
pub(super) async fn pump_scheduler_until_tracked<F>(
    scheduler: &mut Scheduler,
    shim_runner: &mut Option<dreamvm_term::Pid>,
    fut: F,
) -> Result<F::Output, u8>
where
    F: std::future::Future,
{
    tokio::pin!(fut);
    loop {
        let batch = tokio::task::block_in_place(|| {
            let mut drive_ctx = scheduler.drive_context();
            for _ in 0..256 {
                match observe_serve_run_result(drive_ctx.run_one(), shim_runner) {
                    ServeRunObservation::ProcessCapacityWait(wait) => {
                        drive_ctx.park_for_process_capacity(wait);
                        return Ok(true);
                    }
                    ServeRunObservation::ResidentActionWait
                    | ServeRunObservation::ProfileDeliveryWait => {
                        drive_ctx.park_for_io_public(10);
                        return Ok(true);
                    }
                    ServeRunObservation::Drained => return Ok(true),
                    ServeRunObservation::Continue => {}
                    ServeRunObservation::Stop(code) => return Err(code),
                }
            }
            Ok(false)
        });
        let drained = batch?;
        if drained {
            // No runnable BEAM work: whatever `fut` awaits is off-VM, so
            // parking is right and re-running an empty scheduler would spin.
            tokio::select! {
                biased;
                out = &mut fut => return Ok(out),
                _ = tokio::time::sleep(std::time::Duration::from_millis(1)) => {}
            }
        } else {
            // The batch ran out before the scheduler did. On the custom-EPMD
            // dial path that queued work produces the callback reply `fut`
            // awaits, so sleeping would quantise the dial to 256 reductions
            // per millisecond. Yield to the reactor and run the next batch.
            tokio::select! {
                biased;
                out = &mut fut => return Ok(out),
                () = tokio::task::yield_now() => {}
            }
        }
    }
}

/// Pump BEAM cookie and EPMD callbacks during an outbound dial without losing
/// the original startup runner exit or VM-wide halt.
pub(super) async fn maybe_pump_dial_tracked<F: std::future::Future>(
    pump: bool,
    scheduler: &mut Scheduler,
    shim_runner: &mut Option<dreamvm_term::Pid>,
    fut: F,
) -> Result<F::Output, u8> {
    if pump {
        pump_scheduler_until_tracked(scheduler, shim_runner, fut).await
    } else {
        Ok(fut.await)
    }
}

/// Drive a non-distributed scheduler-only loop until shutdown.
///
/// Returns the OS exit code: 0 for clean SIGTERM/SIGINT shutdown or
/// `init:stop(0)`, N for `init:stop(N)`, 1 for `init:reboot/0` or
/// `NodeTerminated` (application crash).
///
/// Used by the dist-less single-daemon configuration: the Phase 6.3
/// substrate-gap bisection harness uses this to rule out dist as a
/// confounder.
///
/// `run_node_on_scheduler_thread` gives the node a dedicated non-Tokio thread
/// before its scheduler is constructed. This function keeps driving the primary
/// scheduler inline on that same thread while a Tokio worker task coordinates
/// signals and the shutdown deadline. Tokio's I/O workers therefore remain free,
/// and a fiber first-polled by a synchronous boot action never crosses threads.
pub(super) fn forced_scheduler_stop_requested(
    stop: &std::sync::atomic::AtomicBool,
    scheduler: &Scheduler,
) -> bool {
    let requested = stop.load(std::sync::atomic::Ordering::Acquire);
    if requested {
        // A forced stop is itself a VM-wide shutdown decision. Seal through
        // the same authority as orderly teardown before a stop-first loop exit
        // can bypass the begin-teardown branch.
        scheduler.begin_vm_shutdown();
    }
    requested
}

/// Consecutive passes of a serve loop that go round again, instead of waiting,
/// while only an outbound distribution head needs its next turn. A head that is
/// still pending after this many passes is waiting on its peer, so the loop
/// falls back to its timed wait.
const HEAD_SPIN_LIMIT: u32 = 64;

pub(super) async fn drive_scheduler_until_signal(
    mut scheduler: Scheduler,
    scheduler_counts: SchedulerCounts,
    shutdown_time_ms: Option<u64>,
    shim_siblings: ShimSiblings,
    boot_on_demand_dist: Option<OnDemandDist>,
    shutdown_signals: ShutdownSignals,
) -> u8 {
    use dreamvm_sched::{RunResult, SchedulerSet};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    // K-A: the `-eval`/`-run`/`-s` shim may have ALREADY built + spawned the N-1
    // sibling threads and wired this primary before the synchronous shim. Keep
    // those exact threads alive into the serve loop. Rebuilding the set here
    // would replace the routing topology already owned by running siblings.
    let n = scheduler_counts.total;
    let reused_siblings = shim_siblings.is_active();
    let dynamic_dist_workers = shim_siblings.dynamic_dist().cloned();

    // Multi-scheduler R6: build the N-scheduler set over the booted primary's
    // shared Arc<Environment>. At N=1 (the default) the set holds just the
    // primary, installs no cross-scheduler outbox, and leaves the runtime count
    // at 1. The drive loop below keeps its single-thread behavior.
    // At N>1 the set wires the cross-scheduler routing registry and sets the
    // runtime count to N, and we spawn one OS thread per scheduler: the primary
    // (index 0, holding the AC + boot fixtures) drives the authoritative
    // shutdown/halt handshake below; the siblings run a minimal run_one loop and
    // wind down via the shared halt cell (R5) + the stop flag.
    let (mut scheduler, siblings): (Scheduler, Vec<Scheduler>) = if reused_siblings {
        // The shim already built, wired, and spawned the siblings. Their handles
        // remain in `shim_siblings`, so no fresh siblings are returned here.
        (scheduler, Vec::new())
    } else if n <= 1 {
        let siblings = SchedulerSet::build_siblings_for_with_online(&mut scheduler, 1, 1);
        (scheduler, siblings)
    } else {
        let mut set_schedulers =
            SchedulerSet::build_with_online(scheduler, n, scheduler_counts.online)
                .into_schedulers();
        let primary = set_schedulers.remove(0); // primary = index 0
        (primary, set_schedulers) // siblings = the remaining N-1 (empty at N=1)
    };

    // Publish the scheduler's authoritative-read query sender so the SIGINT
    // break handler can round-trip the state-dump info keys (`p`/`i`/`l`/`d`/
    // `D`/`k`) to the scheduler thread (it cannot read the live tables
    // directly under ADR 0014). Set before the serve loop starts so a Ctrl+C
    // racing the handoff still finds a live sender. See `handle_break_signal`.
    set_break_query_sender(scheduler.substrate_query_sender());

    // -1 means "no halt requested yet"; i32 because HaltRequested carries i32.
    let halt_code = Arc::new(AtomicI32::new(i32::MIN));
    let halt_code_drive = Arc::clone(&halt_code);

    // Phase control:
    //   `begin_teardown` -- set by the async side after SIGTERM/SIGINT is received;
    //                       the scheduler loop calls `begin_shutdown_drain()` once
    //                       then keeps running to drain application teardown trees.
    //   `drive_done`     -- set by the scheduler loop when it exits for ANY reason
    //                       (clean drain, halt, node-terminated). The async side
    //                       polls this to detect completion.
    //   `stop_drive`     -- set after the teardown deadline expires; the drive
    //                       thread exits unconditionally on the next iteration.
    let begin_teardown = Arc::new(AtomicBool::new(false));
    let begin_teardown_drive = Arc::clone(&begin_teardown);
    let drive_done = Arc::new(AtomicBool::new(false));
    let drive_done_signal = Arc::clone(&drive_done);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_drive = Arc::clone(&stop);
    let handle = tokio::runtime::Handle::current();

    // The scheduler loop may override the deadline via the `kernel` env's
    // `shutdown_timeout` key (read inside `apply_kernel_shutdown_hooks`).
    // It communicates the effective deadline back to the async waiter via
    // this atomic: `u64::MAX` means "no override yet / use CLI value".
    //
    // OTP: `application_controller:terminate/2` reads
    // `application:get_env(kernel, shutdown_timeout)` and uses it as the
    // per-app drain timeout (`application_controller.erl:1271`).  DREAM
    // applies it here to the overall drain deadline when no `-shutdown_time`
    // CLI value was provided, giving operators equivalent control via the
    // kernel env.
    let effective_timeout_ms = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let effective_timeout_ms_drive = Arc::clone(&effective_timeout_ms);

    // `run_node_on_scheduler_thread` gives this loop a 32 MiB stack. Debug-build
    // interpreter recursion through apply_fun (Phoenix.Logger /
    // Inspect.Algebra) can exhaust a default thread stack.
    let net_kernel_start_queue = scheduler.net_kernel_start_queue();
    let net_kernel_stop_queue = scheduler.net_kernel_stop_queue();
    #[cfg(feature = "test-observability")]
    let code_service_observation = scheduler.code_service_observation();
    let drive_scheduler = move || {
        let _guard = handle.enter();
        // #158: this thread drives the primary scheduler (scheduler 1). Pin
        // it to its assigned logical CPU when a bind type (`+stbt` / `+sbt`)
        // is set; no-op when unbound.
        let _affinity =
            dreamvm_sched::affinity::enter_scheduler_thread(&scheduler.vm_registries(), 1);

        // Track whether we have already delivered teardown signals so we
        // call `begin_shutdown_drain` exactly once.
        let mut teardown_started = false;
        let mut dynamic_dist_cadence = DynamicDistPrimaryCadence::new();
        let mut head_spins = 0u32;
        let mut last_heads_retired = 0u64;

        // On-demand distribution. `None` until a BEAM `net_kernel:start`
        // brings it up; `Some` thereafter for the process lifetime. While
        // `None` the activation drain below is an empty-Vec no-op, so the
        // reduction batch stays byte-identical for code that never starts
        // distribution. Seeded from `boot_on_demand_dist` when a synchronous
        // boot-eval `net_kernel:start` already brought distribution up before
        // this loop took over -- the hand-off that keeps a non-halting
        // `-noshell` node distributed (matching OTP).
        let mut on_demand: Option<OnDemandDist> = boot_on_demand_dist;

        let finish = |code: Option<i32>,
                      observed_halt: bool,
                      on_demand: &mut Option<OnDemandDist>,
                      scheduler: &mut Scheduler| {
            let code = if observed_halt {
                settle_cli_observed_halt(scheduler, shutdown_time_ms)
                    .map(|final_code| halt_code_for_exit(final_code) as i32)
                    .or(code)
            } else {
                if scheduler.has_pending_init_stop() {
                    drain_on_signal_shutdown(scheduler, shutdown_time_ms);
                }
                code
            };
            scheduler.vm_registries().net_kernel_start_queue.close();
            if let Some(distribution) = on_demand.take() {
                finish_on_demand_dist(distribution, scheduler, &handle);
            }
            scheduler.vm_registries().net_kernel_stop_queue.close();
            scheduler.begin_vm_shutdown();
            if let Some(c) = code {
                halt_code_drive.store(c, Ordering::Relaxed);
            }
            drive_done_signal.store(true, Ordering::Release);
        };

        'drive: loop {
            if forced_scheduler_stop_requested(&stop_drive, &scheduler) {
                finish(None, false, &mut on_demand, &mut scheduler);
                break 'drive;
            }
            // Teardown phase: apply kernel env hooks once, then deliver
            // shutdown signals to app masters.  Hooks run before
            // `begin_shutdown_drain` so `shutdown_func` fires first (OTP
            // `application_controller:terminate/2` order) and the
            // effective deadline is published before the outer async
            // waiter reads it.
            if begin_teardown_drive.load(Ordering::Relaxed) && !teardown_started {
                // Stop external admission while accepted hooks and residents
                // finish. Their original term domain remains open until the
                // graceful drain completes or its deadline expires.
                scheduler.begin_cooperative_shutdown();
                if let Some(distribution) = on_demand.as_mut() {
                    handle.block_on(distribution.begin_shutdown());
                }
                let mut effective_ms = shutdown_time_ms;
                scheduler.apply_kernel_shutdown_hooks(&mut effective_ms);
                // Publish the (possibly overridden) deadline so the async
                // waiter can enforce it.  Use `u64::MAX - 1` to distinguish
                // "infinity explicitly confirmed" from "not yet written".
                let published = effective_ms.unwrap_or(u64::MAX - 1);
                effective_timeout_ms_drive.store(published, Ordering::Release);
                scheduler.begin_shutdown_drain();
                teardown_started = true;
            }
            // Drain pending `net_kernel:start` requests (usually empty --
            // one Mutex lock + mem::take of an empty Vec) and, once active,
            // drive one distribution serving step. None-guarded by
            // construction: code that never calls `net_kernel:start` leaves
            // the drain empty and `on_demand` None, so this whole block is
            // inert and the reduction batch below is byte-identical. This
            // adds an inert branch to the NON-daemon drive loop; it does NOT
            // touch the daemon serve loop (`run_until_signal`).
            drain_on_demand_stop_requests(
                &mut scheduler,
                &mut on_demand,
                &handle,
                &net_kernel_stop_queue,
            );
            for req in dreamvm_bif_erlang::drain_net_kernel_start_requests(&net_kernel_start_queue)
            {
                if let Some(dist) = on_demand.as_ref() {
                    // Preserve the exact supervisor that owns the existing
                    // distribution, including a concurrent start's reply.
                    let _ = req.reply.send(Err(
                        dreamvm_bif_erlang::NetKernelStartError::AlreadyStarted(
                            dist.net_kernel_pid.clone(),
                        ),
                    ));
                    continue;
                }
                match handle.block_on(bring_up_on_demand_dist(
                    &mut scheduler,
                    &req,
                    dynamic_dist_workers.as_ref(),
                )) {
                    Ok((dist, pid)) => {
                        on_demand = Some(dist);
                        let _ = req.reply.send(Ok(pid));
                    }
                    Err(e) => {
                        let _ = req
                            .reply
                            .send(Err(dreamvm_bif_erlang::NetKernelStartError::Failure(e)));
                    }
                }
            }
            if let Some(dist) = on_demand.as_mut() {
                // Listener and peer-pool service follow the ordinary outer
                // drive-loop cadence. In particular, an idle primary breaks
                // the slot batch below and services network ownership again
                // on the next outer pass instead of waiting for 64 slots.
                handle.block_on(service_inbound_listener(&mut dist.runtime));
                handle.block_on(drive_on_demand_dist_owner_step(dist, &mut scheduler));
                handle.block_on(service_inbound_listener(&mut dist.runtime));
            }
            {
                let mut drive_ctx = scheduler.drive_context();
                for _ in 0..1024 {
                    if forced_scheduler_stop_requested(&stop_drive, &drive_ctx) {
                        drop(drive_ctx);
                        finish(None, false, &mut on_demand, &mut scheduler);
                        break 'drive;
                    }
                    if dynamic_dist_cadence.check_due()
                        && let Some(dist) = on_demand.as_mut()
                    {
                        // The worker FIFO drains at most 64 batches here, and the
                        // run_one below always gives the primary a scheduler slot
                        // before another worker drain.
                        handle.block_on(drain_on_demand_dist_workers(
                            dist,
                            drive_ctx.scheduler_mut(),
                        ));
                    }
                    let result = drive_ctx.run_one();
                    dynamic_dist_cadence.complete_primary_slot();
                    match result {
                        RunResult::ProcessCapacityWait(wait) => {
                            drive_ctx.park_for_process_capacity(wait);
                            break;
                        }

                        RunResult::ResidentActionWait(_)
                        | RunResult::ProfileDeliveryWait
                        | RunResult::TraceLifecycleWait => {
                            drive_ctx
                                .park_for_io_public(on_demand_tick_wait(on_demand.as_ref(), 10));
                            break;
                        }
                        RunResult::Drained => {
                            // Primary-local runnable work is empty. Teardown is
                            // complete only after the shared live-set watch proves
                            // that sibling-owned application masters also exited.
                            if teardown_started
                                && cli_graceful_shutdown_complete(drive_ctx.scheduler_mut())
                            {
                                drop(drive_ctx);
                                finish(None, false, &mut on_demand, &mut scheduler);
                                break 'drive;
                            }
                            // An empty process batch can retain a native
                            // continuation that needs another scheduler turn.
                            // Keep that work on the bounded busy cadence. Truly
                            // idle work still parks for up to 10 ms, with socket
                            // deliveries waking it promptly. The cap also bounds
                            // stop checks and receive-timer firing.
                            // An outbound distribution head that needs its next
                            // turn is CPU work, not something to wait for: go
                            // round again at once. A head that stays stuck (a peer
                            // that stopped reading) falls back to the park below.
                            let head_pending = on_demand.as_ref().is_some_and(|dist| {
                                dist.runtime.node().selected_dist_outbound_pending()
                            });
                            let heads_retired = on_demand.as_ref().map_or(0, |dist| {
                                dist.runtime.node().selected_dist_heads_retired()
                            });
                            if !head_pending || heads_retired != last_heads_retired {
                                head_spins = 0;
                                last_heads_retired = heads_retired;
                            }
                            if head_pending && head_spins < HEAD_SPIN_LIMIT {
                                head_spins += 1;
                                break;
                            }
                            let max_wait_ms = if drive_ctx.has_runnable_work() { 1 } else { 10 };
                            drive_ctx.park_for_io_public(on_demand_tick_wait(
                                on_demand.as_ref(),
                                max_wait_ms,
                            ));
                            break;
                        }
                        RunResult::NodeTerminated(reason) => {
                            // Operational notice: an app crash triggered node
                            // termination.  Route through daemon_enote! so
                            // shell mode stays quiet by default (recoverable
                            // via DREAM_LOG=info); daemon operators see it on
                            // stderr as before.  OTP's erl prints nothing for
                            // this event on the interactive tty.
                            daemon_enote!("dreamvm daemon: node terminated: {reason:?}");
                            drop(drive_ctx);
                            finish(Some(1), false, &mut on_demand, &mut scheduler);
                            break 'drive;
                        }
                        RunResult::HaltRequested(code) => {
                            let os_code = halt_code_for_exit(code);
                            // Shell mode: `q().` halts on every clean exit;
                            // OTP's erl prints nothing here.
                            daemon_enote!(
                                "dreamvm daemon: halt requested (init exit code={code}, os={os_code})"
                            );
                            drop(drive_ctx);
                            finish(Some(os_code as i32), true, &mut on_demand, &mut scheduler);
                            break 'drive;
                        }
                        _ => {}
                    }
                }
            }
        }
        stopped_runtime_observation(&scheduler)
    };

    // Multi-scheduler R6: spawn one OS thread per SIBLING scheduler (none at
    // N=1). Each runs a minimal run_one loop, entered into the same tokio
    // runtime, with a BEAM_INTERP_STACK_SIZE stack -- the generalisation of the
    // single primary thread above. A sibling drains its cross-scheduler inbox
    // every slot (inside run_one), so cross-thread sends/signals to processes it
    // owns are delivered; it parks on `park_for_io` (which now also wakes on the
    // cross-scheduler inbox notify) when idle. Shutdown: a sibling exits when
    // `stop` is set OR the shared halt cell (R5) is published (its run_one poll
    // arms a local HaltDrain and surfaces HaltRequested). The primary thread
    // remains the authoritative shutdown/halt coordinator (it holds the AC);
    // siblings are detached like the primary (a wedged sibling must not hang
    // shutdown -- process exit reaps them).
    // Capture each sibling's inbox notify before its `Scheduler` moves into its
    // thread. On shutdown we poke these so a sibling parked in `park_for_io`'s
    // `block_on(tokio::time::sleep)` wakes immediately, re-checks `stop`, and
    // returns -- BEFORE the tokio runtime is dropped at the end of this stack.
    // Without the poke a sibling can still be inside that `block_on` when the
    // runtime's time driver shuts down, which makes the `sleep` poll panic with
    // "A Tokio 1.x context was found, but it is being shutdown" (one panic per
    // sibling, N-1 at `+S N`). The panics are teardown-only (the daemon is
    // already exiting) but write a crashdump each, so we wake-then-join cleanly.
    let sibling_inbox_notifies: Vec<Arc<tokio::sync::Notify>> = siblings
        .iter()
        .map(|s| s.scheduler_inbox_notify())
        .collect();
    let sibling_handles: Vec<std::thread::JoinHandle<StoppedRuntimeObservation>> = siblings
        .into_iter()
        .enumerate()
        .map(|(i, sib)| {
            spawn_sibling_scheduler(
                i,
                sib,
                Arc::clone(&stop),
                tokio::runtime::Handle::current(),
                None,
            )
        })
        .collect();

    let stop_shutdown = Arc::clone(&stop);
    let shutdown_task = spawn_daemon_future(async move {
        let mut shutdown_signals = shutdown_signals;

        // Wake on either a shutdown signal OR the scheduler loop finishing on
        // its own. The second arm covers `RunResult::HaltRequested` (the
        // shell's `q().` -> `init:stop/0` path) and `NodeTerminated`: without
        // it, a halt left the process alive until an external SIGTERM arrived
        // -- the REPL printed "halt requested" and hung. OTP correspondence:
        // `init:stop/0` terminates the emulator without any external signal.
        let shutdown_signal = tokio::select! {
            _ = shutdown_signals.recv() => true,
            _ = async {
                loop {
                    if drive_done.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
                }
            } => false,
        };
        if shutdown_signal {
            arm_forced_shutdown_signal(shutdown_signals);
        }

        // Drain pre-step: emit STOPPING=1 on $NOTIFY_SOCKET so systemd records the
        // pre-stop state before the -shutdown_time grace period begins.  No-op when
        // NOTIFY_SOCKET is unset (not under systemd).
        sd_notify_stopping();

        // Signal the scheduler loop to begin the teardown drain phase.
        begin_teardown.store(true, Ordering::Relaxed);

        // Wait for the scheduler loop to complete the teardown drain, bounded by
        // the effective deadline (CLI `-shutdown_time` or kernel env
        // `shutdown_timeout`, whichever the drive thread publishes first).
        //
        // OTP reference: `init.erl:shutdown_timer/1` reads the `-shutdown_time`
        // flag (defaulting to `infinity` when absent) and delivers `{Timer, timeout}`
        // to force-kill apps that did not respond to the shutdown signal in time.
        // When unset we wait indefinitely (matching the OTP `infinity` default).

        // Poll briefly for the scheduler loop to publish its effective deadline (set
        // inside `apply_kernel_shutdown_hooks`).  In practice this is
        // near-instantaneous; the poll is a backstop for the tiny window where
        // the async side wakes before the scheduler loop has written it.
        //
        // Use `tokio::time::sleep(...).await` rather than `std::thread::sleep` so
        // we yield cooperatively back to the tokio runtime instead of blocking the
        // worker thread for the whole sleep interval.
        let effective_deadline_ms: Option<u64> = {
            let mut published = u64::MAX;
            for _ in 0..100 {
                published = effective_timeout_ms.load(Ordering::Acquire);
                if published != u64::MAX {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            // `u64::MAX` = not yet written (the loop has not hit teardown yet,
            // unlikely given signal ordering, so fall back to CLI value).
            // `u64::MAX - 1` = "infinity" (no deadline from either source).
            match published {
                u64::MAX => shutdown_time_ms,
                x if x == u64::MAX - 1 => None,
                x => Some(x),
            }
        };
        let timeout_ms = effective_deadline_ms.unwrap_or(0);
        if timeout_ms > 0 {
            let deadline = tokio::time::Duration::from_millis(timeout_ms);
            let timed_out = tokio::time::timeout(deadline, async {
                // Poll for the scheduler loop to finish. The coordinator runs on
                // a Tokio worker while that loop owns the node thread.
                loop {
                    if drive_done.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
                }
            })
            .await;

            if timed_out.is_err() {
                // Deadline expired before the drain completed -- force-stop the
                // scheduler loop and proceed to hard exit, matching OTP's
                // `{init, shutdown_timeout}` behaviour (`init.erl:1049`).
                tracing::warn!(
                    shutdown_time_ms = timeout_ms,
                    "shutdown_time deadline expired; forcing hard exit \
                 (applications did not stop within {}ms)",
                    timeout_ms
                );
                stop_shutdown.store(true, Ordering::Relaxed);

                // A responsive scheduler observes `stop` on its next slot and
                // unwinds on this same thread. A BIF wedged inside one slot cannot
                // do that. The old split-thread lifecycle detached that scheduler
                // and let return-from-main reap it; now the scheduler thread owns
                // the whole node lifecycle, so preserve the hard-deadline contract
                // explicitly after a short unwind allowance.
                for _ in 0..100 {
                    if drive_done.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
                if !drive_done.load(Ordering::Acquire) {
                    daemon_enote!(
                        "dreamvm daemon: scheduler did not stop after shutdown deadline; forcing exit"
                    );
                    dreamvm_bif_erlang::prim_tty::force_restore_tty();
                    dreamvm_resources::process_exit::exit(EXIT_SUCCESS as i32);
                }
            }
        } else {
            // No deadline: wait for the scheduler loop to finish the teardown drain.
            // This matches OTP's `infinity` default for `-shutdown_time`.
            loop {
                if drive_done.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
            }
        }
    });

    // The scheduler was constructed and booted on this thread. Keep it here for
    // the serve phase while the task above handles signals and deadlines on a
    // Tokio worker. When the loop returns, every fiber is dropped on the same
    // thread that first polled it.
    #[cfg(feature = "test-observability")]
    let primary_observation = tokio::task::block_in_place(drive_scheduler);
    #[cfg(not(feature = "test-observability"))]
    tokio::task::block_in_place(drive_scheduler);
    shutdown_task
        .await
        .expect("scheduler shutdown coordinator task must not panic");

    #[cfg(feature = "test-observability")]
    let mut runtime_observations = vec![primary_observation];

    // Wind the sibling drive threads down (R6, none at N=1) BEFORE the tokio
    // runtime is dropped at the end of this stack. Set `stop`, then poke every
    // sibling's inbox notify so any sibling parked in
    // `park_for_io`'s `block_on(tokio::time::sleep)` wakes immediately and
    // returns instead of being caught inside that `block_on` when the runtime's
    // time driver shuts down (the teardown panic). Then join with a short bound:
    // a sibling that wakes returns within a slot; a genuinely wedged sibling (in
    // a runaway BIF) must not hang shutdown, so after the bound we stop waiting
    // and let process exit reap it -- the original detach posture, now only for
    // the wedged case rather than the common one.
    stop.store(true, Ordering::Relaxed);
    for n in &sibling_inbox_notifies {
        n.notify_one();
    }
    let join_deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    for h in sibling_handles {
        // Poll for the sibling to finish within the bound (cheap `is_finished`
        // checks; a woken sibling returns within a slot). A genuinely wedged
        // sibling (runaway BIF) must NOT hang shutdown, so once the deadline
        // passes we detach by dropping the handle (process exit reaps it) rather
        // than calling the blocking `join()`.
        while !h.is_finished() && std::time::Instant::now() < join_deadline {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if h.is_finished() {
            #[cfg(feature = "test-observability")]
            if let Ok(observation) = h.join() {
                runtime_observations.push(observation);
            }
            #[cfg(not(feature = "test-observability"))]
            let _ = h.join();
        }
        // else: drop(h) detaches -- left for process-exit reaping.
    }

    // K-A: wind down the shim-spawned siblings (the REUSE path). These ran the
    // `-eval`/`-run`/`-s` compute children and kept running into the serve loop;
    // tear them down with the same wake-then-bounded-join discipline (and BEFORE
    // the tokio runtime is dropped). Inert (empty handles) on the BUILD / N=1 / dist
    // paths -- there `shim_siblings` was already wound down or never populated.
    #[cfg(feature = "test-observability")]
    shim_siblings.shutdown(&mut runtime_observations);
    #[cfg(not(feature = "test-observability"))]
    shim_siblings.shutdown(&mut Vec::new());

    #[cfg(feature = "test-observability")]
    {
        if let Some(code_service) =
            crate::runtime_observation::take_complete_stopped_code_service_observation(
                n,
                &runtime_observations,
                code_service_observation,
            )
        {
            crate::runtime_observation::write_if_requested(n, &runtime_observations, code_service);
        }
    }

    // Return the exit code recorded by the scheduler loop, or 0 for clean signal.
    let stored = halt_code.load(Ordering::Relaxed);
    if stored == i32::MIN {
        EXIT_SUCCESS // clean SIGTERM/SIGINT
    } else {
        stored as u8
    }
}

/// Map an `init:stop/reboot` code to an OS exit code.
///
/// - `>= 0`: use directly as the OS exit code (capped to u8 range by Rust's
///   `ExitCode::from(u8)` in the caller).
/// - `-1` (reboot sentinel): exit with code 1 so heart / systemd restarts
///   the node.
pub(crate) fn halt_code_for_exit(code: i32) -> u8 {
    if code < 0 {
        1 // reboot sentinel -> exit 1 (restart signal for heart/systemd)
    } else {
        code as u8
    }
}

/// Whether every application process covered by graceful shutdown has exited.
///
/// A primary-local `Drained` result is insufficient at N>1 because a fixed
/// sibling owner can still hold an application master. The scheduler's watch
/// reads the VM-wide live set against the controller's exact master snapshot.
pub(super) fn cli_graceful_shutdown_complete(scheduler: &mut Scheduler) -> bool {
    !scheduler.graceful_shutdown_pending()
}

/// Deliver shutdown signals to every running application master, then drive
/// the scheduler until the drain completes or the `-shutdown_time` deadline
/// expires.
///
/// Called from both the distributed and non-distributed shutdown paths after
/// a clean SIGTERM/SIGINT is received.  For the non-distributed path the
/// scheduler is owned by the drive thread, so only `run_until_signal` (the
/// distributed path) calls this directly; the non-distributed path uses the
/// `begin_teardown` / `stop_drive` atomic handshake instead.
///
/// # OTP correspondence
///
/// `init.erl:shutdown_pids/4` sets a deadline from the `-shutdown_time` flag
/// (default: `infinity`) via `shutdown_timer/1`, then calls `shutdown/4`
/// which walks each kernel process and drives `shutdown_loop` waiting for
/// `{'EXIT', Pid, _}`.  When `{Timer, timeout}` fires instead, `throw(timeout)`
/// propagates and `kill_all_pids` force-kills every surviving process.
/// (`init.erl:981-987`, `1043-1050`).
pub(super) fn drain_on_signal_shutdown(scheduler: &mut Scheduler, shutdown_time_ms: Option<u64>) {
    drain_on_signal_shutdown_with_progress(scheduler, shutdown_time_ms, &mut |_| {});
}

pub(super) fn drain_on_signal_shutdown_with_progress(
    scheduler: &mut Scheduler,
    mut shutdown_time_ms: Option<u64>,
    progress: &mut impl FnMut(&mut Scheduler),
) {
    use dreamvm_sched::RunResult;
    use std::time::{Duration, Instant};

    // A selected stop announces shutdown before AC callbacks. Keep accepted
    // callback admission open until the retained Heart protocol completes.
    scheduler.begin_cooperative_shutdown();

    // Apply kernel env hooks: run shutdown_func (if configured) and update the
    // deadline from shutdown_timeout (if set and no CLI value was provided).
    //
    // OTP reference: `application_controller:terminate/2` (lines 1264-1280,
    // `lib/kernel/src/application_controller.erl`) reads
    // `application:get_env(kernel, shutdown_func)` and calls `catch M:F(Reason)`,
    // then reads `application:get_env(kernel, shutdown_timeout)` and uses it
    // as the per-app drain timeout.
    scheduler.apply_kernel_shutdown_hooks(&mut shutdown_time_ms);

    // Enqueue shutdown signals to all running application masters.  This is a
    // no-op when no applications are running (e.g. non-distributed mode with
    // no `--start` flag); the drain loop below returns when primary-local work
    // is drained and the shared application-master watch is empty.
    scheduler.begin_shutdown_drain();

    if scheduler.is_resident_store_empty() && cli_graceful_shutdown_complete(scheduler) {
        finish_cli_init_stop(scheduler);
        return; // nothing to drain
    }

    let deadline: Option<Instant> = shutdown_time_ms
        .filter(|&ms| ms > 0)
        .map(|ms| Instant::now() + Duration::from_millis(ms));

    loop {
        // Check deadline before each batch.
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            tracing::warn!(
                shutdown_time_ms = shutdown_time_ms.unwrap_or(0),
                "shutdown_time deadline expired; forcing hard exit \
                 (applications did not stop within {}ms)",
                shutdown_time_ms.unwrap_or(0)
            );
            finish_cli_init_stop(scheduler);
            return;
        }

        let mut batch_drained = false;
        {
            let mut drive_ctx = scheduler.drive_context();
            for _ in 0..1024 {
                progress(drive_ctx.scheduler_mut());
                match drive_ctx.run_one() {
                    RunResult::ProcessCapacityWait(wait) => {
                        drive_ctx.park_for_process_capacity(wait);
                    }

                    RunResult::ResidentActionWait(_)
                    | RunResult::ProfileDeliveryWait
                    | RunResult::TraceLifecycleWait => {
                        drive_ctx.park_for_io_public(10);
                        break;
                    }
                    RunResult::Drained => {
                        // Primary-local work is empty. A sibling application
                        // master may still be waiting on its own timer or ingress,
                        // so only the shared live-set watch can finish teardown.
                        batch_drained = cli_graceful_shutdown_complete(drive_ctx.scheduler_mut());
                        break;
                    }
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        drop(drive_ctx);
                        finish_cli_init_stop(scheduler);
                        return;
                    }
                    _ => {}
                }
            }
        }
        if batch_drained {
            finish_cli_init_stop(scheduler);
            return;
        }
        scheduler.park_for_io_public(1);
    }
}

// OTP init:stop sends the Heart EXIT only after application shutdown and
// waits for that exact kernel process. It has no independent Heart timer.
pub(super) fn finish_cli_init_stop(scheduler: &mut Scheduler) {
    while scheduler.has_pending_init_stop() {
        match scheduler.advance_init_stop_completion() {
            dreamvm_sched::InitStopCompletion::Complete(_) => return,
            dreamvm_sched::InitStopCompletion::Waiting => {}
        }
        match scheduler.run_one() {
            dreamvm_sched::RunResult::ProcessCapacityWait(wait) => {
                scheduler.park_for_process_capacity(wait);
            }
            dreamvm_sched::RunResult::Drained
            | dreamvm_sched::RunResult::ResidentActionWait(_)
            | dreamvm_sched::RunResult::ProfileDeliveryWait
            | dreamvm_sched::RunResult::TraceLifecycleWait => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
}

// Settle the same shared transaction that produced an observed halt. A sibling
// may have withdrawn the stop action to reserve an Immediate winner already.
// Its guard-free sealing callbacks must finish before we return that code.
pub(super) fn settle_cli_observed_halt(
    scheduler: &mut Scheduler,
    shutdown_time_ms: Option<u64>,
) -> Option<i32> {
    settle_cli_observed_halt_with_progress(scheduler, shutdown_time_ms, &mut |_| {})
}

pub(super) fn settle_cli_observed_halt_with_progress(
    scheduler: &mut Scheduler,
    shutdown_time_ms: Option<u64>,
    progress: &mut impl FnMut(&mut Scheduler),
) -> Option<i32> {
    let environment = scheduler.arc_environment();
    loop {
        if scheduler.has_pending_init_stop() {
            drain_on_signal_shutdown_with_progress(scheduler, shutdown_time_ms, progress);
        }
        if let Some((code, _)) = environment.halt_cell.get() {
            return Some(code);
        }
        if !environment.halt_cell.is_pending() {
            return None;
        }
        // No action remains during sealing. Do not run ordinary slots or
        // settle the old Drain code while the reserved winner is unpublished.
        std::thread::yield_now();
    }
}

/// Drive the unified single-scheduler node loop until a shutdown signal fires.
///
/// This is the event-driven node loop, not a polled tick: it interleaves BEAM
/// reductions (`scheduler.run_one`) with tokio dist accept/poll and the async-IO
/// completion path (socket readers + blocking-BIF trap driver tasks), without
/// busy-spinning when everything is idle.
///
/// Each iteration:
///  1. Drives the scheduler for a bounded batch of slots so BEAM processes make
///     progress (run reductions while runnable). `run_one` drains completed
///     blocking-BIF traps (K1), socket deliveries (A7), and fires timers (A4)
///     at the top of every slot, so async-IO completions are picked up here.
///  2. Drives the [`DistributionRuntime`]'s listener task. A handshake,
///     including TLS, runs to completion outside the scheduler budget and then
///     folds back into the single-threaded peer pool.
///  3. Polls every peer once, routing incoming dist traffic into ProcessState
///     and the resident Store. **This is also where the dist net-tick fires** (erly's
///     `poll_events` services ticks + the dead-peer deadline every call), so it
///     runs every iteration regardless of inbound traffic -- see the idle-wait
///     note below.
///  4. On a coarse timer, re-dials any
///     configured seed not currently in the pool, so a dropped mesh link heals
///     (the distributed-Elixir reconnect pattern). The boot dial happens once
///     before the loop.
///  5. Chooses how long to wait before the next iteration: when BEAM work
///     remains runnable (the batch did not drain) OR a blocking-BIF trap is
///     in flight, it yields briefly so trap/socket completions and reductions
///     interleave at low latency; when the node is genuinely idle (all
///     processes parked, no traps pending) it waits a full dist-poll tick.
///
/// # Net-tick on a fully-idle node (steady-state invariant)
///
/// Under Phoenix the steady state is FULLY IDLE: every BEAM process parked on
/// `accept`/`recv`, zero inbound traffic. The dist net-tick (~60s heartbeat that
/// stops peers declaring nodedown) is driven by `poll_all`. The idle wait below
/// is bounded by the original transport's next eligible tick deadline as well
/// as the ordinary socket re-poll cap. The loop wakes to run `poll_all` at
/// that deadline even without socket readiness. So three idle nodes keep
/// ticking and stay connected. Do not make `poll_all`/the tick event-driven on
/// inbound readiness, or idle nodes would spuriously nodedown each other.
///
/// The first SIGTERM/SIGINT leaves the loop for an orderly drain. Before that
/// drain begins, [`arm_forced_shutdown_signal`] makes a second signal terminate
/// immediately: a single signal means "drain", while insisting twice means
/// "stop now".
/// Returns the OS exit code: 0 for clean signal, 1 for application crash or
/// reboot, N for `init:stop(N)`.
pub(super) async fn run_until_signal(
    distribution: &mut DistributionRuntime,
    scheduler: &mut Scheduler,
    seeds: &[NodeName],
    shutdown_time_ms: Option<u64>,
    mut shutdown_signals: ShutdownSignals,
    mut shim_runner: Option<dreamvm_term::Pid>,
) -> u8 {
    use std::time::{Duration, Instant};

    // Bound the number of reduction slots driven per loop iteration so the dist
    // poll + shutdown check stay responsive even under a busy BEAM workload. A
    // batch this size is many reductions (each slot is a full LatencyPolicy
    // budget) yet returns control to the I/O legs promptly.
    //
    // The batch is sized large because the active-path yield is `yield_now`
    // (zero-delay), not a `sleep`: small batches would funnel the entire VM
    // through one cooperative-yield per ~hundred reductions, capping
    // throughput at the timer-wheel resolution. A real Phoenix request needs
    // millions of reductions, so the batch size matters.
    const SLOT_BATCH: usize = 4096;
    // Idle backstop used ONLY when there are zero connected peers (task #5
    // chunk 5).
    //
    // Scheduler wake signals unblock the idle select for internally-produced
    // events (a completed trap, a host reply, the receive timer, or a finished
    // module preparation) the moment they land.
    // But it does NOT cover raw INBOUND dist frames: it is fired only by
    // `poll_all` itself after a read, so a frame arriving on a peer socket while
    // the select is parked wakes nothing. With peers connected the idle arm
    // therefore re-polls on `idle_repoll` (below); this longer backstop is for
    // the genuinely peerless single node, which has no socket to poll and just
    // needs a coarse re-check (it still wakes promptly on shutdown / accept /
    // an internal notify).
    let idle_timeout = Duration::from_secs(5);
    // Idle re-poll cadence when peers ARE connected. Bounds how long an inbound
    // dist frame can sit unread in a peer's socket buffer while this loop is
    // parked idle. Matches `DreamNode::poll_all`'s per-peer read window so a
    // re-poll always reads whatever a peer has already delivered. See the
    // `idle_wait` comment in the loop's idle arm for the full rationale.
    let idle_repoll = Duration::from_millis(50);
    // Dist-inbox wake signal. Exposed by the scheduler (layer 7) so
    // `dreamvm-resources` (layer 5) stays sans-IO per ADR 0002.
    let dist_notify = scheduler.dist_inbox_notify();
    // General scheduler-inbox wake signal. Cross-scheduler messages and
    // off-thread module preparation both use this edge. The latter matters on
    // a peerless distributed node: without it, each autoload continuation can
    // wait for the five-second idle backstop before the scheduler applies the
    // prepared module.
    let scheduler_notify = scheduler.scheduler_inbox_notify();
    // Host effects and child lifecycle requests publish to this existing wake.
    let ingress_notify = scheduler.host_runtime_wake_notify();
    // Active-mode socket-delivery wake signal. A socket reader task that pushes
    // a `SocketMessage` (an `{active, once|true|N}` delivery to a parked
    // `receive {tcp, S, _}`) fires this so the idle select drains the delivery
    // promptly instead of waiting out the idle re-poll -- the wakeup seam that
    // unblocks timing-sensitive `{active, once}` protocols (ssh handshakes).
    // Mirrors `dist_notify`; same layer placement rationale (ADR 0002).
    let socket_notify = scheduler.socket_delivery_notify();
    // Seed reconnect cadence: re-dial dropped seeds on this interval. Coarse --
    // reconnect is a healing background concern, not a latency-critical path.
    // Comfortably under the net-tick interval so a healed link re-ticks promptly.
    let reconnect_interval = Duration::from_secs(2);

    // Last-seen dist poll error -- used to dedupe the warning print so a
    // peer continuously emitting the same close_notify-missing error
    // (acceptance-test teardown SIGTERMs the daemons; peers see dozens of
    // identical "peer closed connection without sending TLS close_notify"
    // messages) doesn't pollute the test output. We still print every
    // distinct error.
    let mut last_dist_warning: Option<String> = None;

    // Exit code to propagate when the loop exits for a reason other than
    // clean SIGTERM/SIGINT. `None` = clean signal (exit 0).
    let mut forced_exit_code: Option<u8> = None;

    // Dial configured seeds once on boot, announcing both the seeds reached and
    // those still unavailable. The periodic sweep retries them quietly.
    if !seeds.is_empty() {
        // Custom-`epmd_module` seeds resolve via BEAM callbacks; pump the
        // scheduler around the dial (see `maybe_pump_dial_tracked`). Default dials await
        // directly, unchanged.
        let pump = distribution.node().dial_requires_vm_progress();
        match maybe_pump_dial_tracked(
            pump,
            scheduler,
            &mut shim_runner,
            distribution.node_mut().dial_seeds(seeds),
        )
        .await
        {
            Ok(outcome) => {
                for name in &outcome.connected {
                    daemon_note!("dreamvm daemon: connected to seed {name}");
                }
                for (name, err) in &outcome.failed {
                    daemon_note!(
                        "dreamvm daemon: seed {name} not yet reachable (will retry): {err}"
                    );
                }
            }
            Err(code) => forced_exit_code = Some(code),
        }
    }
    let mut next_reconnect = Instant::now() + reconnect_interval;
    let mut head_spins = 0u32;
    let mut last_heads_retired = 0u64;

    while forced_exit_code.is_none() {
        distribution.service_configured_net_kernel(scheduler).await;
        // 1. Drive a bounded batch of BEAM reductions. Stop early on Drained
        //    (nothing runnable), NodeTerminated (a permanent/transient app's
        //    master died -> the start-type policy takes the node down), or
        //    HaltRequested (init:stop/{0,1} or init:reboot/0 was called).
        //
        // Wrapped in `block_in_place` because the batch is pure synchronous
        // code on a tokio worker thread. Without the hint, the worker hangs
        // onto its IO-driver slice across the batch, starving the spawned
        // trap-driver tasks: `tls_listener_accept`, `gen_tcp:recv/send`, and
        // every other K1 trap that depends on mio readiness firing on time.
        // With the hint, tokio promotes a backup worker, the IO driver keeps
        // ticking, and trap futures complete promptly.
        let (drained, stop_code) = tokio::task::block_in_place(|| {
            let mut drive_ctx = scheduler.drive_context();
            let mut drained = false;
            let mut stop_code: Option<u8> = None;
            for _ in 0..SLOT_BATCH {
                match observe_serve_run_result(drive_ctx.run_one(), &mut shim_runner) {
                    ServeRunObservation::ProcessCapacityWait(wait) => {
                        drive_ctx.park_for_process_capacity(wait);
                        break;
                    }

                    ServeRunObservation::ResidentActionWait => {
                        drive_ctx.park_for_io_public(10);
                        break;
                    }

                    ServeRunObservation::ProfileDeliveryWait => {
                        drive_ctx.park_for_io_public(10);
                        break;
                    }
                    ServeRunObservation::Drained => {
                        drained = true;
                        break;
                    }
                    ServeRunObservation::Stop(code) => {
                        stop_code = Some(code);
                        break;
                    }
                    ServeRunObservation::Continue => {}
                }
                // Eager dist-link/unlink flush. A link/unlink BIF can only park
                // a `PendingDistLink` / `PendingDistUnlink` (the BIF layer is 6,
                // below the node at 9, so it has no connection handle). Break
                // out of the batch the moment one is parked so the post-batch
                // flush emits the `DOP_LINK` / `DOP_UNLINK_ID` this iteration,
                // not up to `SLOT_BATCH` slots later. Combined with the
                // links-before-sends flush order below, this gets the
                // `DOP_LINK` onto the n1->n2 wire ahead of any same-batch RPC
                // reply, matching OTP's in-BIF enqueue + port-task schedule
                // (`erts_dsig_send_link`, dist.c:1453, from `link_opt`,
                // bif.c:371). Without it the `DOP_LINK` can still be sitting in
                // the outbound buffer when a kill over a separate connection
                // arrives at the peer, so the target dies unlinked and no
                // reverse `DOP_EXIT` is sent. The check is two `Vec::is_empty`
                // reads; link/unlink BIFs are rare, so the early break costs at
                // most one slot of batch throughput.
                if drive_ctx.dist_outbox().has_pending_relationship_work() {
                    break;
                }
            }
            (drained, stop_code)
        });
        if let Some(code) = stop_code {
            forced_exit_code = Some(code);
            break;
        }

        service_inbound_listener(distribution).await;

        // Route scheduler-owned distribution work through the reusable node
        // drive step. Transport errors are non-fatal: one failed peer must not
        // stop the VM.
        match distribution
            .node_mut()
            .drive_scheduler_once(scheduler)
            .await
        {
            Err(error) => {
                let message = error.to_string();
                if last_dist_warning.as_ref() != Some(&message) {
                    eprintln!("warning: dist poll error: {message}");
                    last_dist_warning = Some(message);
                }
            }
            Ok(events) => {
                last_dist_warning = None;
                if events > 0 {
                    dist_notify.notify_one();
                }
            }
        }
        distribution.service_configured_net_kernel(scheduler).await;
        // A BEAM-side `Listen(false)` request is applied by the node drive
        // step. Reconcile it before waiting so a detached listener task cannot
        // keep accepting after the node has stopped.
        service_inbound_listener(distribution).await;
        // Periodically re-dial any seed not in the pool.
        //    Also re-dial any previously-connected non-seed peer that dropped
        //    (auto-reconnect after `net_tick_timeout` or clean disconnect).
        //    Newly-connected peers are announced; failed dials stay quiet (an
        //    unreachable peer during bring-up retries on the next sweep).
        if Instant::now() >= next_reconnect {
            // Custom-`epmd_module` re-dials resolve via BEAM callbacks; pump the
            // scheduler around them (see `maybe_pump_dial_tracked`). Default dials await
            // directly, unchanged.
            let pump = distribution.node().dial_requires_vm_progress();
            let quarantined: Vec<_> = scheduler
                .dist_spawn_cleanup_quarantined_peers()
                .into_iter()
                .map(|(peer, _)| peer)
                .collect();
            let eligible_seeds: Vec<_> = seeds
                .iter()
                .filter(|seed| !quarantined.contains(*seed))
                .cloned()
                .collect();
            if !eligible_seeds.is_empty() {
                let outcome = match maybe_pump_dial_tracked(
                    pump,
                    scheduler,
                    &mut shim_runner,
                    distribution.node_mut().dial_seeds(&eligible_seeds),
                )
                .await
                {
                    Ok(outcome) => outcome,
                    Err(code) => {
                        forced_exit_code = Some(code);
                        break;
                    }
                };
                for name in &outcome.connected {
                    daemon_note!("dreamvm daemon: connected to seed {name}");
                }
            }
            // Reconnect previously-connected non-seed peers when cluster seeds are configured
            // (growing backoff per peer, so a permanently-dead one is not re-dialed every sweep).
            // Single-node / unseeded daemons remain strictly demand-driven like OTP's net_kernel.
            if !seeds.is_empty() {
                let dropped = match maybe_pump_dial_tracked(
                    pump,
                    scheduler,
                    &mut shim_runner,
                    distribution
                        .node_mut()
                        .reconnect_dropped_excluding(Instant::now(), &quarantined),
                )
                .await
                {
                    Ok(outcome) => outcome,
                    Err(code) => {
                        forced_exit_code = Some(code);
                        break;
                    }
                };
                for name in &dropped.connected {
                    daemon_note!("dreamvm daemon: reconnected to {name}");
                }
            }
            next_reconnect = Instant::now() + reconnect_interval;
        }

        // 5. Choose the wait. When BEAM still has runnable work or a blocking
        //    BIF is parked awaiting its driver task, or an original outbound
        //    head needs its next bounded turn, cooperatively yield to
        //    the tokio runtime (no delay) so socket reader + trap driver
        //    tasks make progress between reduction batches. Otherwise the
        //    node is idle: block on the dist-poll tick (or the shutdown
        //    signal / a completed inbound handshake), not a spin.
        //
        // The zero-delay yield (vs. the prior `sleep(1ms)` active-wait) lifts
        // the per-iteration timer ceiling -- a busy request handler used to
        // funnel ~64 reductions per millisecond into a 1ms timer wakeup,
        // capping throughput at ~64k reductions/sec regardless of how fast
        // the scheduler ran. Phoenix request handling needs millions of
        // reductions per request, so the timer cap turned every GET into a
        // ~minutes operation that never completed inside the test budget.
        let busy = !drained
            || scheduler.has_runnable_work()
            || scheduler.has_pollable_traps()
            || distribution.node().selected_dist_outbound_pending();
        // An outbound distribution head advances one bounded turn per drive
        // call. When that is the only reason to loop again, the next turn is
        // pure CPU work and a timer wait only delays it: a tokio `sleep(1ms)`
        // costs about two milliseconds, and a message needs several turns.
        // Yield to the runtime instead, so the transport tasks still run, and
        // fall back to the timer once the head has failed to finish for a
        // while (a peer that stopped reading, say) so the loop cannot spin.
        let head_only = drained
            && !scheduler.has_runnable_work()
            && !scheduler.has_pollable_traps()
            && distribution.node().selected_dist_outbound_pending();
        let heads_retired = distribution.node().selected_dist_heads_retired();
        if !head_only || heads_retired != last_heads_retired {
            head_spins = 0;
            last_heads_retired = heads_retired;
        }
        if busy && head_only && head_spins < HEAD_SPIN_LIMIT {
            head_spins += 1;
            tokio::select! {
                biased;
                _ = shutdown_signals.recv() => break,
                _ = distribution.wait_listener_ready(), if distribution.listener_is_running() => {}
                () = tokio::task::yield_now() => {}
            }
        } else if busy {
            // 1ms sleep: a real wakeup window so spawned trap futures get
            // polled and mio readiness fires before the next reduction batch,
            // without spinning a core while work stays runnable. (tokio's
            // `yield_now` defers the wake until the worker has polled the IO
            // driver once, so it also lets readiness through, but it returns at
            // once and so cannot pace a long-running batch loop.)
            tokio::select! {
                biased;
                _ = shutdown_signals.recv() => break,
                _ = distribution.wait_listener_ready(), if distribution.listener_is_running() => {}
                _ = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
        } else {
            // Idle: no runnable BEAM work and no in-flight traps.
            // Wake on (in priority order):
            //   1. Shutdown signal -- break out of the loop.
            //   2. Completed inbound handshake -- reattach acceptor.
            //   3. Dist-inbox notify -- an internal dist/host/timer producer
            //      pushed events; loop immediately so run_one drains them.
            //   4. Scheduler-inbox notify -- cross-scheduler work or an
            //      off-thread module preparation completed; loop immediately
            //      so run_one applies it.
            //   5. Ingress notify: a host effect or child lifecycle request
            //      was published; loop immediately so run_one applies it.
            //   6. Socket-delivery notify: a socket reader task pushed an
            //      active-mode `SocketMessage` (an `{active, once|true|N}`
            //      delivery to a parked `receive {tcp, S, _}`); loop immediately
            //      so deliver_async_io_messages drains it. Unlike a raw inbound
            //      dist frame, this IS event-driven: the reader
            //      fires the notify the moment it buffers a read, so a parked
            //      idle scheduler does not wait out the re-poll -- the fix for
            //      the `{active, once}` stall that blocked ssh handshakes.
            //   7. Idle re-poll deadline: the wait that bounds how long an
            //      INBOUND dist frame can sit unread in a peer's socket buffer.
            //
            // Why arm 3 is NOT enough for inbound frames: `dist_notify` is
            // fired only by `poll_all` itself (after it reads n>0 events). A raw
            // frame arriving on a peer socket while this select is parked wakes
            // NOTHING -- the bytes sit in the kernel buffer until the next
            // `poll_all`, and `poll_events` is not cancel-safe so it cannot be a
            // select arm. So when peers are connected the re-poll deadline must
            // remain bounded by the dist poll window (50ms), and by any
            // earlier original tick deadline; otherwise a `gen_server:multi_call` /
            // `global:set_lock` round-trip stalls up to `idle_timeout` PER HOP
            // (two hops blew past the 8s RPC budget -> `global:register_name`
            // timed out, breaking cross-node `global` convergence).
            //
            // With zero connected peers there is nothing to poll, so the longer
            // `idle_timeout` backstop is used to keep a quiescent single node
            // from spinning while the event notifications still wake it promptly.
            let idle_wait = if distribution.node().nodes_connected().is_empty() {
                idle_timeout
            } else {
                idle_repoll
            };
            let idle_wait = distribution
                .node()
                .next_tick_deadline()
                .map(|deadline| idle_wait.min(deadline.saturating_duration_since(Instant::now())))
                .unwrap_or(idle_wait);
            tokio::select! {
                biased;
                _ = shutdown_signals.recv() => break,
                _ = distribution.wait_listener_ready(), if distribution.listener_is_running() => {}
                _ = dist_notify.notified() => {}
                _ = scheduler_notify.notified() => {}
                _ = ingress_notify.notified() => {}
                _ = socket_notify.notified() => {}
                _ = tokio::time::sleep(idle_wait) => {}
            }
        }
    }

    // Tokio retains its process-wide signal handler after the first stream is
    // dropped. Explicitly listen for the operator's second TERM/INT before any
    // teardown step that could block.
    if forced_exit_code.is_none() || scheduler.has_pending_init_stop() {
        arm_forced_shutdown_signal(shutdown_signals);
    }

    // Stop the listener before the scheduler drain. A pending accept is
    // cancelled and joined, so an idle node cannot hang here waiting for a peer
    // that may never arrive. Existing peer connections retain the registered
    // node identity through the grace period.
    if forced_exit_code.is_none() || scheduler.has_pending_init_stop() {
        distribution.begin_shutdown().await;
        tracing::info!("drain: dist listener closed; refusing new inbound connections");
    } else {
        distribution.abort_listener();
    }

    // Drain pre-step 2: emit STOPPING=1 on $NOTIFY_SOCKET so systemd records
    // the pre-stop state before the -shutdown_time grace period begins.  A
    // no-op when NOTIFY_SOCKET is unset (not under systemd).
    if forced_exit_code.is_none() || scheduler.has_pending_init_stop() {
        sd_notify_stopping();
    }

    // Graceful teardown drain (SIGTERM/SIGINT path only).
    //
    // When the loop exited because of a clean shutdown signal (not a
    // HaltRequested/NodeTerminated that already ran its own teardown sweep),
    // deliver shutdown signals to every running application master and then
    // drive the scheduler until the drain completes or the `-shutdown_time`
    // deadline expires.
    //
    // OTP reference: `init.erl:shutdown_pids/4` calls `shutdown_timer/1` to
    // set a deadline from the `-shutdown_time` flag (default: `infinity`),
    // then drives the drain loop and force-kills any app that did not exit
    // within the deadline (`init.erl:1048-1050`).
    if forced_exit_code.is_none() || scheduler.has_pending_init_stop() {
        // Use block_in_place so the tokio IO driver keeps ticking during
        // the teardown drain (same pattern as the main BEAM batch above).
        // Without it, a stubborn app's BIF trap futures could not progress.
        tokio::task::block_in_place(|| {
            let handle = tokio::runtime::Handle::current();
            drain_on_signal_shutdown_with_progress(scheduler, shutdown_time_ms, &mut |scheduler| {
                handle.block_on(distribution.service_configured_net_kernel(scheduler));
            });
        });
    }

    if let Some(code) = tokio::task::block_in_place(|| {
        let handle = tokio::runtime::Handle::current();
        settle_cli_observed_halt_with_progress(scheduler, shutdown_time_ms, &mut |scheduler| {
            handle.block_on(distribution.service_configured_net_kernel(scheduler));
        })
    }) {
        forced_exit_code = Some(halt_code_for_exit(code));
    }
    forced_exit_code.unwrap_or(EXIT_SUCCESS)
}

/// Settle a completed inbound handshake without blocking on an active one.
///
/// Returns whether a handshake actually settled. The boot idle hook reports
/// progress from this answer, and "the listener had nothing for us" is not
/// progress.
pub(super) async fn service_inbound_listener(distribution: &mut DistributionRuntime) -> bool {
    match distribution.service_listener().await {
        Some(InboundListenerEvent::Accepted(peer)) => {
            daemon_note!("dreamvm daemon: accepted inbound peer {peer}");
            true
        }
        Some(InboundListenerEvent::Rejected(error)) => {
            eprintln!("warning: inbound handshake failed: {error}");
            true
        }
        Some(InboundListenerEvent::TaskFailed(error)) => {
            eprintln!("error: inbound-accept task did not complete cleanly: {error}");
            true
        }
        Some(InboundListenerEvent::Stopped) | None => false,
    }
}
