//! Application-exit policy: process exit cleanup and node teardown.

use dreamvm_node_substrate::{SupervisedHostTaskOutcome, SupervisedHostTaskRole};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ProcessStatus;
use dreamvm_process::{ExitReason, RegName};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

#[cfg(feature = "term-heap-kernel-migration")]
use crate::RunResult;
use crate::{CrossSchedSignal, Scheduler};

#[cfg(not(feature = "term-heap-kernel-migration"))]
type SchedulerExitValue = Term;
#[cfg(feature = "term-heap-kernel-migration")]
type SchedulerExitValue = OwnedTerm;

impl Scheduler {
    /// Release owned resources while preserving the process's exit reason for
    /// classic-inet socket monitors.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn close_owned_ports_with_reason(
        &mut self,
        pid: &DreamPid,
        reason: &SchedulerExitValue,
    ) {
        // Off-slot terminal selection already withdrew the exact resident body
        // into its close transaction. The supplied PID is that selected
        // resident's identity; resolving it through the Store again would fail
        // after selection and strand its static placement metadata.
        let term_pid = pid.clone();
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
            let closed_ports = self
                .io
                .port_table
                .close_ports_for_owner(&term_pid, &handle, reason);
            if let Ok(closed_ports) = closed_ports {
                for closed in closed_ports {
                    let (port, _) = closed;
                    let _ = self.kernel.services.unregister_port(&port);
                }
            }
            // The port DOWNs this queues for processes watching the dying
            // owner's ports are delivered at the next run-loop entry (see
            // `flush_port_monitor_downs`), not here: the exiting process's own
            // signals go out first, matching OTP's arrival order.
            //
            // Release every socket owned by the dying process.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            dreamvm_bif_inet::close_owned_sockets_for_owner_with_reason(
                &self.env.tcp_registry,
                &self.env.inet_monitor_registry,
                &term_pid,
                &handle,
                reason,
            );
            #[cfg(feature = "term-heap-kernel-migration")]
            dreamvm_bif_inet::close_owned_sockets_for_owner_with_owned_reason(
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            dreamvm_bif_inet::close_owned_udp_for_owner_with_reason(
                &self.env.udp_registry,
                &self.env.inet_monitor_registry,
                &term_pid,
                &handle,
                reason,
            );
            #[cfg(feature = "term-heap-kernel-migration")]
            dreamvm_bif_inet::close_owned_udp_for_owner_with_owned_reason(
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

    /// Reserve and commit selected port retirement before any other external
    /// owner cleanup becomes visible.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_port::PortIdentityError::Storage`] while a nonempty
    /// prepared port, classic inet, or TLS cohort lacks a runtime handle, or
    /// while complete port-close cohorts are unavailable. An owner with none
    /// of those Tokio-gated resources never needs to enter Tokio merely to
    /// publish its process terminal. Raw `prim_socket` cleanup is synchronous
    /// and remains outside this gate. The caller must retain and retry the
    /// prepared resident terminal after either refusal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn close_owned_ports_with_reason(
        &mut self,
        pid: &DreamPid,
        reason: &SchedulerExitValue,
    ) -> Result<(), dreamvm_port::PortIdentityError> {
        let prepared_ports = self.io.port_table.prepare_close_ports_for_owner(pid)?;
        let has_external_resources = !prepared_ports.is_empty()
            || self.env.tcp_registry.has_resources_owned_by(pid)
            || self.env.udp_registry.has_resources_owned_by(pid)
            || self.env.tls_registry.has_resources_owned_by(pid);
        let handle = if has_external_resources {
            Some(
                tokio::runtime::Handle::try_current()
                    .map_err(|_| dreamvm_port::PortIdentityError::Storage)?,
            )
        } else {
            None
        };
        let committed = prepared_ports.commit_contained(reason);
        let (closed_ports, mut incident) = committed.into_parts();

        // No scheduler-owned cleanup becomes visible before the fallible
        // port-table preparation above. Once its borrowing guard commits, all
        // remaining cleanup cannot report another recoverable port-table
        // capacity failure and is independently panic-contained where needed.
        self.env.migration_override.remove(pid);
        self.env.inet_monitor_registry.remove_watcher(pid);
        for closed in closed_ports {
            let (port, _owner, port_data) = closed.into_parts();
            let unregistered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = self.kernel.services.unregister_port(&port);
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
        // The port DOWNs queued above are delivered at the next run-loop
        // entry. The exiting process's relationship signals stay ahead of
        // those notifications, matching OTP arrival order.
        if let Some(handle) = handle.as_ref() {
            dreamvm_bif_inet::close_owned_sockets_for_owner_with_owned_reason(
                &self.env.tcp_registry,
                &self.env.inet_monitor_registry,
                pid,
                handle,
                reason,
            );
            dreamvm_bif_ssl::close_owned_sockets_for_owner(&self.env.tls_registry, pid, handle);
            dreamvm_bif_inet::close_owned_udp_for_owner_with_owned_reason(
                &self.env.udp_registry,
                &self.env.inet_monitor_registry,
                pid,
                handle,
                reason,
            );
        }
        self.env.prim_socket_registry.close_owned_by(pid);
        if let Some(incident) = incident {
            std::panic::resume_unwind(incident);
        }
        Ok(())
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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
            self.kernel
                .with_resident_ops(|residents| residents.send(&observer, msg));
            if self
                .kernel
                .with_resident(&observer, dreamvm_process::Process::wake_eligible)
                .unwrap_or(false)
            {
                // A status change publishes membership, so it stays on the
                // scheduling path rather than the field-write path.
                self.kernel
                    .with_rescheduled_resident_mut(&observer, |proc| {
                        proc.status = ProcessStatus::Runnable;
                    });
            }
        }
    }

    /// Publish or discard selected busy-port system-monitor events from their
    /// guarded rootless FIFO.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn flush_busy_port_suspends(&mut self) {
        let snapshot =
            dreamvm_bif_erlang::trace::get_system_monitor_snapshot_on(&self.env.vm_registries);
        let monitor = snapshot.busy_port.then(|| snapshot.pid).flatten();
        loop {
            let mut suspends = self.io.port_table.guard_busy_suspends();
            let Some((suspended, port)) = suspends.front() else {
                break;
            };
            let publication = match &monitor {
                Some(monitor) => {
                    let plan = match dreamvm_port::prepare_selected_busy_port_plan(suspended, port)
                    {
                        Ok(plan) => plan,
                        Err(_) => break,
                    };
                    match self
                        .kernel
                        .publish_selected_message_build_plan(monitor, plan, true)
                    {
                        Ok(publication) => publication,
                        Err(_) => break,
                    }
                }
                None => None,
            };
            let _event = suspends
                .commit_front()
                .expect("one selected busy-port event remains at the front");
            if publication
                .as_ref()
                .is_some_and(|outcome| outcome.retirement_incident)
            {
                tracing::error!(
                    target: "dreamvm_sched::port_delivery",
                    "busy-port monitor publication contained a destination retirement panic"
                );
            }
        }
    }

    /// Publish selected port-monitor DOWNs from their guarded source FIFO.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn flush_port_monitor_downs(&mut self) {
        let local_node = self.kernel.state().local_node().clone();
        loop {
            let mut downs = self.io.port_table.guard_monitor_downs();
            let Some(front) = downs.front() else {
                break;
            };
            let observer = front.observer.clone();
            let mref = front.mref.clone();
            let publication = if self.kernel.contains_resident(&observer) {
                let (plan, owned) =
                    match dreamvm_port::prepare_selected_port_monitor_down_plan(front, &local_node)
                    {
                        Ok(prepared) => prepared,
                        Err(_) => break,
                    };
                match self
                    .kernel
                    .publish_selected_message_owned_build_plan(&observer, plan, owned, true)
                {
                    Ok(publication) => publication,
                    Err(_) => break,
                }
            } else if self.kernel.resident_is_alive_observed(&observer) {
                let object = match &front.object {
                    dreamvm_port::PortDownObject::Handle(port) => {
                        dreamvm_resources::CrossSchedPortMonitorObject::Handle(port.clone())
                    }
                    dreamvm_port::PortDownObject::Name(name) => {
                        dreamvm_resources::CrossSchedPortMonitorObject::Name(name.clone())
                    }
                };
                let signal = CrossSchedSignal::PortMonitorDown(
                    dreamvm_resources::CrossSchedPortMonitorDown::new(
                        observer.clone(),
                        mref.clone(),
                        object,
                        front.reason.clone(),
                    ),
                );
                if !self.kernel.try_route_cross_sched(signal) {
                    break;
                }
                None
            } else {
                None
            };
            let down = downs
                .commit_front()
                .expect("one prepared selected port DOWN remains at the front");
            if publication.is_some() {
                let _ = self.kernel.with_resident_mut(&observer, |process| {
                    process.take_selected_port_monitor_origin(&mref)
                });
            }
            if publication
                .as_ref()
                .is_some_and(|outcome| outcome.retirement_incident)
            {
                tracing::error!(
                    target: "dreamvm_sched::port_delivery",
                    "port-monitor DOWN publication contained a destination retirement panic"
                );
            }
            if let Err(incident) = down.retire() {
                crate::host_attachment::retire_panic_contained(incident);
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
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
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let settled = self
                .env
                .resident_ets_registry
                .handle_owner_exit(pid, |heir| self.kernel.resident_is_alive_observed(heir));
            let (transfers, retired) = settled.into_parts();
            for transfer in transfers {
                let sender = self
                    .kernel
                    .host_op_sender_for_resident(transfer.recipient());
                if let Some(sender) = sender {
                    super::helpers::queue_selected_ets_owner_transfer(&sender, transfer);
                } else {
                    let sender = self.host_op_sender();
                    super::helpers::queue_selected_ets_owner_transfer(&sender, transfer);
                }
            }
            for table in retired {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(table);
                    }))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let Some(owner) = self
            .kernel
            .with_resident(pid, |process| process.pid.clone())
        {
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let reason_term = reason.term_clone(&self.env.atom_table);
        // The parked signal fold may already have transitioned the exact
        // resident to Exiting. Liveness lookup deliberately excludes that
        // state, but physical Store presence is the authority needed here:
        // the common exit walk still owes the signal-prefix/suffix cleanup and
        // composite close. Missing and foreign residents remain a no-op, and
        // terminal selection performs the exact generation revalidation.
        if !self.kernel.contains_resident(pid) {
            return;
        }
        let selected = match self
            .kernel
            .select_resident_exit(pid, reason)
            .expect("off-slot terminal prevalidation must match exact authority")
        {
            crate::process_kernel::ResidentTerminalStart::Missing
            | crate::process_kernel::ResidentTerminalStart::Deferred => return,
            crate::process_kernel::ResidentTerminalStart::Ready(selected) => selected,
            #[cfg(feature = "term-heap-kernel-migration")]
            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                let _ = self.finish_prepared_selected_process_immediately(prepared);
                return;
            }
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.finish_selected_process_immediately(pid, reason_term, selected);
        #[cfg(feature = "term-heap-kernel-migration")]
        self.finish_selected_process_immediately(selected, 0);
    }

    /// Close one published child whose builder failed before acceptance.
    ///
    /// Admission prepares the selected reason before resident publication.
    /// This terminal moves it into the ordinary complete owner-exit fanout,
    /// then applies the same scheduler-owned cleanup and retry policy as every
    /// other immediate selected exit.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn reap_failed_child_admission_owned(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        reason: dreamvm_process::SelectedStartupCloseReason,
        ticket: &std::sync::Arc<crate::spawn_child::StartupCloseTicket>,
    ) {
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        if !self.kernel.contains_resident(pid) {
            drop(reason);
            return;
        }
        match self
            .kernel
            .select_owned_child_admission_abort(pid, generation, kind, reason, ticket)
            .expect("a failed child admission retains exact terminal authority")
        {
            crate::process_kernel::ResidentTerminalStart::Ready(selected) => {
                self.finish_selected_process_immediately(selected, 0);
            }
            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                let _ = self.finish_prepared_selected_process_immediately(prepared);
            }
            crate::process_kernel::ResidentTerminalStart::Missing
            | crate::process_kernel::ResidentTerminalStart::Deferred => {}
        }
    }

    /// Select a queue-cap owner exit without constructing its reason outside
    /// the target resident heap.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn terminate_pending_work_overflow_immediately(
        &mut self,
        pid: &DreamPid,
        kind: dreamvm_process::PendingWorkKind,
        limit: dreamvm_process::PendingWorkLimit,
    ) {
        if !self.kernel.contains_resident(pid) {
            return;
        }
        match self
            .kernel
            .select_pending_work_overflow_exit(pid, kind, limit)
            .expect("pending-work terminal prevalidation must match exact authority")
        {
            crate::process_kernel::ResidentTerminalStart::Missing
            | crate::process_kernel::ResidentTerminalStart::Deferred => {}
            crate::process_kernel::ResidentTerminalStart::Ready(_)
            | crate::process_kernel::ResidentTerminalStart::Prepared(_) => {
                unreachable!("an overflow terminal parks until its target heap builds the reason")
            }
        }
    }

    /// Terminate after a durable reply publication caught one incident.
    ///
    /// The exact payload joins the selected owner-exit transaction and is
    /// absorbed only after complete scheduler cleanup and physical close. This
    /// is distinct from an ordinary terminal panic, which still resumes after
    /// close.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn terminate_process_immediately_with_incident(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
        incident: crate::host_attachment::HostPanic,
    ) {
        if !self.kernel.contains_resident(pid) {
            crate::host_attachment::retire_panic_contained(incident);
            return;
        }
        let selected = match self.kernel.select_resident_exit(pid, reason) {
            Ok(selected) => selected,
            Err(error) => {
                tracing::error!(
                    target: "dreamvm_sched::system_task",
                    ?error,
                    "failed to select CPC publication containment"
                );
                crate::host_attachment::retire_panic_contained(incident);
                return;
            }
        };
        match selected {
            crate::process_kernel::ResidentTerminalStart::Missing
            | crate::process_kernel::ResidentTerminalStart::Deferred => {
                crate::host_attachment::retire_panic_contained(incident);
            }
            crate::process_kernel::ResidentTerminalStart::Ready(mut selected) => {
                selected.retain_contained_publication_incident(incident);
                self.finish_selected_process_immediately(selected, 0);
            }
            crate::process_kernel::ResidentTerminalStart::Prepared(mut prepared) => {
                prepared.retain_contained_publication_incident(incident);
                let _ = self.finish_contained_prepared_selected_process_immediately(prepared);
            }
        }
    }

    /// Finish a host FIFO completion through its already-selected tombstone.
    pub(crate) fn complete_hosted_exit_immediately(
        &mut self,
        pid: &DreamPid,
        event_reason: ExitReason,
    ) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let reason_term = event_reason.term_clone(&self.env.atom_table);
        let selected = match self
            .kernel
            .select_hosted_exit_completion(pid, event_reason)
            .expect("host completion retains exact terminal authority")
        {
            crate::process_kernel::ResidentTerminalStart::Missing => return,
            crate::process_kernel::ResidentTerminalStart::Deferred => {
                unreachable!("a host completion cannot defer again")
            }
            crate::process_kernel::ResidentTerminalStart::Ready(selected) => selected,
            #[cfg(feature = "term-heap-kernel-migration")]
            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                let _ = self.finish_prepared_selected_process_immediately(prepared);
                return;
            }
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.finish_selected_process_immediately(pid, reason_term, selected);
        #[cfg(feature = "term-heap-kernel-migration")]
        self.finish_selected_process_immediately(selected, 0);
    }

    /// Finish the rootless completion fence for one deferred selected host.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn complete_hosted_exit_owned_immediately(&mut self, pid: &DreamPid) {
        let prepared = match self
            .kernel
            .select_hosted_exit_owned_completion(pid)
            .expect("an owned host completion retains exact terminal authority")
        {
            crate::process_kernel::ResidentTerminalStart::Missing => return,
            crate::process_kernel::ResidentTerminalStart::Deferred => {
                unreachable!("an owned host completion cannot defer again")
            }
            crate::process_kernel::ResidentTerminalStart::Ready(_) => {
                unreachable!("an owned host completion returns its prepared transaction")
            }
            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => prepared,
        };
        let _ = self.finish_prepared_selected_process_immediately(prepared);
    }

    /// Finish a supervised host task which stopped without its ordinary FIFO
    /// completion fence.
    ///
    /// The exact terminal selector decides whether cancellation retains an
    /// earlier begin reason or uses `normal`, and whether a watcher panic
    /// overrides it. External cleanup and relationship publication must use
    /// that selected reason rather than the raw watcher event.
    pub(crate) fn fail_supervised_host_immediately(
        &mut self,
        pid: &DreamPid,
        role: SupervisedHostTaskRole,
        outcome: SupervisedHostTaskOutcome,
    ) {
        let selected = match self
            .kernel
            .select_supervised_host_task_stopped(pid, role, outcome)
            .expect("a supervised host watcher retains exact terminal authority")
        {
            crate::process_kernel::ResidentTerminalStart::Missing => return,
            crate::process_kernel::ResidentTerminalStart::Deferred => return,
            crate::process_kernel::ResidentTerminalStart::Ready(selected) => selected,
            #[cfg(feature = "term-heap-kernel-migration")]
            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                let _ = self.finish_prepared_selected_process_immediately(prepared);
                return;
            }
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let reason_term = selected.reason().term_clone(&self.env.atom_table);
            self.finish_selected_process_immediately(pid, reason_term, selected);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        self.finish_selected_process_immediately(selected, 0);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn finish_selected_process_immediately(
        &mut self,
        pid: &DreamPid,
        reason_term: SchedulerExitValue,
        selected: crate::process_kernel::SelectedResidentTerminal,
    ) {
        let mut node_down = None;
        let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(key) = self.apply_result_route_key(pid) {
                self.io.apply_result_routes.remove(&key);
            }
            self.io.eval_runners.retain(|_, runner| runner != pid);
            self.close_owned_ports_with_reason(pid, &reason_term);
            self.cleanup_owned_ets_tables(pid);
            self.cleanup_owned_resources(pid);
            if self.io.pending_node_termination.is_none() {
                node_down = self.apply_application_controller_exit_policy(pid, &reason_term);
            }
            self.emit_exit_trace(pid, reason_term);
        }));
        let close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.kernel.finish_selected_resident_terminal(selected);
        }));
        if let Err(first) = cleanup {
            std::panic::resume_unwind(first);
        }
        if let Err(payload) = close {
            std::panic::resume_unwind(payload);
        }
        if self.io.pending_node_termination.is_none() {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                self.io.pending_node_termination =
                    node_down.as_ref().map(dreamvm_term::OffHeapTerm::detach);
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                self.io.pending_node_termination = node_down;
            }
        }
    }

    /// Prepare, clean, publish, and close one selected owner-exit terminal.
    ///
    /// Recoverable storage failures retain the exact move-only reason and
    /// attachment in the purpose-bound pending index. No external cleanup is
    /// visible until source fanout succeeds. Representation capacity escalates
    /// once to the rootless `system_limit` reason; structural violations are
    /// retained before the scheduler fails fast.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn finish_selected_process_immediately(
        &mut self,
        selected: crate::process_kernel::SelectedResidentTerminal,
        attempt: u8,
    ) {
        self.finish_selected_process_immediately_inner(selected, attempt, true);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn finish_selected_process_immediately_inner(
        &mut self,
        mut selected: crate::process_kernel::SelectedResidentTerminal,
        attempt: u8,
        arm_retry_wake: bool,
    ) {
        let prepared = loop {
            match self.kernel.prepare_selected_resident_terminal(selected) {
                Ok(Some(prepared)) => break prepared,
                Ok(None) => return,
                Err(failure) => {
                    let disposition = failure.disposition();
                    selected = failure.into_terminal();
                    match disposition {
                        crate::process_kernel::SelectedOwnerExitPrepareDisposition::Retry => {
                            let next_attempt = attempt.saturating_add(1);
                            let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(
                                next_attempt,
                            );
                            self.kernel.park_selected_owner_exit_retry(
                                selected,
                                next_attempt,
                                dreamvm_timer::now_ms().saturating_add(delay),
                            );
                            if arm_retry_wake {
                                self.schedule_timer_wake(delay);
                            }
                            return;
                        }
                        crate::process_kernel::SelectedOwnerExitPrepareDisposition::Capacity
                        | crate::process_kernel::SelectedOwnerExitPrepareDisposition::Invariant => {
                            match self
                                .kernel
                                .prepare_selected_resident_terminal_containment(selected)
                            {
                                Ok(Some(prepared)) => break prepared,
                                Ok(None) => return,
                                Err(failure) => {
                                    let next_attempt = attempt.saturating_add(1);
                                    let delay =
                                        crate::process_kernel::selected_owner_exit_retry_delay_ms(
                                            next_attempt,
                                        );
                                    self.kernel.park_selected_owner_exit_retry(
                                        failure.into_terminal(),
                                        next_attempt,
                                        dreamvm_timer::now_ms().saturating_add(delay),
                                    );
                                    if arm_retry_wake {
                                        self.schedule_timer_wake(delay);
                                    }
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        };

        let _ = self.finish_prepared_selected_process_immediately(prepared);
    }

    /// Apply scheduler-owned cleanup and close one already prepared selected
    /// owner exit. Active BEAM preparation reaches this tail only after its
    /// current-slot prefix was folded under the withdrawn running inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn finish_prepared_selected_process_immediately(
        &mut self,
        mut prepared: crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> Option<(Option<RunResult>, super::PostBeamSlotEffect)> {
        if prepared.requires_containment() {
            return self.finish_contained_prepared_selected_process_immediately(prepared);
        }
        let pid = prepared.pid().clone();
        let preserve_transient_route = prepared.active_completion_preserves_transient_route();
        let node_down = prepared.was_application_controller()
            && !prepared
                .reason()
                .as_portable_atom()
                .is_some_and(|atom| matches!(atom.as_str(), "normal" | "shutdown"));
        let port_cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.close_owned_ports_with_reason(&pid, prepared.reason())
        }));
        match port_cleanup {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                let next_attempt = prepared.retry_attempt().saturating_add(1);
                let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(next_attempt);
                self.kernel.park_prepared_selected_owner_exit_retry(
                    prepared,
                    next_attempt,
                    dreamvm_timer::now_ms().saturating_add(delay),
                );
                self.schedule_timer_wake(delay);
                return None;
            }
            Err(incident) => prepared.retain_preclose_panic(Err(incident)),
        }
        let trace = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.kernel
                .commit_prepared_selected_exit_trace(&mut prepared)
        }))
        .and_then(|result| result);
        prepared.retain_preclose_panic(trace);
        let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !preserve_transient_route {
                if let Some(key) = self.apply_result_route_key(&pid) {
                    self.io.apply_result_routes.remove(&key);
                }
                self.io.eval_runners.retain(|_, runner| runner != &pid);
            }
            for (reference, target) in prepared.port_monitors_out() {
                let _ = self
                    .io
                    .port_table
                    .remove_port_monitor(&target.port, reference);
            }
            self.cleanup_owned_ets_tables(&pid);
            self.cleanup_owned_resources(&pid);
        }));
        prepared.retain_preclose_panic(cleanup);
        let completion = prepared.take_active_completion();
        let mut external_reason =
            (node_down || completion.is_some()).then(|| prepared.take_reason());
        let node_reason = node_down.then(|| {
            external_reason
                .take()
                .expect("node termination retains the exact external reason")
        });
        let active_completion = completion.map(|completion| {
            let (pid, outcome, post_effect) = completion.into_parts();
            let result = if node_down {
                None
            } else {
                Some(match outcome {
                    super::PendingActiveBeamOutcome::Returned(result) => RunResult::Exited(
                        pid,
                        crate::SchedulerExitReason::from_owned(
                            external_reason
                                .take()
                                .expect("active completion retains its exact exit reason"),
                        ),
                        result,
                    ),
                    super::PendingActiveBeamOutcome::Uncaught(exception) => RunResult::Exception(
                        pid,
                        dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                    ),
                })
            };
            (result, post_effect)
        });
        let close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.kernel
                .finish_prepared_selected_resident_terminal(prepared);
        }));
        if self.io.pending_node_termination.is_none() {
            self.io.pending_node_termination = node_reason;
        }
        if let Err(payload) = close {
            std::panic::resume_unwind(payload);
        }
        active_completion
    }

    /// Finish scheduler-owned cleanup for a structurally contained exit.
    ///
    /// The still-valid prepared external reason may close ports and determine
    /// node policy. The complete prepared relationship retirement still
    /// publishes so peer halves cannot leak, while invalid scheduler-only
    /// supplemental policy remains suppressed. Cleanup panics are retained
    /// until the exact resident and directory claim reach physical close.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn finish_contained_prepared_selected_process_immediately(
        &mut self,
        mut prepared: crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> Option<(Option<RunResult>, super::PostBeamSlotEffect)> {
        let pid = prepared.pid().clone();
        let preserve_transient_route = prepared.active_completion_preserves_transient_route();
        let node_down = prepared.was_application_controller()
            && !prepared
                .reason()
                .as_portable_atom()
                .is_some_and(|atom| matches!(atom.as_str(), "normal" | "shutdown"));
        let port_cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.close_owned_ports_with_reason(&pid, prepared.reason())
        }));
        match port_cleanup {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                let next_attempt = prepared.retry_attempt().saturating_add(1);
                let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(next_attempt);
                self.kernel.park_prepared_selected_owner_exit_retry(
                    prepared,
                    next_attempt,
                    dreamvm_timer::now_ms().saturating_add(delay),
                );
                self.schedule_timer_wake(delay);
                return None;
            }
            Err(incident) => prepared.retain_preclose_panic(Err(incident)),
        }
        let trace = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.kernel
                .commit_prepared_selected_exit_trace(&mut prepared)
        }))
        .and_then(|result| result);
        prepared.retain_preclose_panic(trace);
        let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !preserve_transient_route {
                if let Some(key) = self.apply_result_route_key(&pid) {
                    self.io.apply_result_routes.remove(&key);
                }
                self.io.eval_runners.retain(|_, runner| runner != &pid);
            }
            for (reference, target) in prepared.port_monitors_out() {
                let _ = self
                    .io
                    .port_table
                    .remove_port_monitor(&target.port, reference);
            }
            self.cleanup_owned_ets_tables(&pid);
            self.cleanup_owned_resources(&pid);
        }));
        prepared.retain_preclose_panic(cleanup);
        let completion = prepared.take_active_completion();
        let mut external_reason =
            (node_down || completion.is_some()).then(|| prepared.take_reason());
        let node_reason = node_down.then(|| {
            external_reason
                .take()
                .expect("node termination retains the exact external reason")
        });
        let active_completion = completion.map(|completion| {
            let (pid, outcome, post_effect) = completion.into_parts();
            let result = if node_down {
                None
            } else {
                Some(match outcome {
                    super::PendingActiveBeamOutcome::Returned(result) => RunResult::Exited(
                        pid,
                        crate::SchedulerExitReason::from_owned(
                            external_reason
                                .take()
                                .expect("active completion retains its exact exit reason"),
                        ),
                        result,
                    ),
                    super::PendingActiveBeamOutcome::Uncaught(exception) => RunResult::Exception(
                        pid,
                        dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                    ),
                })
            };
            (result, post_effect)
        });
        let close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.kernel
                .finish_contained_prepared_selected_resident_terminal(prepared);
        }));
        if self.io.pending_node_termination.is_none() {
            self.io.pending_node_termination = node_reason;
        }
        if let Err(payload) = close {
            std::panic::resume_unwind(payload);
        }
        active_completion
    }

    /// Drive one bounded FIFO pass over due selected owner-exit retries.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(super) fn drain_pending_selected_owner_exits(
        &mut self,
    ) -> Option<(Option<RunResult>, super::PostBeamSlotEffect)> {
        let now = dreamvm_timer::now_ms();
        let candidates = self.kernel.pending_owner_exit_retry_len();
        let mut active_completion = None;
        for _ in 0..candidates {
            let Some(work) = self.kernel.drive_due_pending_owner_exit(now) else {
                break;
            };
            match work {
                crate::process_kernel::PendingSelectedOwnerExitDrive::Prepared(prepared) => {
                    active_completion = self.finish_prepared_selected_process_immediately(prepared);
                }
                crate::process_kernel::PendingSelectedOwnerExitDrive::Contained(prepared) => {
                    active_completion =
                        self.finish_contained_prepared_selected_process_immediately(prepared);
                }
                crate::process_kernel::PendingSelectedOwnerExitDrive::Deferred => {}
                crate::process_kernel::PendingSelectedOwnerExitDrive::Reparked {
                    retry_not_before_ms: _,
                } => {}
            }
            if active_completion.is_some() {
                break;
            }
        }
        if let Some(deadline) = self.kernel.pending_owner_exit_retry_deadline() {
            self.schedule_timer_wake(deadline.saturating_sub(dreamvm_timer::now_ms()));
        }
        active_completion
    }

    /// Surface an abnormal exit from OTP's application controller as node
    /// termination.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(super) fn apply_application_controller_exit_policy(
        &mut self,
        exited_pid: &DreamPid,
        reason_term: &SchedulerExitValue,
    ) -> Option<SchedulerExitValue> {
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

    /// Publish one local node-teardown exit through the selected resident
    /// signal terminal, retaining the exact carrier at the scheduler FIFO
    /// head when destination preparation refuses capacity.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn publish_selected_node_teardown_exit(
        &mut self,
        target: DreamPid,
        from: DreamPid,
        reason: OwnedTerm,
    ) {
        let event = CrossSchedSignal::Exit {
            target,
            from,
            reason,
            link_exit: false,
            priority: false,
        };
        let CrossSchedSignal::Exit {
            target,
            from,
            reason,
            link_exit,
            priority,
        } = &event
        else {
            unreachable!("the node-teardown carrier is an exit")
        };
        match self.kernel.publish_selected_cross_sched_exit(
            target,
            from,
            reason.clone(),
            *link_exit,
            *priority,
        ) {
            crate::process_kernel::SelectedInboundExitPublication::Retry => {
                self.io.sched_inbox_tx.send(event);
                self.io.sched_inbox_notify.notify_one();
            }
            crate::process_kernel::SelectedInboundExitPublication::Settled {
                retirement_incident,
                incident,
            }
            | crate::process_kernel::SelectedInboundExitPublication::Fatal {
                retirement_incident,
                incident,
            } => {
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::node_teardown",
                        "node-teardown exit publication contained a retirement panic"
                    );
                }
            }
        }
    }

    /// Deliver `exit(Master, shutdown)` to every application master present in
    /// OTP's live `ac_tab`.
    ///
    /// Mirrors the interpreter's `deliver_shutdown_to_master`: the signal is
    /// enqueued FROM the controller (so the master's `{'EXIT', Controller, _}`
    /// teardown clause fires) and the master is woken if parked. OTP:
    /// `application_controller:terminate/2` (`application_controller.erl:1263`).
    pub(crate) fn deliver_node_teardown(&mut self) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let shutdown = Term::atom_indexed(
            self.env
                .atom_table
                .intern("shutdown")
                .expect("atom table cap"),
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        let shutdown = OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown"));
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            if let Some(()) = self.kernel.with_resident_mut(&controller, |process| {
                process.push_signal(dreamvm_process::Signal::Exit {
                    from: parent,
                    reason: ExitReason::Abnormal(shutdown),
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            }) {}
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            self.wake_for_signal(controller);
            #[cfg(feature = "term-heap-kernel-migration")]
            self.publish_selected_node_teardown_exit(controller, parent, shutdown);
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

            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let routed_reason = dreamvm_term::OffHeapTerm::detach(&shutdown);
            #[cfg(feature = "term-heap-kernel-migration")]
            let routed_reason = shutdown.clone();
            let routed_exit = CrossSchedSignal::Exit {
                target: master.clone(),
                from: from.clone(),
                reason: routed_reason,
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let woke = self
                .kernel
                .with_rescheduled_resident_mut(&master, |master_proc| {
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let _ = woke;
            #[cfg(feature = "term-heap-kernel-migration")]
            self.publish_selected_node_teardown_exit(master, from.clone(), shutdown.clone());
        }
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_node_teardown_tests {
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_process::{ProcessStatus, SpawnOpts};
    use dreamvm_term::OwnedTerm;

    use crate::Scheduler;

    #[test]
    fn local_teardown_enters_the_resident_signal_terminal_and_wakes() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let target = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler
            .test_with_resident_mut_rescheduled(&target, |process| {
                process.status = ProcessStatus::Waiting;
            })
            .expect("the selected teardown target is resident");
        let from = scheduler.runtime_helper_pid.clone();

        scheduler.publish_selected_node_teardown_exit(
            target.clone(),
            from,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown")),
        );

        let (status, signals) = scheduler
            .test_with_resident(&target, |process| {
                (process.status.clone(), process.inbox.signal_len())
            })
            .expect("the selected teardown target remains resident");
        assert_eq!(status, ProcessStatus::Runnable);
        assert_eq!(signals, 1);
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration", feature = "fault-inject"))]
mod selected_port_owner_close_retry_tests {
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_port::{PortConfig, SelectedPortDataSet};
    use dreamvm_process::{ExitReason, SpawnOpts};
    use dreamvm_term::OwnedTerm;

    use crate::{Scheduler, process_kernel::PendingSelectedOwnerExitDrive};

    #[tokio::test(flavor = "current_thread")]
    async fn refusal_keeps_process_and_port_live_until_exact_retry_commits() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let owner = scheduler.test_admit_resident(SpawnOpts::default());
        let port = scheduler
            .io
            .port_table
            .register_ram_file(true, owner.clone())
            .expect("register selected owner port");
        scheduler
            .io
            .port_table
            .fail_next_monitor_down_reservation_for_test();

        scheduler.terminate_process_immediately(&owner, ExitReason::Normal);

        assert!(scheduler.test_contains_resident(&owner));
        assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(true));
        assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 1);

        let due = scheduler
            .kernel
            .pending_owner_exit_retry_deadline()
            .expect("the refused owner close retains one exact retry");
        let prepared = match scheduler.kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
            Some(PendingSelectedOwnerExitDrive::Contained(_)) => {
                panic!("ordinary port-capacity refusal preserves ordinary exit policy")
            }
            Some(PendingSelectedOwnerExitDrive::Deferred)
            | Some(PendingSelectedOwnerExitDrive::Reparked { .. })
            | None => panic!("released port capacity makes the exact terminal ready"),
        };
        assert!(
            scheduler
                .finish_prepared_selected_process_immediately(prepared)
                .is_none()
        );

        assert!(!scheduler.test_contains_resident(&owner));
        assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(false));
        assert!(scheduler.io.port_table.is_empty());
        assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn scheduler_drop_contains_a_parked_prepared_port_close_retry() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let owner = scheduler.test_admit_resident(SpawnOpts::default());
        let marker = std::env::temp_dir().join(format!(
            "dreamvm-scheduler-drop-port-close-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let config = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "read _ || :; printf closed > \"$DREAM_PORT_CLOSE_MARKER\"".to_string(),
            ],
            env: vec![(
                "DREAM_PORT_CLOSE_MARKER".to_string(),
                Some(marker.to_string_lossy().into_owned()),
            )],
            binary_mode: true,
            ..PortConfig::default()
        };
        let handle = tokio::runtime::Handle::current();
        let port = scheduler
            .io
            .port_table
            .open_port(&config, owner.clone(), &handle)
            .expect("register selected owner OS port");
        let data = OwnedTerm::portable_atom(erly_symbols::Atom::known("drop_port_data"));
        match scheduler
            .io
            .port_table
            .set_port_data_owned(&port, data)
            .expect("install selected drop port data")
        {
            SelectedPortDataSet::Stored(update) => {
                update.retire().expect("empty displaced port data retires")
            }
            SelectedPortDataSet::Missing(_) => panic!("selected drop port remains live"),
        }
        let name = scheduler
            .atom_table()
            .intern("drop_port_service")
            .expect("intern selected port service name");
        scheduler
            .kernel
            .with_resident_ops(|residents| residents.register_port(name.clone(), port.clone()))
            .expect("register selected port service");
        let services = scheduler.kernel.services.clone();
        scheduler
            .io
            .port_table
            .fail_next_monitor_down_reservation_for_test();

        scheduler.terminate_process_immediately(&owner, ExitReason::Normal);

        assert!(scheduler.test_contains_resident(&owner));
        assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(true));
        assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 1);
        drop(scheduler);

        assert!(services.name_of_port(&port).is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !marker.is_file() {
            assert!(
                std::time::Instant::now() < deadline,
                "scheduler drop left the OS child waiting for command EOF"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            std::fs::read_to_string(&marker).expect("read scheduler-drop close marker"),
            "closed"
        );
        let _ = std::fs::remove_file(marker);
    }
}
