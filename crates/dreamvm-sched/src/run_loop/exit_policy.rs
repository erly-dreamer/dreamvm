//! Application-exit policy: process exit cleanup and node teardown.

use dreamvm_process::{ExitReason, ProcessStatus, RegName};
use dreamvm_term::{Pid as DreamPid, ReprView, Term};

use crate::{CrossSchedSignal, Scheduler};

impl Scheduler {
    /// Release the OS-level resources `pid` owns when it exits: ports, TCP/TLS
    /// sockets and listeners, and any in-flight blocking-I/O trap.
    ///
    /// OTP analogue: `erts_do_exit_process` releases every port/driver/socket
    /// the dying process owns. DREAM mirrors that:
    ///
    /// - **Ports:** `PortTable::close_ports_for_owner` closes each port where
    ///   `port->connected == pid`.
    /// - **Sockets/listeners:** `close_owned_sockets_for_owner` (inet + ssl)
    ///   closes the fd, removes the resource-table entry, and deregisters
    ///   active-mode delivery for every socket/listener whose recorded owner is
    ///   `pid`. Without this a process that crashes holding a socket leaks the
    ///   fd forever: the resource table holds a `Resource<T>` clone that keeps
    ///   the GC's last-reference drop hook from ever collecting it. A socket
    ///   handed off via `controlling_process/2` is attributed to the new owner,
    ///   so this does not tear down a live connection.
    /// - **Trap:** cancel any blocking-I/O BIF trap this process parked on. A
    ///   process exits while parked on a trap only via a signal (an exit/kill
    ///   arriving while it waited on `accept`/`recv`); dropping the trap entry
    ///   means a late-completing driver task pushes its result onto a channel
    ///   nobody reads (harmless) rather than the scheduler later trying to
    ///   resume a dead (or pid-reused) process.
    ///
    /// Ports and sockets are backed by async tasks, so their release needs a
    /// tokio `Handle`. `Handle::try_current()` picks up whatever runtime is
    /// active (the VM always runs under one). If no runtime is active (e.g.
    /// pure-Erlang unit tests with no ports/sockets), the process owns none, so
    /// the no-op path is correct. Called from the same exit cleanup path for all
    /// exit sub-branches.
    pub(super) fn close_owned_ports(&mut self, pid: &DreamPid) {
        let normal = Term::atom_indexed(
            self.env
                .atom_table
                .intern("normal")
                .expect("atom table cap"),
        );
        self.close_owned_ports_with_reason(pid, &normal);
    }

    /// Release owned resources while preserving the process's exit reason for
    /// classic-inet socket monitors.
    pub(super) fn close_owned_ports_with_reason(&mut self, pid: &DreamPid, reason: &Term) {
        let Some(term_pid) = self.kernel.resident_pid(pid) else {
            return;
        };
        // Static placement metadata lives as long as its resident. Retire it at
        // the common exit cleanup boundary so a later PID incarnation cannot
        // inherit a dead process's non-default home. This is a no-op for a
        // default-home resident.
        self.env.migration_override.remove(&term_pid);
        // The exiting watcher cannot observe future DOWN messages. Purge its
        // records before closing resources so self-monitors are not stranded in
        // the VM delivery inbox.
        self.env.inet_monitor_registry.remove_watcher(&term_pid);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if let Ok(closed_ports) = self
                .io
                .port_table
                .close_ports_for_owner(&term_pid, &handle, reason)
            {
                for (port, _) in closed_ports {
                    let _ = self.kernel.services.unregister_port(&port);
                }
            }
            // The port DOWNs this queues for processes watching the dying
            // owner's ports are delivered at the next run-loop entry (see
            // `flush_port_monitor_downs`), not here: the exiting process's own
            // signals go out first, matching OTP's arrival order.
            //
            // Release every socket owned by the dying process.
            dreamvm_bif_inet::close_owned_sockets_for_owner_with_reason(
                &self.env.tcp_registry,
                &self.env.inet_monitor_registry,
                &term_pid,
                &handle,
                reason,
            );
            dreamvm_bif_ssl::close_owned_sockets_for_owner(
                &self.env.tls_registry,
                &term_pid,
                &handle,
            );
            dreamvm_bif_inet::close_owned_udp_for_owner_with_reason(
                &self.env.udp_registry,
                &self.env.inet_monitor_registry,
                &term_pid,
                &handle,
                reason,
            );
        }
        // A raw prim_socket can be opened without a tokio runtime.
        self.env.prim_socket_registry.close_owned_by(&term_pid);
    }

    /// Deliver every `port` monitor DOWN queued by a port that has terminated.
    ///
    /// The single delivery site for all three port-death modes (`port_close/1`,
    /// child EOF, owner exit): it builds
    /// `{'DOWN', Ref, port, Object, Reason}` from the reason the death path
    /// recorded and wakes each observer, mirroring the `busy_suspends` hand-off.
    ///
    /// Called at run-loop entry and again in the slot epilogue. The epilogue
    /// covers the deaths a running process causes mid-slot (`port_close/1`,
    /// child EOF) so it does not park on a `receive` before its own DOWN is
    /// delivered. The entry flush covers owner exit, which is queued by the exit
    /// branches *after* the epilogue and would otherwise wait for some other
    /// process to take a slot -- never, when the only other process is the one
    /// blocked waiting for exactly this DOWN.
    ///
    /// OTP: `terminate_port` fires the port's monitor tree as the port dies.
    pub(super) fn flush_port_monitor_downs(&mut self) {
        let downs = self.io.port_table.take_monitor_downs();
        if downs.is_empty() {
            return;
        }
        let local_node = self.kernel.state().local_node().clone();
        for down in downs {
            let observer = down.observer.clone();
            let msg = super::helpers::build_port_monitor_down_msg(
                down,
                &local_node,
                &self.env.atom_table,
            );
            self.kernel.with_resident_ops(|residents| residents.send(&observer, msg));
            if self
                .kernel
                .with_resident(&observer, dreamvm_process::Process::wake_eligible)
                .unwrap_or(false)
            {
                // A status change publishes membership, so it stays on the
                // scheduling path rather than the field-write path.
                self.kernel.with_rescheduled_resident_mut(&observer, |proc| {
                    proc.status = ProcessStatus::Runnable;
                });
                self.pool.wake(observer);
            }
        }
    }

    /// Drop every ETS table owned by `pid`, or transfer to the configured heir.
    ///
    /// Mirrors OTP `db_proc_dead` (`erts/emulator/beam/erl_db.c`): a process exit
    /// destroys every table it owns unless an `{heir, Pid, Data}` option was set,
    /// in which case the table transfers to the heir and an
    /// `{'ETS-TRANSFER', Tid, FromPid, Data}` message is delivered to the heir's
    /// mailbox.
    ///
    /// Without this call, a supervisor that creates a named ETS table during
    /// `init/1` and later dies (e.g. max_restarts exceeded) leaves the table
    /// behind; the restarted supervisor's `:ets.new(Name, [named_table, ...])`
    /// then raises `:badarg` and the cascade repeats.
    pub(super) fn cleanup_owned_ets_tables(&mut self, pid: &DreamPid) {
        let Some(owner) = self.kernel.resident_pid(pid) else {
            return;
        };
        let hook = dreamvm_ets::EtsOwnerExitHook::new(owner);
        // handle_owner_exit mutates the directory: write lock.
        let transfers = self
            .env
            .ets_registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .handle_owner_exit(&hook.owner);
        for (heir_pid, msg) in transfers {
            if heir_pid
                .local_parts(self.kernel.state().identity_domain())
                .is_none()
            {
                continue;
            }
            self.deliver_to_mailbox(&heir_pid, msg);
        }
    }

    /// Fire the owner-down hooks of every NIF resource `pid` created (NIF-3).
    ///
    /// The generic analog of `close_owned_sockets_for_owner`: where the socket
    /// path special-cases sockets, this drains the per-VM owner registry for
    /// `pid` and runs each `OnOwnerDown::on_owner_down` hook. It runs on the
    /// scheduler (so hooks have table access) and BEFORE `exit_process` drops
    /// the process heap -- so the hook fires before the GC force-close that the
    /// heap drop triggers on the resource's `ResourceRef`s. The registry holds
    /// only `Weak` handles, so a resource already collected while its owner was
    /// alive is simply skipped; draining the entry makes the fire idempotent
    /// per pid. A no-op (empty entry) for a process that created no owner-down
    /// resource, so it is cheap on every exit branch.
    pub(super) fn cleanup_owned_resources(&mut self, pid: &DreamPid) {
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
        if let Some(owner) = self.kernel.resident_pid(pid) {
            self.env.resource_owner_registry.fire_owner_down(&owner);
        }
    }

    /// Terminate a process from scheduler auxiliary work rather than from its
    /// interpreter result arm.
    ///
    /// Fatal trap interruption, native-child rollback, runner cancellation,
    /// and abnormal port exits cannot defer removal to the ordinary slot
    /// epilogue. Keep their teardown in the same order as that epilogue and
    /// publish an application-controller node-down result for `run_one` to
    /// surface at the next dispatch boundary.
    pub(crate) fn terminate_process_immediately(&mut self, pid: &DreamPid, reason: ExitReason) {
        let reason_term = reason.term_clone(&self.env.atom_table);
        let Some(resident_pid) = self.kernel.resident_pid(pid) else {
            return;
        };
        if let Some(key) = self.apply_result_route_key(pid) {
            self.io.apply_result_routes.remove(&key);
        }
        self.io.eval_runners.retain(|_, runner| runner != pid);
        self.pool.remove_task(&resident_pid);
        self.kernel.terminate_native_home(pid, reason_term.clone());
        self.close_owned_ports_with_reason(pid, &reason_term);
        self.cleanup_owned_ets_tables(pid);
        self.cleanup_owned_resources(pid);
        if self.io.pending_node_termination.is_none() {
            let node_down = self.apply_application_controller_exit_policy(pid, &reason_term);
            self.io.pending_node_termination =
                node_down.as_ref().map(dreamvm_term::OffHeapTerm::detach);
        }
        self.emit_exit_trace(pid, reason_term);
        self.kernel.exit_process(pid, reason);
    }

    /// Surface an abnormal exit from OTP's application controller as node
    /// termination.
    pub(super) fn apply_application_controller_exit_policy(
        &mut self,
        exited_pid: &DreamPid,
        reason_term: &Term,
    ) -> Option<Term> {
        let reason_atom = match reason_term.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_owned()),
            _ => None,
        };

        // The real OTP `application_controller` gen_server (booted via the
        // KernelProcess path -- ADR 0012) makes its OWN start-type node-down
        // decision in `handle_info({'EXIT', Master, Reason})`: a `permanent`
        // app, or a `transient` app exiting non-`normal`, yields
        // `{stop, to_string({application_terminated, App, Reason}), State}`,
        // which terminates the controller gen_server. In a real node `init` is
        // linked to the controller and halts the VM when it dies. DREAM has no
        // `init` link, so the controller's death would otherwise go unnoticed
        // and the node would wrongly survive. Detect the registered controller
        // exiting abnormally so the start-type crash matrix matches OTP.
        //
        // `normal`/`shutdown` are the clean controller-stop reasons (a
        // deliberate `application:stop` / kernel shutdown); only a non-clean
        // reason is the start-type-triggered termination. The controller stops
        // with a flattened-string reason (`to_string/1`), so any non-atom or
        // non-`normal`/`shutdown` atom reason is abnormal.
        if self
            .kernel
            .state()
            .registered_name(exited_pid)
            .is_some_and(|name| name.as_str() == "application_controller")
        {
            let clean = matches!(reason_atom.as_deref(), Some("normal") | Some("shutdown"));
            if !clean {
                return Some(reason_term.clone());
            }
            // A clean controller stop is not a start-type termination.
            return None;
        }
        None
    }

    /// Deliver `exit(Master, shutdown)` to every application master present in
    /// OTP's live `ac_tab`.
    ///
    /// Mirrors the interpreter's `deliver_shutdown_to_master`: the signal is
    /// enqueued FROM the controller (so the master's `{'EXIT', Controller, _}`
    /// teardown clause fires) and the master is woken if parked. OTP:
    /// `application_controller:terminate/2` (`application_controller.erl:1263`).
    pub(crate) fn deliver_node_teardown(&mut self) {
        let shutdown = Term::atom_indexed(
            self.env
                .atom_table
                .intern("shutdown")
                .expect("atom table cap"),
        );
        let controller_name = self
            .env
            .atom_table
            .intern("application_controller")
            .expect("atom table cap");

        // Full OTP boot records the boot driver as application_controller's
        // parent. Enqueue its shutdown as an exit signal; the controller traps
        // it into the same `{'EXIT', Parent, shutdown}` message sent by
        // `init:shutdown_pids`. `gen_server` then invokes
        // `application_controller:terminate/2`, which walks its ordered running
        // state and waits for each master before the next. The parent pid
        // remains a valid identity after that process has exited.
        if let Some(parent) = self.boot_parent_pid.clone()
            && let Some(RegName::Pid(controller)) =
                self.kernel.services.whereis_name(&controller_name)
        {
            if let Some(()) = self.kernel.with_resident_mut(&controller, |process| {
                process.push_signal(dreamvm_process::Signal::Exit {
                    from: parent,
                    reason: ExitReason::Abnormal(shutdown),
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            }) {
            }
            self.wake_for_signal(controller);
            return;
        }

        // Isolated scheduler tests and deliberately minimal runtimes may have
        // no application controller. Preserve their bounded direct fallback.
        let masters = self.running_application_masters();
        if masters.is_empty() {
            return;
        }
        let controller = match self.kernel.services.whereis_name(&controller_name) {
            Some(RegName::Pid(pid)) => pid,
            _ => self.runtime_helper_pid.clone(),
        };
        let from = controller;
        for master in masters {
            if master
                .local_parts(self.kernel.services.identity_domain())
                .is_none()
            {
                continue;
            }
            // Exit-to trace: node teardown delivers `shutdown` to each
            // remaining application master. Match on the master's registered
            // name so the delivery is observable. Enable with:
            //   DREAM_LOG=dreamvm_sched::exit_to=trace \
            //   DREAMVM_TRACE_EXIT_TO=<registered-name>
            if tracing::enabled!(target: "dreamvm_sched::exit_to", tracing::Level::TRACE)
                && let Ok(target_name) = std::env::var("DREAMVM_TRACE_EXIT_TO")
            {
                let to_label = self
                    .kernel
                    .state()
                    .registered_name(&master)
                    .map(|atom| atom.as_str().to_string());
                if to_label.as_deref() == Some(target_name.as_str()) {
                    tracing::trace!(
                        target: "dreamvm_sched::exit_to",
                        from = ?from,
                        to = ?master,
                        to_name = %target_name,
                        reason = "Abnormal(shutdown)",
                        via = "node-teardown",
                        "exit_to",
                    );
                }
            }

            let routed_exit = CrossSchedSignal::Exit {
                target: master.clone(),
                from: from.clone(),
                reason: dreamvm_term::OffHeapTerm::detach(&shutdown),
                link_exit: false,
                priority: false,
            };
            // The exact route directory is authoritative. Keep the static home
            // route as a fallback for multi-scheduler test configurations that
            // deliberately omit the directory.
            if self.kernel.try_route_cross_sched(routed_exit) {
                continue;
            }
            // Wake the (parked, in its main_loop receive) master so it
            // drains the shutdown signal and tears its tree down.
            let woke = self.kernel.with_rescheduled_resident_mut(&master, |master_proc| {
                master_proc.push_signal(dreamvm_process::Signal::Exit {
                    from: from.clone(),
                    reason: ExitReason::Abnormal(shutdown.clone()),
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
                if master_proc.wake_eligible() {
                    master_proc.status = ProcessStatus::Runnable;
                    return true;
                }
                false
            });
            if woke == Some(true) {
                self.pool.wake(master);
            }
        }
    }
}
