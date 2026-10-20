//! On-demand `net_kernel:start` distribution.

use super::*;

// ---------------------------------------------------------------------------
// On-demand distribution via `net_kernel:start/1,2`
// ---------------------------------------------------------------------------

/// On-demand distribution state brought up by a BEAM `net_kernel:start` call.
///
/// Held by `drive_scheduler_until_signal` for the rest of the process lifetime
/// once a `net_kernel:start` activates it. The network runtime remains the sole
/// owner of the node, listener, peers, and EPMD lease. At `+S N` the optional
/// worker control belongs to the exact scheduler set which booted the VM.
pub(super) struct OnDemandDist {
    pub(super) runtime: DistributionRuntime,
    workers: Option<DynamicDistWorkers>,
    pub(super) net_kernel_pid: dreamvm_term::Pid,
    net_kernel_lifecycle: dreamvm_host_runtime::NetKernelHostLifecycle,
    listener_stopped: bool,
}

impl OnDemandDist {
    pub(super) async fn begin_shutdown(&mut self) {
        if !self.listener_stopped {
            self.runtime.begin_shutdown().await;
            self.listener_stopped = true;
        }
    }
}

/// Terminate the VM if dynamic distribution fails after identity publication.
///
/// Returning an ordinary error would leave BEAM code running with a registered
/// `net_kernel`, a public live identity, or a worker alias which no longer
/// describes the network owner.
pub(super) fn fail_closed_dynamic_distribution(message: String) -> ! {
    daemon_enote!("dreamvm daemon: fatal dynamic distribution state: {message}");
    dreamvm_bif_erlang::prim_tty::force_restore_tty();
    dreamvm_resources::process_exit::exit(1)
}

pub(super) fn fail_closed_on_demand_dist(
    mut distribution: OnDemandDist,
    handle: &tokio::runtime::Handle,
    message: String,
) -> ! {
    if let Some(workers) = &distribution.workers {
        workers.fail_terminal();
    }
    handle.block_on(distribution.begin_shutdown());
    handle.block_on(distribution.runtime.finish_shutdown());
    fail_closed_dynamic_distribution(message)
}

/// Drive the primary scheduler until every sibling distribution worker has
/// quiesced, failing the VM closed on any ownership error. Returns the
/// distribution handle for the caller's remaining shutdown steps.
pub(super) fn quiesce_dist_workers(
    mut distribution: OnDemandDist,
    workers: &DynamicDistWorkers,
    scheduler: &mut Scheduler,
    handle: &tokio::runtime::Handle,
) -> OnDemandDist {
    use dreamvm_sched::RunResult;

    let transition = match workers.begin_quiescence() {
        Ok(transition) => transition,
        Err(error) => fail_closed_on_demand_dist(distribution, handle, error),
    };
    loop {
        match transition.try_wait() {
            Some(Ok(DistributionWorkerTransitionOutcome::Quiesced(_))) => return distribution,
            Some(Ok(outcome)) => fail_closed_on_demand_dist(
                distribution,
                handle,
                format!("distribution worker quiescence returned {outcome:?}"),
            ),
            Some(Err(error)) => fail_closed_on_demand_dist(
                distribution,
                handle,
                format!("distribution worker quiescence failed: {error}"),
            ),
            None => {
                // The primary must apply its fence while sibling endpoints
                // publish their own final batches. A worker may be retaining
                // one final batch behind a full bounded FIFO, so make room
                // before the unconditional primary slot. Repeating the loop
                // therefore always places a primary boundary between drains.
                if let Err(error) =
                    handle.block_on(distribution.runtime.drive_dynamic_worker_ops(scheduler))
                {
                    fail_closed_on_demand_dist(
                        distribution,
                        handle,
                        format!("distribution worker quiescence drain failed: {error}"),
                    );
                }
                match scheduler.run_one() {
                    RunResult::ProcessCapacityWait(wait) => {
                        scheduler.park_for_process_capacity(wait);
                    }
                    RunResult::ResidentActionWait(_)
                    | RunResult::ProfileDeliveryWait
                    | RunResult::TraceLifecycleWait => {
                        scheduler.park_for_io_public(10);
                    }
                    RunResult::Drained => std::thread::yield_now(),
                    _ => {}
                }
            }
        }
    }
}

/// Quiesce sibling endpoints, drain their final operations, then release the
/// network runtime.
pub(super) fn finish_on_demand_dist(
    mut distribution: OnDemandDist,
    scheduler: &mut Scheduler,
    handle: &tokio::runtime::Handle,
) {
    use dreamvm_sched::RunResult;

    scheduler.vm_registries().net_kernel_start_queue.close();
    // Stop the original producer segment and auxiliary reply tasks. The child
    // relinquishes its producer credit before awaiting our stop reply.
    handle.block_on(distribution.net_kernel_lifecycle.stop());
    handle.block_on(distribution.begin_shutdown());
    let Some(workers) = distribution.workers.clone() else {
        handle.block_on(distribution.runtime.finish_shutdown());
        scheduler.vm_registries().net_kernel_stop_queue.close();
        return;
    };

    let mut distribution = quiesce_dist_workers(distribution, &workers, scheduler, handle);

    loop {
        if let Err(error) =
            handle.block_on(distribution.runtime.drain_quiesced_worker_ops(scheduler))
        {
            fail_closed_on_demand_dist(
                distribution,
                handle,
                format!("final distribution worker drain failed: {error}"),
            );
        }
        let final_halt = matches!(
            scheduler.arc_environment().halt_cell.get(),
            Some((_, dreamvm_sched::HaltKind::Immediate))
        );
        let pending = match distribution.runtime.quiesced_worker_ops_pending(scheduler) {
            Ok(pending) => pending,
            Err(error) => fail_closed_on_demand_dist(
                distribution,
                handle,
                format!("final distribution worker ownership failed: {error}"),
            ),
        };
        if !final_halt || !pending {
            break;
        }
        // Final halt withholds process dispatch while the original control
        // and fence consumers release receipt pressure on this same FIFO.
        match scheduler.run_one() {
            RunResult::ProcessCapacityWait(wait) => scheduler.park_for_process_capacity(wait),
            RunResult::ResidentActionWait(_)
            | RunResult::ProfileDeliveryWait
            | RunResult::TraceLifecycleWait => scheduler.park_for_io_public(10),
            _ => std::thread::yield_now(),
        }
    }
    workers.finish_quiescence_terminal();
    handle.block_on(distribution.runtime.finish_shutdown());
    scheduler.vm_registries().net_kernel_stop_queue.close();
}

/// Stop one restartable on-demand distribution incarnation.
///
/// Listener admission is the irreversible commit point. Any later ownership
/// failure terminates the VM rather than resuming BEAM code with partially
/// reset peers, aliases, or identity.
pub(super) fn stop_on_demand_dist(
    mut distribution: OnDemandDist,
    scheduler: &mut Scheduler,
    handle: &tokio::runtime::Handle,
) {
    handle.block_on(distribution.begin_shutdown());

    if let Some(workers) = distribution.workers.clone() {
        distribution = quiesce_dist_workers(distribution, &workers, scheduler, handle);
        if let Err(error) =
            handle.block_on(distribution.runtime.drain_quiesced_worker_ops(scheduler))
        {
            fail_closed_on_demand_dist(
                distribution,
                handle,
                format!("final distribution worker drain failed: {error}"),
            );
        }
    }

    // No ordinary primary or sibling BEAM slot can run after this point. Give
    // every primary-origin output class one final old-incarnation drive before
    // task admission closes and peers are reported down.
    if let Err(error) = handle.block_on(
        distribution
            .runtime
            .node_mut()
            .drive_scheduler_boot_once(scheduler),
    ) {
        fail_closed_on_demand_dist(
            distribution,
            handle,
            format!("final primary distribution drain failed: {error}"),
        );
    }

    if let Err(error) = distribution.runtime.fail_unpublished_dist_spawns(scheduler) {
        fail_closed_on_demand_dist(
            distribution,
            handle,
            format!("final unpublished distribution spawn cleanup failed: {error}"),
        );
    }

    let vm_regs = scheduler.vm_registries();
    if handle
        .block_on(tokio::time::timeout(
            std::time::Duration::from_secs(5),
            distribution.net_kernel_lifecycle.stop(),
        ))
        .is_err()
    {
        fail_closed_on_demand_dist(
            distribution,
            handle,
            "native net_kernel task fence timed out".to_owned(),
        );
    }
    let _ = vm_regs.connect_state.reset_distribution_incarnation();
    let _ = dreamvm_bif_erlang::lifecycle::drain_disconnect_requests_on(&vm_regs);
    let _ = dreamvm_bif_erlang::lifecycle::drain_node_flag_changes_on(&vm_regs);

    let peer_inbox = scheduler.dist_inbox_sender();
    let peers = distribution.runtime.node().nodes_connected();
    for peer in peers {
        if let Err(error) = handle.block_on(
            distribution
                .runtime
                .node_mut()
                .disconnect_and_fanout(&peer, &peer_inbox),
        ) {
            fail_closed_on_demand_dist(
                distribution,
                handle,
                format!("final peer distribution teardown failed: {error}"),
            );
        }
    }
    scheduler.reset_distribution_incarnation();
    // The original supervised child is awaiting this transport stop. Its
    // watcher completes that exact deferred close after our reply; never
    // terminate or await it recursively from this owner.

    if let Some(workers) = distribution.workers.clone() {
        let transition = match workers.begin_incarnation_reset() {
            Ok(transition) => transition,
            Err(error) => fail_closed_on_demand_dist(distribution, handle, error),
        };
        loop {
            match transition.try_wait() {
                Some(Ok(DistributionWorkerTransitionOutcome::IncarnationReset(_))) => break,
                Some(Ok(outcome)) => fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    format!("distribution worker incarnation reset returned {outcome:?}"),
                ),
                Some(Err(error)) => fail_closed_on_demand_dist(
                    distribution,
                    handle,
                    format!("distribution worker incarnation reset failed: {error}"),
                ),
                None => std::thread::yield_now(),
            }
        }
    }

    if let Err(error) = scheduler.set_dynamic_node_name_key(false) {
        fail_closed_on_demand_dist(
            distribution,
            handle,
            format!("dynamic node mode reset failed: {error}"),
        );
    }
    dreamvm_bif_erlang::lifecycle::reset_distribution_incarnation(&vm_regs);
    handle.block_on(distribution.runtime.finish_shutdown());
    if let Some(workers) = &distribution.workers {
        workers.finish_stop();
    }
}

/// Resolve the cookie for an on-demand `net_kernel:start` (no daemon config to
/// consult). Mirrors OTP `net_kernel`/`auth`: read `~/.erlang.cookie` if
/// present, otherwise mint the auto-generated default (`auth:init_cookie`).
/// An unreadable cookie file falls back to the empty authentication cookie,
/// retaining the existing startup fallback. This still uses the ordinary
/// challenge handshake and requires a peer with the same cookie.
pub(super) fn resolve_on_demand_cookie() -> String {
    erly_cookie::ensure_default()
        .map(|c| c.as_atom().as_str().to_owned())
        .unwrap_or_default()
}

pub(super) fn on_demand_child_is_current(
    scheduler: &Scheduler,
    request: &dreamvm_bif_erlang::NetKernelStartReq,
) -> bool {
    dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
        scheduler.host_op_sender(),
        request.child.clone(),
    )
    .is_ok_and(|effects| effects.generation() == request.generation)
}

/// Acquire transport for the original supervised native net-kernel child.
///
/// The real OTP wrapper has validated the live environment and normalized its
/// options. Acquire EPMD/listener resources before publishing native workers;
/// the original child receives readiness and its supervisor owns the public
/// return. No root process or replacement supervisor is installed here.
/// Locally minted values retain their original identity domain through the
/// committed node-name/creation snapshot.
pub(super) async fn bring_up_on_demand_dist(
    scheduler: &mut Scheduler,
    req: &dreamvm_bif_erlang::NetKernelStartReq,
    dynamic_dist: Option<&DynamicDistWorkers>,
) -> Result<(OnDemandDist, dreamvm_term::Pid), String> {
    // `erl -no_epmd` deliberately omits OTP's EPMD client. The launcher
    // accepts that mode while the VM remains unnamed, but a later
    // `net_kernel:start` must not quietly activate DREAM's EPMD-backed native
    // transport. Custom registrars provide their own discovery and transport.
    if scheduler.init_args().get("no_epmd").is_some() && req.registrar.as_str() == "erl_epmd" {
        return Err("nodistribution".to_owned());
    }

    if !on_demand_child_is_current(scheduler, req) || req.lifecycle.is_stopping() {
        return Err("nodistribution".to_owned());
    }

    // Qualify a bare node name with the local hostname (OTP
    // `net_kernel:create_name/3`). An explicit `name@host` is used verbatim.
    let node_name = if req.name.contains('@') {
        req.name.clone()
    } else {
        format!(
            "{}@{}",
            req.name,
            local_hostname_for_node(NodeNameMode::Short)
        )
    };

    // Prefer a cookie already seeded into this scheduler's store -- the
    // configured `-setcookie` / `ERL_COOKIE` / `dream.toml` value, seeded at boot
    // before the shim ran. OTP's `net_kernel:start` remembers the configured
    // cookie and authenticates with it; mirror that. Fall back to
    // `~/.erlang.cookie` (then a minted default) for a node started without an
    // explicit cookie. Read from the scheduler's `Arc<VmRegistries>` directly
    // (not the thread-current VM): this runs on the boot-pump thread, where the
    // thread-current VM is not reliably the scheduler's.
    let seeded_cookie =
        dreamvm_bif_erlang::lifecycle::get_default_cookie_for(&scheduler.vm_registries())
            .map_err(|error| error.to_string())?;
    let cookie = seeded_cookie.unwrap_or_else(resolve_on_demand_cookie);

    // EPMD: standard 127.0.0.1:4369, overridable via the OTP-standard
    // `ERL_EPMD_PORT` env (honoured by real `epmd`/`erl`, and what the
    // cbeam_peer differential uses to isolate a private epmd). Embed our own
    // (Auto: reuse an external epmd if one already answers, else bind
    // in-process) so the bring-up is self-contained -- the same posture the
    // daemon uses. A custom registrar owns discovery and skips EPMD daemon
    // acquisition.
    let epmd_port: u16 = std::env::var("ERL_EPMD_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4369);
    let configured_epmd_addr = SocketAddr::from(([127, 0, 0, 1], epmd_port));
    let is_custom_registrar = req.registrar.as_str() != "erl_epmd";
    let (epmd, epmd_addr) = if is_custom_registrar {
        (None, configured_epmd_addr)
    } else {
        let epmd = acquire_epmd(EpmdMode::Auto, configured_epmd_addr)
            .await
            .map_err(|e| format!("epmd bring-up failed: {e:?}"))?;
        let addr = epmd.address();
        (Some(epmd), addr)
    };

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(&node_name).map_err(|e| format!("invalid node configuration: {e}"))?,
        &cookie,
        scheduler.arc_atom_table(),
        epmd_addr,
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .map_err(|e| format!("invalid node configuration: {e}"))?
    .with_native_callback_handle(scheduler.native_callback_handle())
    .with_io_accounting(scheduler.io_accounting())
    .with_visibility(true)
    // Honour the resolved `+zdbbl` limit on the on-demand distribution
    // bring-up path too (task #105).
    .with_dist_buf_busy_limit(scheduler.dist_buf_busy_limit())
    // The tick time the caller asked `net_kernel:start` for, so the wire tick
    // matches what `net_kernel:get_net_ticktime/0` reports. Milliseconds, not
    // seconds: OTP's tick time is already rounded to a whole multiple of the
    // tick intensity by this point and need not be a whole number of seconds.
    .with_net_ticktime(std::time::Duration::from_millis(req.opts.net_ticktime_ms))
    .with_tick_intensity(req.opts.net_tickintensity)
    .map_err(|error| format!("invalid tick intensity: {error}"))?
    // Outgoing handshakes read the VM cookie store at dial time, so
    // `erlang:set_cookie/{1,2}` reaches the wire.
    .with_cookie_resolver(Arc::new(
        dreamvm_node::VmCookieResolver::new(scheduler.vm_registries()).with_auth_queries(
            scheduler.native_callback_handle(),
            scheduler.process_services().clone(),
        ),
    ));

    if is_custom_registrar {
        node = node
            .with_epmd_module(Some(req.registrar.as_str()))
            .with_caller_apply(req.caller_apply.clone());
    }

    // Listener and EPMD acquisition happen before any scheduler-visible
    // identity or `net_kernel` registration. A bind failure therefore leaves
    // the VM dormant.
    let listen_addr = SocketAddr::from(([0, 0, 0, 0], 0));
    let listen_result = if node.uses_custom_epmd_module() {
        pump_scheduler_until_tracked(scheduler, &mut None, node.listen(listen_addr))
            .await
            .map_err(|code| {
                format!("scheduler stopped (exit code {code}) while dist listen was pending")
            })?
    } else {
        node.listen(listen_addr).await
    };
    listen_result.map_err(|e| format!("dist listen failed: {e}"))?;

    let creation = node.node_creation();
    let mut runtime = DistributionRuntime::new(node, epmd);
    if dynamic_dist.is_some()
        && let Err(error) = runtime.bind_dynamic_workers(scheduler)
    {
        runtime.finish_shutdown().await;
        fail_closed_dynamic_distribution(format!(
            "dynamic distribution runtime did not bind to its scheduler set: {error}"
        ));
    }

    // During activation sibling schedulers drive bridge commands but no
    // ordinary BEAM slots. Requalify the original child before publication.
    if let Some(workers) = dynamic_dist
        && let Err(error) = workers.begin_activation()
    {
        runtime.finish_shutdown().await;
        fail_closed_dynamic_distribution(error);
    }
    // The actual OTP supervisor has already admitted this exact child. The
    // transport must not allocate a second root host or replace its identity.
    if !on_demand_child_is_current(scheduler, req) || req.lifecycle.is_stopping() {
        if let Some(workers) = dynamic_dist {
            workers.restore_dormant();
        }
        runtime.finish_shutdown().await;
        return Err("nodistribution".to_owned());
    }
    let child_pid = req.child.clone();
    let net_kernel_lifecycle = req.lifecycle.clone();
    scheduler
        .net_ticktime_state()
        .publish_stable(req.opts.net_ticktime_ms);

    // The listener committed the exact shared identity before it became
    // accept-capable. Publish the remaining BEAM-visible registries without
    // replacing the original child registration.
    let vm_regs = scheduler.vm_registries();
    dreamvm_bif_erlang::lifecycle::seed_default_cookie(&vm_regs, &cookie)
        .map_err(|error| error.to_string())?;
    dreamvm_bif_erlang::lifecycle::seed_node_alive(&vm_regs, true);
    dreamvm_bif_erlang::lifecycle::seed_live_node(&vm_regs, &node_name);
    dreamvm_bif_erlang::lifecycle::seed_node_creation(&vm_regs, creation);
    // The name domain the CALLER asked for. Without this a node made
    // distributed at runtime has no `-name`/`-sname` to read back, so
    // `net_kernel:longnames/0` would answer `ignored` for a live node and
    // `slave:start/3,5` would `exit(not_alive)` (`lib/stdlib/src/slave.erl`).
    dreamvm_bif_erlang::lifecycle::seed_node_name_domain(&vm_regs, Some(req.opts.longnames));
    // `dist_listen` / `hidden`, when the caller stated them. An absent option
    // leaves this node's boot-derived flag alone, matching OTP's fallback to
    // the `-dist_listen` / `-hidden` command-line arguments.
    dreamvm_bif_erlang::lifecycle::apply_net_kernel_start_node_flags(&vm_regs, &req.opts);
    let _ = scheduler.run_one();

    // The start reply is held until every worker installs the live capability
    // and shared identity. Any failure after publication is terminal.
    if let Some(workers) = dynamic_dist
        && let Err(error) = workers.activate(&mut runtime, scheduler).await
    {
        workers.fail_terminal();
        runtime.begin_shutdown().await;
        runtime.finish_shutdown().await;
        fail_closed_dynamic_distribution(error);
    }
    dreamvm_bif_erlang::lifecycle::seed_dynamic_distribution_stop_allowed(&vm_regs, true);

    daemon_note!(
        "dreamvm daemon: net_kernel:start brought up distribution \
         (node={node_name}, longnames={}, child {child_pid:?})",
        req.opts.longnames
    );

    Ok((
        OnDemandDist {
            runtime,
            workers: dynamic_dist.cloned(),
            net_kernel_pid: child_pid.clone(),
            net_kernel_lifecycle,
            listener_stopped: false,
        },
        child_pid,
    ))
}

pub(super) fn drain_on_demand_stop_requests(
    scheduler: &mut Scheduler,
    on_demand: &mut Option<OnDemandDist>,
    handle: &tokio::runtime::Handle,
    queue: &dreamvm_bif_erlang::NetKernelStopQueue,
) -> bool {
    let requests = dreamvm_bif_erlang::drain_net_kernel_stop_requests(queue);
    if requests.is_empty() {
        return false;
    }
    for request in requests {
        if let Some(distribution) = on_demand.take() {
            stop_on_demand_dist(distribution, scheduler, handle);
            let _ = request.reply.send(Ok(()));
        } else {
            let _ = request
                .reply
                .send(Err(dreamvm_bif_erlang::NetKernelStopError::NotFound));
        }
    }
    true
}

/// Extra drive steps one boot-hook pump takes while an outbound head still has
/// turns left.
const BOOT_HEAD_TURNS_PER_PUMP: u32 = 16;

/// Pump on-demand `net_kernel:start` work from the SYNCHRONOUS boot pump
/// ([`dreamvm_sched::BootExecutor`]'s drain hook), used by the non-daemon
/// `dreamvm erl` path so a `net_kernel:start/1,2` issued from a boot-eval
/// expression (`-eval`/`-s`/`-run`/escript) does not hang.
///
/// Mirrors the daemon serve loop's inline drain (`drive_scheduler_until_signal`,
/// the request drain plus distribution/listener steps) but
/// wraps the async bring-up/serve in [`tokio::task::block_in_place`]: this runs on
/// the `runtime.block_on(run_node(..))` thread (the boot pump is synchronous,
/// inside the outer `block_on`), where a bare `handle.block_on` would panic
/// (runtime-within-runtime). `block_in_place` hands the worker back to the tokio
/// pool while we block on the bounded bring-up (epmd register + listener bind) and
/// per-step serve, so the IO driver keeps ticking on the other worker threads.
///
/// Returns `true` when it drove any work (a request was answered, a peer
/// handshake settled, a worker batch drained, or a node step moved something),
/// so the [`dreamvm_sched::BootIdleHook`] caller naps and re-drives `run_one` to
/// resume the now-resolvable trap; `false` when there was nothing to do, so the
/// boot driver's own idle handling -- timers above all -- runs unchanged.
///
/// The answer preempts every later branch of that handling, including the one
/// that sleeps to a pending `receive ... after` deadline, so an idle node must
/// report `false`. Claiming progress merely because distribution is up turns
/// every such sleep into a poll.
pub(super) fn pump_on_demand_dist_boot(
    scheduler: &mut Scheduler,
    on_demand: &mut Option<OnDemandDist>,
    dynamic_dist: Option<&DynamicDistWorkers>,
    handle: &tokio::runtime::Handle,
    net_kernel_start_queue: &dreamvm_bif_erlang::NetKernelStartQueue,
    net_kernel_stop_queue: &dreamvm_bif_erlang::NetKernelStopQueue,
) -> bool {
    let mut progressed = false;
    if !net_kernel_stop_queue.is_empty() {
        progressed |= tokio::task::block_in_place(|| {
            drain_on_demand_stop_requests(scheduler, on_demand, handle, net_kernel_stop_queue)
        });
    }
    for req in dreamvm_bif_erlang::drain_net_kernel_start_requests(net_kernel_start_queue) {
        if let Some(dist) = on_demand.as_ref() {
            // The original distribution owner supplies the duplicate PID;
            // receiver-side name lookup is not a replacement authority.
            let _ = req.reply.send(Err(
                dreamvm_bif_erlang::NetKernelStartError::AlreadyStarted(
                    dist.net_kernel_pid.clone(),
                ),
            ));
            progressed = true;
            continue;
        }
        let result = tokio::task::block_in_place(|| {
            handle.block_on(bring_up_on_demand_dist(scheduler, &req, dynamic_dist))
        });
        match result {
            Ok((dist, pid)) => {
                *on_demand = Some(dist);
                let _ = req.reply.send(Ok(pid));
            }
            Err(e) => {
                let _ = req
                    .reply
                    .send(Err(dreamvm_bif_erlang::NetKernelStartError::Failure(e)));
            }
        }
        progressed = true;
    }
    if let Some(dist) = on_demand.as_mut() {
        progressed |= tokio::task::block_in_place(|| {
            let mut moved = handle.block_on(service_inbound_listener(&mut dist.runtime));
            moved |= handle.block_on(drain_on_demand_dist_workers(dist, scheduler));
            moved |= handle.block_on(drive_on_demand_dist_boot_step(dist, scheduler));
            // An outbound head advances one bounded turn per step and each
            // return to the boot executor costs a nap. The remaining turns are
            // CPU work, so take them here. Only routed events count as
            // progress: a head stuck on its peer must not read as the node
            // moving, or the executor would never report it wedged.
            let mut turns = 0;
            while turns < BOOT_HEAD_TURNS_PER_PUMP
                && dist.runtime.node().selected_dist_outbound_pending()
            {
                turns += 1;
                moved |= handle.block_on(drive_on_demand_dist_boot_step(dist, scheduler));
            }
            moved |= handle.block_on(service_inbound_listener(&mut dist.runtime));
            moved
        });
    }
    progressed
}

/// Drain one bounded batch of sibling scheduler operations.
///
/// Returns whether the batch moved anything; an empty drain is not progress.
pub(super) async fn drain_on_demand_dist_workers(
    dist: &mut OnDemandDist,
    scheduler: &mut Scheduler,
) -> bool {
    if dist.workers.is_some() {
        match dist.runtime.drive_dynamic_worker_ops(scheduler).await {
            Ok(drained) if drained > 0 => {
                tracing::debug!(
                    drained,
                    "drove active dynamic distribution worker operations"
                );
                return true;
            }
            Ok(_) => return false,
            Err(error) => {
                if let Some(workers) = &dist.workers {
                    workers.fail_terminal();
                }
                dist.runtime.abort_listener();
                fail_closed_dynamic_distribution(format!(
                    "active distribution worker drain failed: {error}"
                ));
            }
        }
    }
    false
}

/// Bound the original scheduler park by its live distribution tick owner.
pub(super) fn on_demand_tick_wait(dist: Option<&OnDemandDist>, max_wait_ms: u64) -> u64 {
    dist.and_then(|dist| dist.runtime.node().next_tick_deadline())
        .map(|deadline| {
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_millis()
                .min(u128::from(max_wait_ms)) as u64
        })
        .unwrap_or(max_wait_ms)
}

/// Drive one network-owner step for a node started by `net_kernel`, at the
/// ORDINARY serve cadence.
///
/// The reusable node step owns scheduler routing and peer polling. The listener
/// driver owns the off-scheduler handshake task for this node.
///
/// The node step keeps its full peer-read window when the scheduler is idle,
/// shortens it while work or a trap needs another loop, and caps it at the
/// nearest timer deadline. The boot idle hook has the opposite need and calls
/// [`drive_on_demand_dist_boot_step`] with a zero-duration read instead.
///
/// Returns whether the step moved anything: a peer event routed into the
/// scheduler, or a poll failure worth another slot.
///
pub(super) async fn drive_on_demand_dist_owner_step(
    dist: &mut OnDemandDist,
    scheduler: &mut Scheduler,
) -> bool {
    report_on_demand_dist_step(
        dist.runtime
            .node_mut()
            .drive_scheduler_once(scheduler)
            .await,
    )
}

/// Drive one network-owner step for a node started by `net_kernel`, WITHOUT
/// waiting on a quiet peer read.
///
/// Same step as [`drive_on_demand_dist_owner_step`], but with the zero-duration
/// read window, for the same reason `serve_master_distribution_boot_step` uses
/// it: the boot idle hook runs on every drained trip through the boot executor,
/// so an ordinary 50 ms read here is paid per trip rather than once per idle
/// period. The transport still performs its tick and dead-peer checks before
/// the bounded read, so a connection driven only from here stays net-tick-alive.
///
/// This costs nothing when the pool is empty -- the concurrent gather over zero
/// peers returns at once -- so the split only shows up once the node has an
/// idle connected peer, which is exactly when a boot-eval program is most
/// likely to be waiting on one.
///
/// A quiet node returns `false` so the hook does not report progress it did not
/// make; the answer preempts the boot driver's own idle handling, timers above
/// all, so claiming progress would turn every `receive ... after` sleep into a
/// poll.
pub(super) async fn drive_on_demand_dist_boot_step(
    dist: &mut OnDemandDist,
    scheduler: &mut Scheduler,
) -> bool {
    report_on_demand_dist_step(
        dist.runtime
            .node_mut()
            .drive_scheduler_boot_once(scheduler)
            .await,
    )
}

/// Translate one on-demand node step into the progress answer both cadences
/// report.
///
/// A poll failure counts as progress: it is worth another slot rather than a
/// nap, because the failure handling itself is work the caller should come back
/// for.
pub(super) fn report_on_demand_dist_step(
    result: Result<usize, dreamvm_node::NodeCoordError>,
) -> bool {
    match result {
        Ok(routed) => routed > 0,
        Err(error) => {
            tracing::debug!(%error, "on-demand distribution poll failed");
            true
        }
    }
}

/// Drive one nonblocking distribution step for an `erl -master` child boot.
///
/// The progress hook calls this before every scheduler slot, so its peer read
/// must not inherit the ordinary 50 ms wait and multiply startup latency.
pub(super) async fn serve_master_distribution_boot_step(
    dist: &mut DistributionRuntime,
    scheduler: &mut Scheduler,
) {
    dist.service_configured_net_kernel(scheduler).await;
    // OTP registers net_kernel before its init opens distribution. The
    // master listener can bind earlier for outbound boot relays, but must not
    // accept a peer whose name monitor would observe the absent boot child.
    let kernel_registered = matches!(
        scheduler
            .process_services()
            .whereis_name(&dreamvm_term::AtomIndex::pack(
                erly_symbols::Atom::known("net_kernel"),
                0,
                0,
            )),
        Some(dreamvm_process::RegName::Pid(_))
    );
    if kernel_registered {
        service_inbound_listener(dist).await;
    }

    if let Err(error) = dist.node_mut().drive_scheduler_boot_once(scheduler).await {
        tracing::debug!(%error, "master boot distribution poll failed");
    }

    if kernel_registered {
        service_inbound_listener(dist).await;
    }
}
