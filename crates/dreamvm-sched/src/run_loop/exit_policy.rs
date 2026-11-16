//! Application-exit policy: process exit cleanup and node teardown.

use dreamvm_node_substrate::{SupervisedHostTaskOutcome, SupervisedHostTaskRole};

use dreamvm_process::{ExitReason, RegName};

use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;

use crate::RunResult;
use crate::{CrossSchedSignal, Scheduler};

type SchedulerExitValue = OwnedTerm;

impl Scheduler {
    /// Cancel remaining native hosts after the managed application drain.
    #[doc(hidden)]
    pub fn begin_hosted_shutdown(&mut self) {
        use crate::process_kernel::{ResidentTerminalPrepareError, ResidentTerminalStart};
        use crate::resident_store::ResidentSeatError;

        let pids = self.kernel.hosted_shutdown_pids();
        for pid in pids {
            let selected = match self.kernel.select_hosted_shutdown(&pid) {
                Ok(selected) => selected,
                Err(
                    ResidentTerminalPrepareError::CleanupAllocation
                    | ResidentTerminalPrepareError::Resident(ResidentSeatError::Allocation),
                ) => continue,
                Err(error) => panic!("shutdown hosted terminal authority changed: {error:?}"),
            };
            match selected {
                ResidentTerminalStart::Ready(selected) => {
                    self.finish_selected_process_immediately(selected, 0);
                }
                ResidentTerminalStart::Prepared(prepared) => {
                    let _ = self.finish_prepared_selected_process_immediately(prepared);
                }
                ResidentTerminalStart::Deferred | ResidentTerminalStart::Missing => {}
            }
        }
    }

    /// Retire native Resource sockets after canonical Port link signals have
    /// entered their original Home lanes. Connected ownership is not a Port
    /// process-death authority. Native backing closes synchronously without
    /// borrowing an ambient Tokio runtime.
    pub(super) fn close_owned_ports_with_reason(
        &mut self,
        pid: &DreamPid,
        reason: &SchedulerExitValue,
    ) {
        self.env.migration_override.remove(pid);
        self.env.inet_monitor_registry.remove_watcher(pid);
        dreamvm_bif_inet::close_owned_sockets_for_owner_with_owned_reason(
            &self.env.tcp_registry,
            &self.env.inet_monitor_registry,
            pid,
            reason,
        );
        dreamvm_bif_inet::close_owned_udp_for_owner_with_owned_reason(
            &self.env.udp_registry,
            &self.env.inet_monitor_registry,
            pid,
            reason,
        );
        self.env.prim_socket_registry.close_owned_by(pid);
    }

    /// Publish or discard selected busy-port system-monitor events from their
    /// guarded rootless FIFO.
    pub(super) fn flush_busy_port_suspends(&mut self) {
        loop {
            let mut suspends = self.io.port_table.guard_busy_suspends();
            let Some((suspended, port)) = suspends.front() else {
                break;
            };
            let suspended = suspended.clone();
            let port = port.clone();
            if !suspends.front_recipients_frozen() {
                let sessions = match dreamvm_bif_erlang::trace::system_monitor_sessions_on(
                    &self.env.vm_registries,
                ) {
                    Ok(sessions) => sessions,
                    Err(_) => break,
                };
                let mut recipients = Vec::new();
                if recipients.try_reserve_exact(sessions.len()).is_err() {
                    break;
                }
                for (_, snapshot) in sessions {
                    if snapshot.busy_port
                        && let Some(receiver) = snapshot.pid
                    {
                        recipients.push(receiver);
                    }
                }
                suspends.freeze_front_recipients(recipients);
            }
            while let Some(monitor) = suspends.next_front_recipient() {
                let plan = match dreamvm_port::prepare_selected_busy_port_plan(&suspended, &port) {
                    Ok(plan) => plan,
                    Err(_) => return,
                };
                if self
                    .kernel
                    .publish_selected_system_message(monitor, plan)
                    .is_err()
                {
                    return;
                }
                suspends.mark_front_recipient_delivered();
            }
            let _event = suspends
                .commit_front()
                .expect("all frozen busy-port recipients completed before FIFO commit");
        }
    }

    /// Publish selected port-monitor DOWNs from their guarded source FIFO.
    pub(super) fn flush_port_monitor_downs(&mut self) {
        let local_node = self.kernel.state().local_node();
        loop {
            let older_prefix_target = {
                let downs = self.io.port_table.guard_monitor_downs();
                let Some(front) = downs.publishable_front() else {
                    break;
                };
                front
                    .owner_exit_receipt
                    .as_ref()
                    .map(|_| front.observer.clone())
            };
            if let Some(observer) = older_prefix_target
                && !self.drain_older_port_down_arrivals(&observer)
            {
                break;
            }
            let mut downs = self.io.port_table.guard_monitor_downs();
            let Some(front) = downs.publishable_front() else {
                break;
            };
            let publication = if self.kernel.contains_resident(&front.observer) {
                let (plan, owned) =
                    match dreamvm_port::prepare_selected_port_monitor_down_plan(front, &local_node)
                    {
                        Ok(prepared) => prepared,
                        Err(_) => break,
                    };
                match self.kernel.publish_selected_port_monitor_down_plan(
                    &front.observer,
                    front.mref.clone(),
                    plan,
                    owned,
                ) {
                    Ok(publication) => publication,
                    Err(_) => break,
                }
            } else if self.kernel.resident_is_alive_observed(&front.observer) {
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
                        front.observer.clone(),
                        front.mref.clone(),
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
                let _ = self.kernel.with_resident_mut(&down.observer, |process| {
                    process.take_selected_port_monitor_origin(&down.mref)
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
    pub(crate) fn cleanup_owned_ets_tables(&mut self, pid: &DreamPid) {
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
            if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(table);
            })) {
                crate::host_attachment::retire_panic_contained(incident);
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

            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                let _ = self.finish_prepared_selected_process_immediately(prepared);
                return;
            }
        };
        self.finish_selected_process_immediately(selected, 0);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn terminate_process_apply_admission_incident(
        &mut self,
        pid: &DreamPid,
        ack: dreamvm_node_substrate::ProcessApplyAck,
        incident: Option<crate::host_attachment::HostPanic>,
    ) {
        match self
            .kernel
            .select_process_apply_admission_incident(pid, ack, incident)
            .expect("a failed apply retains exact original terminal authority")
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

    /// Close one published child whose builder failed before acceptance.
    ///
    /// Admission prepares the selected reason before resident publication.
    /// This terminal moves it into the ordinary complete owner-exit fanout,
    /// then applies the same scheduler-owned cleanup and retry policy as every
    /// other immediate selected exit.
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

    /// Finish the rootless completion fence for one deferred selected host.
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
        if let Some(completion) = self.finish_prepared_selected_process_immediately(prepared) {
            let _ = self.settle_active_beam_completion(completion);
        }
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

            crate::process_kernel::ResidentTerminalStart::Prepared(prepared) => {
                let _ = self.finish_prepared_selected_process_immediately(prepared);
                return;
            }
        };
        self.finish_selected_process_immediately(selected, 0);
    }

    /// Prepare, clean, publish, and close one selected owner-exit terminal.
    ///
    /// Recoverable storage failures retain the exact move-only reason and
    /// attachment in the purpose-bound pending index. No external cleanup is
    /// visible until source fanout succeeds. Representation capacity escalates
    /// once to the rootless `system_limit` reason; structural violations are
    /// retained before the scheduler fails fast.
    pub(super) fn finish_selected_process_immediately(
        &mut self,
        selected: crate::process_kernel::SelectedResidentTerminal,
        attempt: u8,
    ) {
        self.finish_selected_process_immediately_inner(selected, attempt, true);
    }

    fn finish_selected_process_immediately_inner(
        &mut self,
        mut selected: crate::process_kernel::SelectedResidentTerminal,
        attempt: u8,
        arm_retry_wake: bool,
    ) {
        let prepared = {
            match self.kernel.prepare_selected_resident_terminal(selected) {
                // Exact startup-close preparation advances its newly published
                // owner-exit claim once and returns the same prepared cleanup tail.
                Ok(Some(prepared)) => prepared,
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
                                Ok(Some(prepared)) => prepared,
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

    /// Cancel withheld system edges while completing the original selected
    /// close. Teardown never reconstructs a halt for an already extracted tail.
    pub(crate) fn finish_system_slot_close_for_shutdown(
        &mut self,
        mut prepared: crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> std::thread::Result<()> {
        let pid = prepared.pid().clone();
        if !prepared.scheduler_cleanup_complete() {
            let classic = prepared
                .cancel_classic_birth_before_close(&mut self.kernel, &mut self.io.port_table);
            prepared.retain_preclose_panic(classic);
            let immediate_halt = matches!(
                self.env.halt_cell.get(),
                Some((_, crate::environment::HaltKind::Immediate))
            );
            let mut attempt = 0;
            if !immediate_halt {
                loop {
                    match prepared.advance_ets_fixation_exit(&self.env.resident_ets_registry, 64) {
                        Ok(true) => break,
                        Ok(false) => {
                            attempt = 0;
                            std::thread::yield_now();
                        }
                        Err(dreamvm_ets::ResidentEtsFixationRejection::Allocation) => {
                            crate::process_kernel::wait_selected_cleanup_admission(&mut attempt);
                        }
                        Err(failure) => panic!(
                            "withheld close fixation release violates its invariant: {failure:?}"
                        ),
                    }
                }
            }
            let ports = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.close_owned_ports_with_reason(&pid, prepared.reason())
            }));
            if let Err(incident) = ports {
                prepared.retain_preclose_panic(Err(incident));
            }
            // Physical teardown is independent of ordinary linked Port exit
            // delivery and still closes every local connected-owner seat.
            let retired = super::shutdown_retire_ports(
                &mut self.io.port_table,
                &self.env.vm_registries,
                &self.kernel.services,
                Some(&pid),
            );
            if let Some(incident) = retired {
                prepared.retain_preclose_panic(Err(incident));
            }
            let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if immediate_halt {
                    if let Some(incident) = self
                        .env
                        .resident_ets_registry
                        .shutdown_owner_without_heir(&pid, drop)
                    {
                        std::panic::resume_unwind(incident);
                    }
                } else {
                    self.cleanup_owned_ets_tables(&pid);
                }
                self.cleanup_owned_resources(&pid);
            }));
            prepared.retain_preclose_panic(cleanup);
            prepared.finish_scheduler_cleanup();
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.kernel
                .finish_prepared_selected_resident_terminal(prepared);
        }))
    }

    /// Apply scheduler-owned cleanup and close one already prepared selected
    /// owner exit. Active BEAM preparation reaches this tail only after its
    /// current-slot prefix was folded under the withdrawn running inventory.
    pub(crate) fn finish_prepared_selected_process_immediately(
        &mut self,
        mut prepared: crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> Option<(Option<RunResult>, super::PostBeamSlotEffect)> {
        if prepared.requires_containment() {
            return self.finish_contained_prepared_selected_process_immediately(prepared);
        }
        prepared = self.gate_selected_name_trace_close(prepared)?;
        prepared = self.gate_selected_ets_fixation_close(prepared)?;
        let pid = prepared.pid().clone();
        let preserve_transient_route = prepared.active_completion_preserves_transient_route();
        let node_down = prepared.was_application_controller()
            && !prepared
                .reason()
                .as_portable_atom()
                .is_some_and(|atom| matches!(atom.as_str(), "normal" | "shutdown"));
        if !prepared.scheduler_cleanup_complete() {
            let classic = prepared
                .cancel_classic_birth_before_close(&mut self.kernel, &mut self.io.port_table);
            prepared.retain_preclose_panic(classic);
            let (ready, incident) = self.kernel.prepare_preclose_selected_exit_traces(
                &mut self.io.port_table,
                &mut prepared,
                self.id.get(),
            );
            if let Some(incident) = incident {
                prepared.retain_preclose_panic(Err(incident));
            }
            if !ready {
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
            // OTP traces process exit before continuing into owned-port cleanup.
            // Taking the complete prepared cohort before a retry prevents replay.
            let trace = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.kernel
                    .commit_prepared_selected_exit_trace(&mut self.io.port_table, &mut prepared)
            }));
            let (ready, incident) = match trace {
                Ok(outcome) => outcome,
                Err(incident) => (true, Err(incident)),
            };
            prepared.retain_preclose_panic(incident);
            if !ready {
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
            // Keep the exact original Home request in this prepared close on
            // ingress refusal. Earlier accepted endpoints cannot be replayed.
            let classic_ready =
                prepared.advance_classic_port_exit(&self.io.port_table, &mut self.kernel, 64);
            let classic_ready = match classic_ready {
                Ok(ready) => ready,
                Err(dreamvm_port::PortIdentityError::Storage) => false,
                Err(failure) => {
                    panic!("prepared owner exit retains local Port identities: {failure:?}")
                }
            };
            if !classic_ready {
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
            let port_cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.close_owned_ports_with_reason(&pid, prepared.reason())
            }));
            match port_cleanup {
                Ok(()) => {}

                Err(incident) => prepared.retain_preclose_panic(Err(incident)),
            }
            let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if !preserve_transient_route
                    && let Some(key) = self.apply_result_route_key(&pid)
                    && let Some(crate::io::ApplyResultRoute::EvalAlias { alias }) =
                        self.io.apply_result_routes.remove(&key)
                    && let Some(parts) = alias.local_parts(self.kernel.state().identity_domain())
                {
                    self.io.eval_runners.remove(parts);
                }
                self.cleanup_owned_ets_tables(&pid);
                self.cleanup_owned_resources(&pid);
            }));
            prepared.retain_preclose_panic(cleanup);
            prepared.finish_scheduler_cleanup();
        }
        let mut prepared = self.gate_selected_physical_close(prepared)?;
        let completion = prepared.take_active_completion();
        let normal_exit = prepared
            .reason()
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "normal");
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
                        crate::SchedulerRunError::OwnedUncaughtException(exception),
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
        active_completion.map(|(result, post_effect)| {
            let result = match result {
                Some(RunResult::Exception(
                    pid,
                    crate::SchedulerRunError::OwnedUncaughtException(exception),
                )) if normal_exit && exception.class() == dreamvm_error::Class::Exit => {
                    let (_, _, reason, stacktrace) = exception.into_parts();
                    // Physical close is complete. The exact exit reason becomes
                    // the result; the unused trace retires outside owner loans.
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(stacktrace)))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                        tracing::error!("normal exit stacktrace retirement contained a panic");
                    }
                    Some(RunResult::Exited(
                        pid,
                        crate::SchedulerExitReason::Normal,
                        reason,
                    ))
                }
                result => result,
            };
            (result, post_effect)
        })
    }

    /// Finish scheduler-owned cleanup for a structurally contained exit.
    ///
    /// The still-valid prepared external reason may close ports and determine
    /// node policy. The complete prepared relationship retirement still
    /// publishes so peer halves cannot leak, while invalid scheduler-only
    /// supplemental policy remains suppressed. Cleanup panics are retained
    /// until the exact resident and directory claim reach physical close.
    fn finish_contained_prepared_selected_process_immediately(
        &mut self,
        mut prepared: crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> Option<(Option<RunResult>, super::PostBeamSlotEffect)> {
        prepared = self.gate_selected_name_trace_close(prepared)?;
        prepared = self.gate_selected_ets_fixation_close(prepared)?;
        let pid = prepared.pid().clone();
        let preserve_transient_route = prepared.active_completion_preserves_transient_route();
        let node_down = prepared.was_application_controller()
            && !prepared
                .reason()
                .as_portable_atom()
                .is_some_and(|atom| matches!(atom.as_str(), "normal" | "shutdown"));
        if !prepared.scheduler_cleanup_complete() {
            let classic = prepared
                .cancel_classic_birth_before_close(&mut self.kernel, &mut self.io.port_table);
            prepared.retain_preclose_panic(classic);
            let (ready, incident) = self.kernel.prepare_preclose_selected_exit_traces(
                &mut self.io.port_table,
                &mut prepared,
                self.id.get(),
            );
            if let Some(incident) = incident {
                prepared.retain_preclose_panic(Err(incident));
            }
            if !ready {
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
            let trace = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.kernel
                    .commit_prepared_selected_exit_trace(&mut self.io.port_table, &mut prepared)
            }));
            let (ready, incident) = match trace {
                Ok(outcome) => outcome,
                Err(incident) => (true, Err(incident)),
            };
            prepared.retain_preclose_panic(incident);
            if !ready {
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
            // Keep the exact original Home request in this prepared close on
            // ingress refusal. Earlier accepted endpoints cannot be replayed.
            let classic_ready =
                prepared.advance_classic_port_exit(&self.io.port_table, &mut self.kernel, 64);
            let classic_ready = match classic_ready {
                Ok(ready) => ready,
                Err(dreamvm_port::PortIdentityError::Storage) => false,
                Err(failure) => {
                    panic!("prepared owner exit retains local Port identities: {failure:?}")
                }
            };
            if !classic_ready {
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
            let port_cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.close_owned_ports_with_reason(&pid, prepared.reason())
            }));
            match port_cleanup {
                Ok(()) => {}

                Err(incident) => prepared.retain_preclose_panic(Err(incident)),
            }
            let cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if !preserve_transient_route
                    && let Some(key) = self.apply_result_route_key(&pid)
                    && let Some(crate::io::ApplyResultRoute::EvalAlias { alias }) =
                        self.io.apply_result_routes.remove(&key)
                    && let Some(parts) = alias.local_parts(self.kernel.state().identity_domain())
                {
                    self.io.eval_runners.remove(parts);
                }
                self.cleanup_owned_ets_tables(&pid);
                self.cleanup_owned_resources(&pid);
            }));
            prepared.retain_preclose_panic(cleanup);
            prepared.finish_scheduler_cleanup();
        }
        let mut prepared = self.gate_selected_physical_close(prepared)?;
        let completion = prepared.take_active_completion();
        let normal_exit = prepared
            .reason()
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "normal");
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
                        crate::SchedulerRunError::OwnedUncaughtException(exception),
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
        active_completion.map(|(result, post_effect)| {
            let result = match result {
                Some(RunResult::Exception(
                    pid,
                    crate::SchedulerRunError::OwnedUncaughtException(exception),
                )) if normal_exit && exception.class() == dreamvm_error::Class::Exit => {
                    let (_, _, reason, stacktrace) = exception.into_parts();
                    // Physical close is complete. The exact exit reason becomes
                    // the result; the unused trace retires outside owner loans.
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(stacktrace)))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                        tracing::error!("normal exit stacktrace retirement contained a panic");
                    }
                    Some(RunResult::Exited(
                        pid,
                        crate::SchedulerExitReason::Normal,
                        reason,
                    ))
                }
                result => result,
            };
            (result, post_effect)
        })
    }

    /// Release canonical table fixations before owner transfer or deletion.
    /// A bounded progress slice reparks the same prepared close immediately;
    /// allocation refusal alone uses the existing admission backoff.
    fn gate_selected_ets_fixation_close(
        &mut self,
        mut prepared: crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> Option<crate::process_kernel::PreparedSelectedResidentTerminal> {
        use dreamvm_ets::ResidentEtsFixationRejection as Failure;
        if prepared.scheduler_cleanup_complete() {
            return Some(prepared);
        }
        let (ready, allocation_refused) =
            match prepared.advance_ets_fixation_exit(&self.env.resident_ets_registry, 64) {
                Ok(ready) => (ready, false),
                Err(Failure::Allocation) => (false, true),
                Err(failure) => {
                    panic!("selected exit fixation preparation violates its invariant: {failure:?}")
                }
            };
        if ready {
            return Some(prepared);
        }
        let (attempt, delay) = if allocation_refused {
            let attempt = prepared.retry_attempt().saturating_add(1);
            (
                attempt,
                crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt),
            )
        } else {
            (0, 0)
        };
        self.kernel.park_prepared_selected_owner_exit_retry(
            prepared,
            attempt,
            dreamvm_timer::now_ms().saturating_add(delay),
        );
        self.schedule_timer_wake(delay);
        None
    }

    /// A committed name change publishes its captured cohort before exit tracing.
    fn gate_selected_name_trace_close(
        &mut self,
        mut prepared: crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> Option<crate::process_kernel::PreparedSelectedResidentTerminal> {
        match prepared
            .advance_committed_name_trace_before_close(&mut self.kernel, &mut self.io.port_table)
        {
            Ok(true) => Some(prepared),
            Err(incident) => {
                prepared.retain_preclose_panic(Err(incident));
                Some(prepared)
            }
            Ok(false) => {
                let attempt = prepared.retry_attempt().saturating_add(1);
                let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt);
                self.kernel.park_prepared_selected_owner_exit_retry(
                    prepared,
                    attempt,
                    dreamvm_timer::now_ms().saturating_add(delay),
                );
                self.schedule_timer_wake(delay);
                None
            }
        }
    }

    /// Admit the late source-free edge before consuming the original close.
    /// Cleanup is already complete; destination refusal retains that phase and
    /// the original terminal rather than replaying scheduler-owned cleanup.
    fn gate_selected_physical_close(
        &mut self,
        mut prepared: crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> Option<crate::process_kernel::PreparedSelectedResidentTerminal> {
        if prepared.accepted_port_trace_receipts_pending(&mut self.kernel) {
            let attempt = prepared.retry_attempt().saturating_add(1);
            let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt);
            self.kernel.park_prepared_selected_owner_exit_retry(
                prepared,
                attempt,
                dreamvm_timer::now_ms().saturating_add(delay),
            );
            self.schedule_timer_wake(delay);
            return None;
        }
        if prepared.schedule_close_handed_off() {
            return Some(prepared);
        }
        if !self.pending_profile_events.schedule_pair_fits() {
            let attempt = prepared.retry_attempt().saturating_add(1);
            let delay = crate::process_kernel::selected_owner_exit_retry_delay_ms(attempt);
            self.kernel.park_prepared_selected_owner_exit_retry(
                prepared,
                attempt,
                dreamvm_timer::now_ms().saturating_add(delay),
            );
            self.schedule_timer_wake(delay);
            return None;
        }
        let capture = crate::process_kernel::PendingSelectedScheduleCapture {
            tracee: prepared.pid().clone(),
            resume_generation: None,
            operation: dreamvm_trace::registry::SelectedScheduleTraceOperation::OutExited,
            mfa: None,
            scheduler_id: self.id.get(),
        };
        let event = capture.capture(&self.env.vm_registries);
        prepared.hand_off_schedule_close();
        match event {
            Ok(None) => return Some(prepared),
            Ok(Some(event)) => self.pending_profile_events.push_schedule(event),
            Err(()) => self.pending_profile_events.push_capture(capture),
        }
        let pid = prepared.pid().clone();
        self.pending_profile_events
            .push_completed_slot(crate::PendingSelectedCompletedSlot {
                turn_completion: crate::BeamTurnCompletion::ScheduleOut,
                driven: crate::process_kernel::DrivenBeam {
                    value: (RunResult::Waiting(pid), super::PostBeamSlotEffect::None),
                    prepared_terminal: Some(prepared),
                    owner_exit_retry_delay_ms: None,
                },
                on_load_effect: None,
                gc_start_trace_pending: false,
                cleanup_incident: None,
            });
        None
    }

    /// Drive one bounded FIFO pass over due selected owner-exit retries.
    #[inline]
    pub(super) fn drain_pending_selected_owner_exits(
        &mut self,
    ) -> Option<(Option<RunResult>, super::PostBeamSlotEffect)> {
        let candidates = self.kernel.pending_owner_exit_retry_len();
        if candidates == 0 {
            return None;
        }
        self.drain_pending_selected_owner_exits_slow(candidates)
    }

    #[cold]
    #[inline(never)]
    fn drain_pending_selected_owner_exits_slow(
        &mut self,
        candidates: usize,
    ) -> Option<(Option<RunResult>, super::PostBeamSlotEffect)> {
        let now = dreamvm_timer::now_ms();
        let mut active_completion = None;
        for _ in 0..candidates {
            let Some((pid, generation, entry_published, cleanup_complete)) =
                self.kernel.due_owner_exit_schedule_entry(now)
            else {
                break;
            };
            // A cleanup-complete close is only retrying its final edge. It
            // does not enter another exiting execution slice.
            if !cleanup_complete {
                if !self.pending_profile_events.schedule_pair_fits() {
                    break;
                }
                if !entry_published {
                    let capture = crate::process_kernel::PendingSelectedScheduleCapture {
                        tracee: pid.clone(),
                        resume_generation: Some(generation),
                        operation:
                            dreamvm_trace::registry::SelectedScheduleTraceOperation::InExiting,
                        mfa: None,
                        scheduler_id: self.id.get(),
                    };
                    match capture.capture(&self.env.vm_registries) {
                        Err(()) => {
                            self.pending_profile_events.push_capture(capture);
                            break;
                        }
                        Ok(None) => {}
                        Ok(Some(mut event)) => {
                            match self
                                .kernel
                                .publish_schedule_trace(&mut self.io.port_table, &mut event)
                            {
                                Err(()) => {
                                    self.pending_profile_events.push_schedule(event);
                                    break;
                                }
                                Ok((work, incident)) => {
                                    self.env
                                        .vm_registries
                                        .runtime_metrics
                                        .add_reductions(work as u64);
                                    if let Err(incident) = incident {
                                        crate::host_attachment::retire_panic_contained(incident);
                                    }
                                }
                            }
                        }
                    }
                }
                self.kernel
                    .consume_owner_exit_schedule_entry(&pid, generation);
            }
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
                crate::process_kernel::PendingSelectedOwnerExitDrive::Reparked => {}
            }
            if !cleanup_complete
                && self
                    .kernel
                    .owner_exit_schedule_slice_is_parked(&pid, generation)
            {
                let capture = crate::process_kernel::PendingSelectedScheduleCapture {
                    tracee: pid,
                    resume_generation: None,
                    operation: dreamvm_trace::registry::SelectedScheduleTraceOperation::OutExiting,
                    mfa: None,
                    scheduler_id: self.id.get(),
                };
                match capture.capture(&self.env.vm_registries) {
                    Ok(None) => {}
                    Ok(Some(event)) => {
                        self.pending_profile_events.push_schedule(event);
                        break;
                    }
                    Err(()) => {
                        self.pending_profile_events.push_capture(capture);
                        break;
                    }
                }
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

    /// Publish one local node-teardown exit through the selected resident
    /// signal terminal, retaining the exact carrier at the scheduler FIFO
    /// head when destination preparation refuses capacity.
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
            self.shutdown_controller_pid = Some(controller.clone());
            self.publish_selected_node_teardown_exit(controller, parent, shutdown);
            return;
        }

        // Isolated scheduler tests and deliberately minimal runtimes may have
        // no application controller. Preserve their bounded direct fallback.
        let masters = match self.running_application_masters() {
            Ok(masters) => masters,
            Err(error) => {
                tracing::warn!(
                    ?error,
                    "application master teardown observation is unavailable"
                );
                return;
            }
        };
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

            self.publish_selected_node_teardown_exit(master, from.clone(), shutdown.clone());
        }
    }
}

#[cfg(test)]
mod selected_node_teardown_tests {
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_process::{ProcessStatus, SpawnOpts};
    use dreamvm_term::OwnedTerm;

    use crate::Scheduler;

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_reaches_a_sibling_controller_and_its_primary_port() {
        let primary =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let mut schedulers = crate::SchedulerSet::build(primary, 4).into_schedulers();
        let controller = schedulers[3].test_admit_resident(SpawnOpts::default());
        let name = schedulers[0]
            .atom_table()
            .intern("application_controller")
            .unwrap();
        assert!(
            schedulers[3]
                .test_with_resident_ops(
                    |residents| residents.register_name(name.clone(), controller.clone())
                )
                .is_ok()
        );
        schedulers[3]
            .test_with_resident_mut_rescheduled(&controller, |process| {
                process.status = ProcessStatus::Waiting;
            })
            .unwrap();
        let parent = schedulers[0].runtime_helper_pid.clone();
        schedulers[0].record_boot_parent(parent);
        let port = schedulers[0]
            .port_table_mut()
            .open_port(
                &dreamvm_port::PortConfig {
                    program: "/bin/cat".into(),
                    ..Default::default()
                },
                controller.clone(),
                &tokio::runtime::Handle::current(),
            )
            .unwrap();
        schedulers[0].begin_cooperative_shutdown();
        schedulers[0].begin_shutdown_drain();
        // Drive only the recipient until its name is withdrawn. Its port
        // close still needs the primary, so semantic death is not completion.
        for _ in 0..64 {
            schedulers[3].run_one();
            if schedulers[0].kernel.services.whereis_name(&name).is_none() {
                break;
            }
        }
        assert!(schedulers[0].kernel.services.whereis_name(&name).is_none());
        assert!(schedulers[3].test_contains_resident(&controller));
        assert!(schedulers[0].graceful_shutdown_pending());
        for _ in 0..256 {
            for scheduler in &mut schedulers {
                scheduler.run_one();
            }
            if !schedulers[0].graceful_shutdown_pending() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(!schedulers[0].graceful_shutdown_pending());
        assert!(!schedulers[3].test_contains_resident(&controller));
        assert!(!schedulers[0].port_table_mut().is_port_open(&port).unwrap());
    }

    #[test]
    fn local_teardown_enters_the_resident_signal_terminal_and_wakes() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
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

        // The accepted teardown carrier wakes through its original arrival
        // Action. Installation precedes the signal-terminal observation.
        assert!(scheduler.kernel.resident_has_staged_ingress(&target));
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging(&target, None),
            crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false,
            }
        ));

        let (status, signals) = scheduler
            .test_with_resident(&target, |process| {
                (process.status.clone(), process.inbox.signal_len())
            })
            .expect("the selected teardown target remains resident");
        // A taskless owner is woken through canonical Service membership,
        // rather than queued as bytecode with no execution payload.
        assert_eq!(status, ProcessStatus::Waiting);
        assert_eq!(signals, 1);
        assert!(
            scheduler
                .kernel
                .residents
                .resident_has_pending_service(&target)
                .unwrap()
        );
        for _ in 0..64 {
            scheduler.run_one();
            if !scheduler.test_contains_resident(&target) {
                break;
            }
        }
        assert!(
            !scheduler.test_contains_resident(&target),
            "the original shutdown signal physically closes the taskless target"
        );
        assert!(!scheduler.kernel.resident_has_staged_ingress(&target));
    }
}

#[cfg(all(test, feature = "fault-inject"))]
mod selected_port_owner_close_retry_tests {
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_port::{PortConfig, SelectedPortDataSet};
    use dreamvm_process::{ExitReason, SpawnOpts};
    use dreamvm_term::OwnedTerm;

    use crate::{Scheduler, process_kernel::PendingSelectedOwnerExitDrive};

    #[tokio::test(flavor = "current_thread")]
    async fn refusal_keeps_process_and_port_live_until_exact_retry_commits() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let clock = scheduler.enable_virtual_clock();
        clock.freeze();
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

        // Ordinary receipt-pending is not evidence that close preparation ran.
        // Drive the actual Home ingress and original receipt at real VM-clock
        // deadlines until the named capacity refusal is actually consumed.
        for _ in 0..128 {
            scheduler.run_one();
            if !scheduler
                .io
                .port_table
                .monitor_down_reservation_failure_pending_for_test()
            {
                break;
            }
            clock.advance(std::time::Duration::from_millis(2));
        }
        assert!(
            !scheduler
                .io
                .port_table
                .monitor_down_reservation_failure_pending_for_test()
        );
        assert!(scheduler.test_contains_resident(&owner));
        assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(true));
        assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 1);
        let first_due = scheduler
            .kernel
            .pending_owner_exit_retry_deadline()
            .unwrap();
        let first_delay = scheduler.time_until_next_timer().unwrap();
        let first_delay_ms = u64::try_from(first_delay.as_millis()).unwrap();
        assert!(first_delay_ms > 0 && first_delay_ms < 512);

        // The same original Home close remains refused and its receipt has not
        // settled. Another failure at that head must retain exponential backoff,
        // rather than treating an ordinary wait as endpoint progress.
        scheduler
            .io
            .port_table
            .fail_next_monitor_down_reservation_for_test();
        clock.advance(first_delay);
        for _ in 0..64 {
            scheduler.run_one();
            if !scheduler
                .io
                .port_table
                .monitor_down_reservation_failure_pending_for_test()
            {
                break;
            }
        }
        assert!(
            !scheduler
                .io
                .port_table
                .monitor_down_reservation_failure_pending_for_test()
        );
        assert!(scheduler.test_contains_resident(&owner));
        assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(true));
        assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 1);
        assert_eq!(
            scheduler.kernel.pending_owner_exit_retry_deadline(),
            Some(first_due + 2 * first_delay_ms)
        );

        // Release only the injected failure. The same retained terminal drives
        // its original Home/receipt and physical cleanup through run_one.
        for _ in 0..128 {
            if !scheduler.test_contains_resident(&owner) {
                break;
            }
            if let Some(delay) = scheduler.time_until_next_timer() {
                clock.advance(delay);
            }
            scheduler.run_one();
        }
        assert!(!scheduler.test_contains_resident(&owner));
        assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(false));
        assert!(scheduler.io.port_table.is_empty());
        assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn scheduler_drop_contains_a_parked_prepared_port_close_retry() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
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

        let outcomes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = std::sync::Arc::clone(&outcomes);
        let alias = scheduler
            .vm_identity_domain()
            .mint_ref([77, 0, 0])
            .expect("mint the exact monitored channel alias");
        scheduler
            .kernel
            .state
            .try_insert_monitored_channel_alias(
                alias,
                owner.clone(),
                dreamvm_process::CompletionSender::new_monitored_owned(move |outcome| {
                    observed
                        .lock()
                        .unwrap()
                        .push(outcome.map(|_| "reply".to_owned()).map_err(|reason| {
                            reason
                                .as_portable_atom()
                                .map(|atom| atom.as_str().to_owned())
                        }));
                }),
            )
            .unwrap_or_else(|_| panic!("admit the real owner channel monitor"));
        let directory = scheduler.kernel.state().pid_directory_handle();

        scheduler.terminate_process_immediately(&owner, ExitReason::Normal);

        assert!(scheduler.test_contains_resident(&owner));
        assert_eq!(scheduler.io.port_table.is_port_open(&port), Ok(true));
        assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 1);
        let due = scheduler
            .kernel
            .pending_owner_exit_retry_deadline()
            .expect("the original port refusal retains the prepared close");
        let prepared = match scheduler.kernel.drive_due_pending_owner_exit(due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
            _ => panic!("the original selected terminal becomes prepared"),
        };
        let tracer = scheduler.test_admit_resident(SpawnOpts::default());
        {
            let vm = scheduler.vm_registries();
            let mut sessions = vm.trace_write();
            let reservation = sessions.reserve_selected_tracee(0, 1).unwrap();
            drop(
                sessions
                    .publish_selected_tracee(
                        &reservation,
                        owner.clone(),
                        dreamvm_trace::registry::SelectedTraceePublication::Set {
                            flags: dreamvm_trace::flags::TRACE_SCHED,
                            association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                                dreamvm_trace::registry::SelectedTraceDestination::Process(
                                    tracer.clone(),
                                ),
                            ),
                        },
                    )
                    .expect("publish the exact schedule trace destination"),
            );
        }
        scheduler.pending_profile_events.push_capture(
            crate::process_kernel::PendingSelectedScheduleCapture {
                tracee: owner.clone(),
                resume_generation: None,
                operation: dreamvm_trace::registry::SelectedScheduleTraceOperation::Out,
                mfa: None,
                scheduler_id: scheduler.id.get(),
            },
        );
        scheduler
            .pending_profile_events
            .push_completed_slot(crate::PendingSelectedCompletedSlot {
                turn_completion: crate::BeamTurnCompletion::ScheduleOut,
                driven: crate::process_kernel::DrivenBeam {
                    value: (
                        crate::RunResult::Waiting(owner.clone()),
                        super::super::PostBeamSlotEffect::None,
                    ),
                    prepared_terminal: Some(prepared),
                    owner_exit_retry_delay_ms: None,
                },
                on_load_effect: None,
                gc_start_trace_pending: false,
                cleanup_incident: None,
            });
        crate::process_kernel::ProcessKernel::test_refuse_next_schedule_trace_publication();
        assert!(
            !scheduler.drain_selected_profile_events(),
            "the out publication remains refused"
        );
        assert!(
            scheduler
                .pending_profile_events
                .schedule_front_mut()
                .is_some()
        );
        assert!(scheduler.test_contains_resident(&owner));
        assert!(
            outcomes.lock().unwrap().is_empty(),
            "the original close has not notified its monitor"
        );
        assert_eq!(
            scheduler.test_with_resident(&tracer, |process| process.inbox.message_len()),
            Some(0)
        );
        drop(scheduler);

        assert_eq!(
            directory.directory_generation(&owner),
            None,
            "the retained original close reaches Dead"
        );
        assert_eq!(
            *outcomes.lock().unwrap(),
            vec![Err(Some("normal".to_owned()))],
            "the original monitor tail publishes once without a halt replacement"
        );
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
