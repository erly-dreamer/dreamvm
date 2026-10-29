//! Port start, close, read and control, and socket deliveries.

use crate::process_kernel::*;

impl ProcessKernel {
    /// Join one quiesced classic-inet reader to its old-owner Task.
    ///
    /// The scheduler calls this only after its generic socket-delivery drain
    /// has materialized the retained FIFO and registry queue under the old
    /// owner. The exact final trap is removed only inside the active resident
    /// lease. Registry pause and holder installation then form one local
    /// transaction: a pause error restores the trap before settling the ack,
    /// while a successful pause makes the Task runnable with the move-only
    /// paused source and the same trap in its inet holder.
    #[cfg(feature = "beam")]
    pub(crate) fn accept_selected_inet_control_quiesced(
        &mut self,
        completion: crate::io::SelectedInetControlQuiesced,
    ) -> Result<bool, crate::io::SelectedInetControlQuiesced> {
        if self.residents.claim_current_thread().is_err() {
            return Ok(false);
        }
        let Some(mut lease) = (match self.residents.lease_pid(&completion.caller) {
            Ok(lease) => lease,
            Err(_) => return Ok(false),
        }) else {
            return Ok(false);
        };
        let mut completion = Some(completion);
        let mut allocation_refused = false;
        let admitted = lease
            .with_active_beam(|scope| {
                let (task, _heap_scope, _store_roots, mut resident) = scope.into_parts();
                if resident.process().status != ProcessStatus::TrapWaiting
                    || resident.process().pending_trap.is_none()
                    || task.pending_resident_materialization.is_some()
                {
                    return None;
                }
                if task.pending_resident_materialization.try_admit().is_err() {
                    allocation_refused = true;
                    return None;
                }
                let crate::io::SelectedInetControlQuiesced {
                    caller: exact_caller,
                    new_owner,
                    source,
                    ack,
                } = completion
                    .take()
                    .expect("one inet quiescence completion is consumed once");
                if exact_caller != resident.process().pid || source.old_owner() != &exact_caller {
                    drop(source);
                    drop(ack);
                    return Some(false);
                }
                let final_trap = resident
                    .process_mut()
                    .pending_trap
                    .take()
                    .expect("an admitted inet completion owns its exact final wait");
                match source.pause_registry() {
                    Ok(source) => {
                        assert!(
                            task.pending_resident_materialization
                                .replace(crate::task::PendingResidentMaterialization::InetControl(
                                    crate::task::PendingResidentInetControl::new(
                                        new_owner, source, final_trap, ack,
                                    ),
                                ))
                                .is_none(),
                            "one selected Task owns one inet transfer"
                        );
                        resident.process_mut().status = ProcessStatus::Runnable;
                        Some(true)
                    }
                    Err(result) => {
                        resident.process_mut().pending_trap = Some(final_trap);
                        resident.process_mut().status = ProcessStatus::TrapWaiting;
                        ack.complete(result);
                        Some(false)
                    }
                }
            })
            .ok()
            .flatten();
        match admitted {
            Some(true) => {
                assert!(
                    lease.finish_queued(false),
                    "a joined inet transfer retains its exact BEAM seat"
                );
                Ok(true)
            }
            Some(false) => {
                lease.finish_parked();
                Ok(true)
            }
            None => {
                lease
                    .restore_origin()
                    .expect("a rejected inet completion restores its exact old-owner seat");
                if allocation_refused {
                    Err(completion
                        .expect("admission refusal preserves the original inet completion"))
                } else {
                    Ok(false)
                }
            }
        }
    }

    /// Publish the original Port message through the destination's stable route.
    /// Refusal precedes arrival publication and leaves the source FIFO intact.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_port_message(
        &mut self,
        target: &DreamPid,
        port: &dreamvm_term::Port,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), ()> {
        self.publish_selected_generated_message(
            target,
            plan,
            dreamvm_resources::SelectedMessageFrom::Port(port.clone()),
        )
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "publication refusal returns the original staged report without allocation"
    )]
    pub(crate) fn publish_emulator_report_message(
        &mut self,
        target: &DreamPid,
        message: dreamvm_process::ResidentStagedMessage,
    ) -> Result<(), dreamvm_process::ResidentStagedMessage> {
        let route = match self.state.prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            _ => return Err(message),
        };
        let delivery = match route.prepare_user_message_recover(message) {
            Ok(delivery) => delivery,
            Err((route, message)) => {
                if let Some(incident) = retire_selected_send_values(route) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(message);
            }
        };
        if let Err(incident) = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        }) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        Ok(())
    }

    /// Publish the original Port DOWN with its exact private flush identity.
    /// Reservation precedes heap installation; refusal leaves the source FIFO intact.
    #[cfg(feature = "beam")]
    pub(crate) fn publish_selected_port_monitor_down_plan(
        &mut self,
        target: &DreamPid,
        reference: DreamRef,
        plan: PreparedTermBuildPlan,
        owned: Vec<OwnedTerm>,
    ) -> Result<Option<ResidentMailboxPublicationOutcome>, ResidentMailboxPublicationFailure> {
        self.publish_selected_mailbox_payload(
            target,
            SelectedMailboxPayload::BuildOwned { plan, owned },
            dreamvm_process::InboxMessageTokenPurpose::Preserve,
            false,
            true,
            None,
            Some(reference),
        )
    }

    /// Prepare a natural port-exit route while its guarded EOF source remains
    /// installed in the port table.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_selected_natural_port_exit(
        &self,
        target: &DreamPid,
        port: &dreamvm_term::Port,
        owner_linked: bool,
        reason: Option<&OwnedTerm>,
    ) -> Result<Option<dreamvm_process::PreparedResidentPortExitDelivery>, ()> {
        if !owner_linked {
            return Ok(None);
        }
        match self.state.prepare_resident_port_exit(
            target,
            target,
            port,
            reason.map_or(
                dreamvm_process::PreparedResidentPortExitReason::Normal,
                dreamvm_process::PreparedResidentPortExitReason::Abnormal,
            ),
        ) {
            dreamvm_process::PreparedResidentPortExit::Ready(delivery) => Ok(Some(delivery)),
            dreamvm_process::PreparedResidentPortExit::Missing => Ok(None),
            dreamvm_process::PreparedResidentPortExit::Retry => Err(()),
        }
    }

    /// Publish one prepared off-slot port exit through the scheduler owner.
    #[cfg(feature = "beam")]
    pub(crate) fn commit_selected_natural_port_exit(
        &mut self,
        delivery: dreamvm_process::PreparedResidentPortExitDelivery,
    ) -> std::thread::Result<()> {
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        dreamvm_process::commit_prepared_resident_port_exit(&mut context, delivery).map(drop)
    }

    /// Commit one original Port trace prefix after restoring the resident loan.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_selected_send_port_trace(
        &mut self,
        pid: &DreamPid,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<bool> {
        use crate::task::{
            PendingResidentMaterialization as Purpose, PendingResidentOrdinarySendTrace as Trace,
            PendingResidentSend as Send,
        };
        self.residents
            .claim_current_thread()
            .map_err(|error| Box::new(error) as crate::host_attachment::HostPanic)?;
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .map_err(|error| Box::new(error) as crate::host_attachment::HostPanic)?
        else {
            return Ok(false);
        };
        let mut ordinary = lease
            .with_active_beam(|scope| {
                let (task, _heap, _roots, _resident) = scope.into_parts();
                let Some(Purpose::Send(Send::Prepared { ordinary, .. })) =
                    task.pending_resident_materialization.as_mut()
                else {
                    return None;
                };
                if !ordinary.iter().any(|entry| {
                    matches!(
                        entry,
                        Trace::RoutedPort(_) | Trace::PortBatch { .. } | Trace::PortBatched(_)
                    )
                }) {
                    return None;
                }
                Some(std::mem::take(ordinary))
            })
            .ok()
            .flatten();
        let restored = lease.restore_origin();
        if let Err(error) = restored {
            let mut first = Some(Box::new(error) as crate::host_attachment::HostPanic);
            if let Some(ordinary) = ordinary.take() {
                for entry in ordinary {
                    retain_first_panic(entry.retire(), &mut first);
                }
            }
            return Err(first.expect("original restore refusal"));
        }
        let Some(mut ordinary) = ordinary else {
            return Ok(false);
        };
        let result = self.advance_selected_send_port_trace_prefix(pid, table, &mut ordinary);
        let restored = self
            .with_beam_task_mut(pid, |task| {
                let Some(Purpose::Send(Send::Prepared {
                    ordinary: original, ..
                })) = task.pending_resident_materialization.as_mut()
                else {
                    return false;
                };
                assert!(
                    original.is_empty(),
                    "same original send trace Vec is withdrawn"
                );
                std::mem::swap(original, &mut ordinary);
                true
            })
            .unwrap_or(false);
        if !restored {
            let mut first = result.err();
            for entry in ordinary {
                retain_first_panic(entry.retire(), &mut first);
            }
            return first.map_or(Ok(false), Err);
        }
        result
    }

    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_send_port_trace_prefix(
        &mut self,
        sender: &DreamPid,
        table: &mut dreamvm_port::PortTable,
        ordinary: &mut [crate::task::PendingResidentOrdinarySendTrace],
    ) -> std::thread::Result<bool> {
        use crate::task::PendingResidentOrdinarySendTrace as Trace;
        // Admit all custom arguments before any earlier trace publishes.
        if ordinary
            .iter()
            .any(|entry| matches!(entry, Trace::CustomRecipe { .. } | Trace::ModuleEvent(_)))
        {
            return Ok(false);
        }
        let mut progressed = false;
        for index in 0..ordinary.len() {
            match &ordinary[index] {
                Trace::Dropped => continue,
                Trace::CallbackReady(_) => return Ok(progressed),
                Trace::PreparedModuleEvent(_) => {
                    let Trace::PreparedModuleEvent(event) =
                        std::mem::replace(&mut ordinary[index], Trace::Dropped)
                    else {
                        unreachable!("same prepared callback");
                    };
                    ordinary[index] = Trace::CallbackReady(event);
                    return Ok(true);
                }
                _ => {}
            }
            let entry = std::mem::replace(&mut ordinary[index], Trace::Dropped);
            match entry {
                Trace::Ready(delivery) => {
                    self.record_process_request_send_publication(sender);
                    self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })?;
                    progressed = true;
                }
                Trace::RoutedPort(mut routed) => {
                    let completed = routed.advance(table);
                    if routed.frame.is_none() {
                        self.record_process_request_send_publication(sender);
                    }
                    if !completed {
                        ordinary[index] = Trace::RoutedPort(routed);
                        return Ok(progressed);
                    }
                    progressed = true;
                }
                Trace::PortBatch { mut batch, event } => {
                    self.record_process_request_send_publication(sender);
                    let outcome = batch
                        .commit_next_contained(table)
                        .expect("one original admitted trace frame");
                    // Restore the exact unused batch before any observer source retires.
                    let mut unused = Some(batch);
                    if let Some(next) = ordinary[index + 1..]
                        .iter_mut()
                        .find(|entry| matches!(entry, Trace::PortBatched(_)))
                    {
                        let Trace::PortBatched(event) = std::mem::replace(next, Trace::Dropped)
                        else {
                            unreachable!("same next Port trace");
                        };
                        *next = Trace::PortBatch {
                            batch: unused.take().expect("same remaining batch"),
                            event,
                        };
                    } else {
                        assert!(
                            unused.as_ref().expect("same completed batch").is_empty(),
                            "every original batch frame has its event"
                        );
                    }
                    let delivered = outcome.delivered;
                    let mut first = outcome.retire().err();
                    retain_first_panic(event.retire_with_disposition(delivered), &mut first);
                    if let Some(unused) = unused {
                        retain_first_panic(unused.retire(), &mut first);
                    }
                    return first.map_or(Ok(true), Err);
                }
                other => {
                    ordinary[index] = other;
                    return Ok(progressed);
                }
            }
        }
        Ok(progressed)
    }

    /// Withdraw original live or installed-closing birth sources before close.
    /// The Store ends its exact membership/claim projection before callbacks.
    #[cfg(feature = "beam")]
    pub(crate) fn cancel_running_classic_birth_before_close(
        &mut self,
        pid: &DreamPid,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<()> {
        self.residents
            .claim_current_thread()
            .expect("classic cleanup remains on its Store home");
        let pending = self
            .residents
            .take_shutdown_classic_port_sources(pid)
            .expect("classic cleanup retains exact live or closing authority");
        match pending {
            Some(crate::task::PendingResidentMaterialization::ClassicBirth(pending)) => {
                pending.cancel_and_retire(table)
            }
            Some(crate::task::PendingResidentMaterialization::PrimitivePortConnect(pending)) => {
                pending.retire_after_lease()
            }
            Some(crate::task::PendingResidentMaterialization::ClassicDatagram(pending)) => {
                pending.retire_after_lease(false)
            }
            Some(crate::task::PendingResidentMaterialization::Send(
                crate::task::PendingResidentSend::ClassicDatagram(pending),
            )) => pending.retire_after_lease(),
            Some(_) => unreachable!("only original classic sources qualify"),
            None => Ok(()),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_stopped_emulator_report_message(
        &self,
        recipe: dreamvm_nif::EncodeRecipe,
    ) -> Result<dreamvm_process::ResidentStagedMessage, ()> {
        prepare_emulator_report_message(self.state(), recipe)
    }

    pub(crate) fn exit_process_from_port_signal(&mut self, pid: &DreamPid, reason: ExitReason) {
        match self
            .select_resident_exit_with_terminal_purpose(
                pid,
                reason,
                ResidentExitMode::Ordinary,
                None,
                None,
                true,
                None,
            )
            .expect("a port signal terminal retains exact owner authority")
        {
            ResidentTerminalStart::Ready(selected) => {
                #[cfg(feature = "beam")]
                self.park_selected_owner_exit_retry(selected, 0, dreamvm_timer::now_ms());
                #[cfg(not(feature = "beam"))]
                self.finish_selected_resident_terminal(selected);
            }
            ResidentTerminalStart::Prepared(prepared) => {
                #[cfg(feature = "beam")]
                self.park_prepared_selected_owner_exit_retry(prepared, 0, dreamvm_timer::now_ms());
                #[cfg(not(feature = "beam"))]
                self.finish_prepared_selected_resident_terminal(prepared);
            }
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
        }
    }

    /// Queue the original prepared Port source to its already bound table home.
    /// Local and sibling mutations use this same ordered ingress. The original
    /// caller request and complete X-prefix remain in the caller's Task.
    #[cfg(feature = "beam")]
    #[allow(
        dead_code,
        clippy::result_large_err,
        reason = "original source is retained without extra allocation while consumers are joined"
    )]
    pub(crate) fn enqueue_selected_port_home(
        &self,
        home: usize,
        request: dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest,
    ) -> Result<(), dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest> {
        let request = request.qualify()?;
        let operation = HostOp::SelectedPortHome(request);
        let result = match &self.host_op_router {
            Some(router) => router
                .senders
                .get(home)
                .expect("an original Live Port home has one installed ingress")
                .send_recovering(operation),
            // A standalone kernel has only its own original table. The caller
            // binds its home through that table before preparing this source.
            None => self.captured_host_op_sender().send_recovering(operation),
        };
        match result {
            Ok(()) => Ok(()),
            Err(rejected) => {
                let HostOp::SelectedPortHome(request) = rejected.into_op() else {
                    unreachable!("original Port home refusal returns the same operation")
                };
                Err(request)
            }
        }
    }

    /// Install the VM's nonresident file-device mailbox driver.
    ///
    /// This is a singleton scheduler service, not a native process. It receives
    /// no PID and never enters the resident execution-owner registry.
    ///
    /// # Panics
    ///
    /// Panics if this scheduler already owns a file-device service.
    #[cfg(feature = "beam")]
    pub fn install_file_device_service(&mut self, service: Box<dyn FileDeviceServiceDriver>) {
        assert!(
            self.file_device_service.is_none(),
            "one scheduler owns at most one file-device service"
        );
        self.file_device_service = Some(service);
    }

    /// Preserve the original event source before publishing its target grant.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_selected_port_connect_trace(
        &mut self,
        mut trace: PreparedSelectedPortCloseTrace,
        port: dreamvm_term::Port,
        target: DreamPid,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        trace.storage[0].connect = Some((port, target));
        self.pending_selected_host_relationship = Some(PendingSelectedHostRelationship(
            None,
            Some(trace),
            Vec::new(),
        ));
    }

    /// Withdraw only the source paired with this exact original target grant.
    #[cfg(feature = "beam")]
    pub(crate) fn take_selected_port_connect_trace(
        &mut self,
        port: &dreamvm_term::Port,
        target: &DreamPid,
    ) -> Option<PreparedSelectedPortCloseTrace> {
        let head = self.pending_selected_host_relationship.as_ref()?;
        let trace = head.1.as_ref()?;
        assert!(head.0.is_none() && head.2.is_empty());
        assert!(trace.storage[0].completion.is_none());
        assert!(
            trace.storage[0]
                .connect
                .as_ref()
                .is_some_and(|(original, owner)| original == port && owner == target)
        );
        let mut head = self
            .pending_selected_host_relationship
            .take()
            .expect("same original connect head");
        let mut trace = head.1.take().expect("same original connect event");
        trace.storage[0].connect = None;
        Some(trace)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn retain_selected_port_name_trace(
        &mut self,
        mut trace: PreparedSelectedPortCloseTrace,
        destination: dreamvm_node_substrate::ResidentHostEffects,
        completion: dreamvm_node_substrate::selected_port_home::SelectedPortNameCompletion,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        trace.storage[0].completion = Some(SelectedPortCloseTraceCompletion::NameCaller(
            destination,
            completion,
        ));
        self.pending_selected_host_relationship = Some(PendingSelectedHostRelationship(
            None,
            Some(trace),
            Vec::new(),
        ));
    }

    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_port_name(
        &mut self,
        request: dreamvm_node_substrate::selected_port_home::SelectedPortNameRequest,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship =
            Some(PendingSelectedHostRelationship::from_operation(Some(
                HostOp::SelectedPortName(request),
            )));
    }

    /// Retain an executed close and its trace on the original Home FIFO head.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_selected_port_close_trace(
        &mut self,
        mut trace: PreparedSelectedPortCloseTrace,
        destination: dreamvm_node_substrate::selected_port_home::SelectedPortHomeDestination,
        completion: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCompletion,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        trace.storage[0].completion = Some(SelectedPortCloseTraceCompletion::Caller(
            destination,
            completion,
        ));
        self.pending_selected_host_relationship = Some(PendingSelectedHostRelationship(
            None,
            Some(trace),
            Vec::new(),
        ));
    }

    /// Drive the original accepted start prefix without borrowing caller roots.
    /// Callback failures belong to this head and do not cancel the owed start.
    #[cfg(feature = "beam")]
    fn drive_selected_port_start_prefix(&mut self, table: &mut dreamvm_port::PortTable) -> bool {
        if !self
            .pending_selected_host_relationship
            .as_ref()
            .is_some_and(|head| {
                head.2.first().is_some_and(|source| {
                    matches!(
                        source.port_trace_phase,
                        SelectedPortBirthTracePhase::StartPrefix
                            | SelectedPortBirthTracePhase::StartHost
                            | SelectedPortBirthTracePhase::StartOut
                    )
                })
            })
        {
            return false;
        }
        let mut head = self
            .pending_selected_host_relationship
            .take()
            .expect("same original accepted start head");
        let source = head.2.first_mut().expect("same original start source");
        if source.port_trace_phase == SelectedPortBirthTracePhase::StartPrefix {
            while source.next < source.cohorts.len() {
                let Some(event) = source.cohorts[source.next].as_mut() else {
                    source.next += 1;
                    continue;
                };
                match self.advance_rootless_trace_postlease(table, event) {
                    Err(()) => {
                        self.pending_selected_host_relationship = Some(head);
                        return true;
                    }
                    Ok((_work, incident)) => retain_first_panic(
                        incident,
                        &mut source
                            .port_start
                            .as_mut()
                            .expect("original accepted start")
                            .incident,
                    ),
                }
                let event = source.cohorts[source.next]
                    .take()
                    .expect("one completed original prefix event");
                retain_first_panic(
                    event.retire(),
                    &mut source
                        .port_start
                        .as_mut()
                        .expect("original accepted start")
                        .incident,
                );
                source.next += 1;
            }
            // The prefix is irrevocable. Keep the exact reservation, armed
            // continuation and original result root while host execution joins.
            source.port_trace_phase = SelectedPortBirthTracePhase::StartHost;
        }
        if source.port_trace_phase == SelectedPortBirthTracePhase::StartHost {
            let start = source.port_start.as_mut().expect("same accepted start");
            let identity = start.identity.take().expect("one exact-table reservation");
            let prepared = match identity.attach(table) {
                Ok(prepared) => prepared,
                Err(identity) => {
                    start.identity = Some(identity);
                    self.pending_selected_host_relationship = Some(head);
                    panic!("accepted start must rejoin its exact original table");
                }
            };
            let vm = self
                .vm_registries
                .as_ref()
                .expect("accepted start original VM")
                .clone();
            let handle = start.handle.as_ref().expect("original admitted runtime");
            // Driver start is the original accepted effect. Earlier callback
            // failures and caller cancellation cannot suppress or replay it.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match prepared.prepare_host(handle) {
                    Ok(completed) => {
                        let sessions = vm
                            .trace
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        // Inheritance was published under its original guard,
                        // before callbacks. This guard fences only actual Live.
                        let port = completed.commit();
                        drop(sessions);
                        Ok(port)
                    }
                    Err(error) => Err(error),
                }
            }));
            match outcome {
                Ok(Ok(_port)) => {
                    source.cohorts = [start.out.take(), start.linked.take(), None];
                }
                Ok(Err(error)) => {
                    start.error = Some(error);
                    source.cohorts = [start.out.take(), None, None];
                }
                Err(incident) => {
                    start.host_panicked = true;
                    retain_first_panic(Err(incident), &mut start.incident);
                    source.cohorts = [start.out.take(), None, None];
                }
            }
            source.next = 0;
            source.port_trace_phase = SelectedPortBirthTracePhase::StartOut;
        }
        if source.port_trace_phase == SelectedPortBirthTracePhase::StartOut {
            while source.next < source.cohorts.len() {
                let Some(event) = source.cohorts[source.next].as_mut() else {
                    source.next += 1;
                    continue;
                };
                match self.advance_rootless_trace_postlease(table, event) {
                    Err(()) => {
                        self.pending_selected_host_relationship = Some(head);
                        return true;
                    }
                    Ok((_work, incident)) => retain_first_panic(
                        incident,
                        &mut source
                            .port_start
                            .as_mut()
                            .expect("same accepted start")
                            .incident,
                    ),
                }
                let event = source.cohorts[source.next]
                    .take()
                    .expect("one completed Out event");
                retain_first_panic(
                    event.retire(),
                    &mut source
                        .port_start
                        .as_mut()
                        .expect("same accepted start")
                        .incident,
                );
                source.next += 1;
            }
            let start = source.port_start.as_ref().expect("same completed start");
            if start.error.is_some() || start.host_panicked {
                let vm = self.vm_registries.as_ref().expect("same birth VM");
                let mut sessions = vm
                    .trace
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                sessions.retire_failed_selected_port_trace_birth(
                    source.port_birth.as_mut().expect("same failed birth"),
                    table.identity_domain(),
                );
                drop(sessions);
            }
            let caller = start.caller.clone();
            let resume_ip = start.resume_ip;
            let mut completed = Some(head.2.pop().expect("one completed original start"));
            // A closing caller's endpoint already belongs to its original
            // terminal. Its owed host/Out has completed, but an ordinary Task
            // lender cannot enter that exact closing directory.
            let transferred = self.resident_is_alive(&caller)
                && self.with_beam_task_mut(&caller, |task| {
                use crate::task::PendingResidentMaterialization as Purpose;
                let Some(Purpose::RootlessTrace(waiter)) = task.pending_resident_materialization.as_mut() else {
                    return false;
                };
                if task.interp.ip != resume_ip || !matches!(waiter.port_trace_phase,
                    SelectedPortBirthTracePhase::AwaitStartOut { resume_ip: original } if original == resume_ip) {
                    return false;
                }
                let mut source = completed.take().expect("one original completed source");
                // The preadmitted terminal endpoint is the same caller source;
                // it survives the original wait-to-completion handoff.
                source.start_exit = std::mem::take(&mut waiter.start_exit);
                source.port_trace_phase = SelectedPortBirthTracePhase::StartComplete;
                source.complete = true;
                source.retired = false;
                let old = task.pending_resident_materialization.take();
                task.pending_resident_materialization.set(Some(Purpose::RootlessTrace(source)));
                drop(old); // Empty scalar waiter, no term or callback owners.
                true
            }) == Some(true);
            if transferred {
                let _ = self.nominate_pending_resident_service(&caller, 0, 0);
            } else if let Some(source) = completed.take()
                && let Err(incident) = source.retire()
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        }
        self.pending_selected_host_relationship = Some(head);
        true
    }

    /// Drive the exact accepted close before later Home operations can pass it.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_selected_port_close_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        deliveries: &dreamvm_resources::socket_delivery::SocketDeliveryRegistry,
    ) -> bool {
        let receipt = self
            .pending_selected_host_relationship
            .as_ref()
            .and_then(|head| head.1.as_ref())
            .and_then(|trace| match trace.storage[0].completion.as_ref() {
                Some(SelectedPortCloseTraceCompletion::Driver { receipt, .. }) => receipt.clone(),
                _ => None,
            });
        if let Some(receipt) = receipt
            && !receipt.is_published()
        {
            if matches!(
                self.state.prepare_resident_delivery_route(receipt.owner()),
                Ok(None)
            ) && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    deliveries.complete_missing_tcp_closed_notice(&receipt)
                }))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            if !receipt.is_published() {
                return true;
            }
        }
        if self.drive_selected_port_start_prefix(table) {
            return true;
        }
        if self
            .pending_selected_host_relationship
            .as_ref()
            .is_some_and(|head| {
                head.1.as_ref().is_some_and(|trace| {
                    trace.storage[0]
                        .output_delivery
                        .as_ref()
                        .is_some_and(|(source, _)| source.is_read_episode())
                })
            })
        {
            let head = self
                .pending_selected_host_relationship
                .take()
                .expect("original accepted read head");
            self.drive_selected_read_episode(table, head);
            return true;
        }
        if self
            .pending_selected_host_relationship
            .as_ref()
            .is_some_and(|head| {
                head.1.as_ref().is_some_and(|trace| {
                    trace.storage[0]
                        .input
                        .as_ref()
                        .is_some_and(|(_, ready)| !ready)
                })
            })
        {
            let mut head = self
                .pending_selected_host_relationship
                .take()
                .expect("original input head");
            let trace = head.1.as_mut().expect("original input header");
            let source = &mut trace.storage[0];
            match self.advance_port_control_schedule(table, source) {
                Ok(true) => {}
                Ok(false) | Err(()) => {
                    self.pending_selected_host_relationship = Some(head);
                    return true;
                }
            }
            if let Some(event) = source.event.as_mut() {
                match self.advance_rootless_trace_postlease(table, event) {
                    Err(()) => {
                        self.pending_selected_host_relationship = Some(head);
                        return true;
                    }
                    Ok((_work, incident)) => retain_first_panic(incident, &mut source.incident),
                }
            }
            if let Some(event) = source.event.take() {
                retain_first_panic(event.retire(), &mut source.incident);
            }
            if let Some(routes) = source.routes.take() {
                retain_first_panic(routes.retire(), &mut source.incident);
            }
            if let Some(schedule) = source.control_schedule.as_mut() {
                assert!(schedule.phase == SelectedPortControlSchedulePhase::Receive);
                schedule.phase = SelectedPortControlSchedulePhase::Ready;
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(schedule.message.take())
                    })),
                    &mut source.incident,
                );
            }
            source.input.as_mut().expect("same input phase").1 = true;
            self.pending_selected_host_relationship = Some(head);
            return true;
        }
        if self
            .pending_selected_host_relationship
            .as_ref()
            .is_some_and(|head| !head.2.is_empty())
        {
            let mut head = self
                .pending_selected_host_relationship
                .take()
                .expect("original birth head");
            let source = head.2.first_mut().expect("one original birth source");
            assert!(source.port_trace_phase == SelectedPortBirthTracePhase::Published);
            let mut first = source.terminal_incident.take();
            let mut preparation_work = 0usize;
            let mut arguments_ready = first.is_none();
            use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
            // Both original birth events share the existing preparation budget.
            // No earlier builtin event passes a later unprepared custom event.
            'prepare: for cohort in source.cohorts.iter_mut().flatten() {
                let cohort = &mut **cohort;
                for event in &mut cohort.events {
                    let PreparedSelectedRelationshipTraceEvent::Module(event) = event else {
                        continue;
                    };
                    if preparation_work >= 64 {
                        arguments_ready = false;
                        break 'prepare;
                    }
                    match event.prepare(64 - preparation_work) {
                        Ok(Progress::Pending { work }) => {
                            cohort.work_charged = cohort.work_charged.saturating_add(work);
                            arguments_ready = false;
                            break 'prepare;
                        }
                        Ok(Progress::Complete { work }) => {
                            preparation_work = preparation_work.saturating_add(work);
                            cohort.work_charged = cohort.work_charged.saturating_add(work);
                        }
                        Err(failure) => {
                            retain_first_panic(Err(Box::new(failure)), &mut first);
                            arguments_ready = false;
                            break 'prepare;
                        }
                    }
                }
            }
            if !arguments_ready && first.is_none() {
                source.terminal_incident = first;
                self.pending_selected_host_relationship = Some(head);
                return true;
            }
            while arguments_ready && first.is_none() && source.next < source.cohorts.len() {
                let Some(event) = source.cohorts[source.next].as_mut() else {
                    source.next += 1;
                    continue;
                };
                match self.advance_rootless_trace_postlease(table, event) {
                    Err(()) => {
                        source.terminal_incident = first;
                        self.pending_selected_host_relationship = Some(head);
                        return true;
                    }
                    Ok((_work, incident)) => retain_first_panic(incident, &mut first),
                }
                let event = source.cohorts[source.next]
                    .take()
                    .expect("same completed birth event");
                retain_first_panic(event.retire(), &mut first);
                source.next += 1;
            }
            let source = head.2.pop().expect("one original accepted birth source");
            retain_first_panic(source.retire(), &mut first);
            if let Some(incident) = first {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        }
        if self
            .pending_selected_host_relationship
            .as_ref()
            .is_none_or(|head| {
                head.1.as_ref().is_none_or(|trace| {
                    let source = &trace.storage[0];
                    source.completion.is_none()
                        && !source.control_schedule.as_ref().is_some_and(|schedule| {
                            matches!(
                                schedule.phase,
                                SelectedPortControlSchedulePhase::Out
                                    | SelectedPortControlSchedulePhase::Complete
                            )
                        })
                })
            })
        {
            return false;
        }
        let mut head = self
            .pending_selected_host_relationship
            .take()
            .expect("original close head");
        let mut trace = head.1.take().expect("one accepted close trace source");
        let source = &mut trace.storage[0];
        let mut first = source
            .completion
            .as_mut()
            .and_then(|completion| match completion {
                SelectedPortCloseTraceCompletion::Caller(_, completion) => {
                    completion.incident.take()
                }
                SelectedPortCloseTraceCompletion::Driver { incident, .. } => incident.take(),
                SelectedPortCloseTraceCompletion::NameCaller(_, completion) => {
                    completion.incident.take()
                }
            });
        if let Some(incident) = source.incident.take() {
            retain_first_panic(Err(incident), &mut first);
        }
        if source.completion.is_some() {
            if let Some(event) = source.event.as_mut() {
                match self.advance_rootless_trace_postlease(table, event) {
                    Err(()) => {
                        source.incident = first;
                        head.1 = Some(trace);
                        self.pending_selected_host_relationship = Some(head);
                        return true;
                    }
                    Ok((_work, incident)) => retain_first_panic(incident, &mut first),
                }
            }
            retain_first_panic(trace.finish_name_unregister(), &mut first);
            let source = &mut trace.storage[0];
            if let Some(event) = source.unregister_event.as_mut() {
                match self.advance_rootless_trace_postlease(table, event) {
                    Err(()) => {
                        source.incident = first;
                        head.1 = Some(trace);
                        self.pending_selected_host_relationship = Some(head);
                        return true;
                    }
                    Ok((_work, incident)) => retain_first_panic(incident, &mut first),
                }
            }
            retain_first_panic(trace.publish_link_notifications(self, table), &mut first);
            // Callback effects run before borrowing the table for the source
            // handoff. The same cold header then retires every other source.
            trace.finish_close_callbacks();
            trace.retain_classic_flush(table);
            retain_first_panic(trace.finish_close_sources(), &mut first);
            let source = &mut trace.storage[0];
            if let Some(event) = source.connect_receive.as_mut() {
                match self.advance_rootless_trace_postlease(table, event) {
                    Err(()) => {
                        source.incident = first;
                        head.1 = Some(trace);
                        self.pending_selected_host_relationship = Some(head);
                        return true;
                    }
                    Ok((_work, incident)) => retain_first_panic(incident, &mut first),
                }
            }
            if self.advance_port_control_send(table, source).is_err() {
                source.incident = first;
                head.1 = Some(trace);
                self.pending_selected_host_relationship = Some(head);
                return true;
            }
            if let Some(incident) = source.incident.take() {
                retain_first_panic(Err(incident), &mut first);
            }
            if let Some(event) = source.send_closed.as_mut() {
                match self.advance_rootless_trace_postlease(table, event) {
                    Err(()) => {
                        source.incident = first;
                        head.1 = Some(trace);
                        self.pending_selected_host_relationship = Some(head);
                        return true;
                    }
                    Ok((_work, incident)) => retain_first_panic(incident, &mut first),
                }
            }
            // OTP queued callbacks reply before finalize_exec's Out. A
            // synchronous command instead finalizes Out before its BIF reply.
            if source.control_schedule.as_ref().is_some_and(|schedule|
                schedule.execution == dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued)
            {
                let completion = source
                    .completion
                    .take()
                    .expect("one original callback reply");
                retain_first_panic(trace.publish_notifications(self, table), &mut first);
                Self::finish_selected_port_home_completion(completion, first.take());
            }
        }
        let source = &mut trace.storage[0];
        match self.advance_port_control_schedule(table, source) {
            Ok(true) => {}
            Ok(false) | Err(()) => {
                if let Some(earlier) = first.take() {
                    let later = source.incident.take();
                    source.incident = Some(earlier);
                    if let Some(later) = later {
                        retain_first_panic(Err(later), &mut source.incident);
                    }
                }
                head.1 = Some(trace);
                self.pending_selected_host_relationship = Some(head);
                return true;
            }
        }
        if let Some(incident) = source.incident.take() {
            retain_first_panic(Err(incident), &mut first);
        }
        let completion = source.completion.take();
        retain_first_panic(trace.publish_notifications(self, table), &mut first);
        retain_first_panic(trace.retire(), &mut first);
        if let Some(completion) = completion {
            Self::finish_selected_port_home_completion(completion, first);
        } else if let Some(incident) = first {
            crate::host_attachment::retire_panic_contained(incident);
        }
        true
    }

    // The original callback reply can be consumed before queued scheduling Out.
    // Later Out incidents retire independently after the accepted result.
    #[cfg(feature = "beam")]
    fn finish_selected_port_home_completion(
        completion: SelectedPortCloseTraceCompletion,
        mut first: Option<crate::host_attachment::HostPanic>,
    ) {
        match completion {
            SelectedPortCloseTraceCompletion::Caller(destination, mut completion) => {
                if let Some(incident) = first {
                    if completion.incident.is_none() {
                        completion.incident = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                if let Err(rejected) = destination.send_recovering(
                    dreamvm_node_substrate::ResidentHostOp::PortHomeCompleted(completion),
                ) {
                    rejected.into_op().reject_process_gone();
                }
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(destination)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            SelectedPortCloseTraceCompletion::NameCaller(destination, mut completion) => {
                if let Some(incident) = first {
                    if completion.incident.is_none() {
                        completion.incident = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                if let Err(rejected) = destination.send_recovering(
                    dreamvm_node_substrate::ResidentHostOp::PortNameCompleted(completion),
                ) {
                    rejected.into_op().reject_process_gone();
                }
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(destination)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            SelectedPortCloseTraceCompletion::Driver { incident, receipt } => {
                if let Some(incident) = incident {
                    if let Some(later) = first.take() {
                        crate::host_attachment::retire_panic_contained(later);
                    }
                    first = Some(incident);
                }
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receipt))),
                    &mut first,
                );
                if let Some(incident) = first {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_close_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        sessions: &mut dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        reason: &OwnedTerm,
        scheduler_id: u32,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        PreparedSelectedPortCloseTrace::prepare(
            &mut self.state,
            table,
            sessions,
            port,
            reason,
            scheduler_id,
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        )
    }

    /// Preserve this exact trace frame at the existing HostOp FIFO head.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_port_trace(
        &mut self,
        frame: dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship =
            Some(PendingSelectedHostRelationship::from_operation(Some(
                HostOp::SelectedPortTraceFrame(frame),
            )));
    }

    /// Capture response SEND routes before the original one-shot driver effect.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_control_send_input(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        port: &dreamvm_term::Port,
        receiver: &DreamPid,
        input: Option<PreparedSelectedPortCloseTrace>,
    ) -> Result<Option<PreparedSelectedPortCloseTrace>, Option<PreparedSelectedPortCloseTrace>>
    {
        let domain = table.identity_domain().clone();
        let Some(identity) =
            dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, &domain)
        else {
            return Ok(input);
        };
        let Some(vm) = self.vm_registries.as_ref().map(Arc::clone) else {
            return Err(input);
        };
        let routes = {
            let sessions = vm
                .trace
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.selected_port_trace_routes(
                &identity,
                &domain,
                dreamvm_trace::registry::SelectedPortTraceClass::Send,
            )
        };
        let routes = match routes {
            Ok(routes) => routes,
            Err(_) => return Err(input),
        };
        if routes.routes().is_empty() {
            let mut input = input;
            if let Err(incident) = routes.retire() {
                if let Some(input) = input.as_mut() {
                    retain_first_panic(Err(incident), &mut input.storage[0].incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            return Ok(input);
        }
        let mut trace = if let Some(input) = input {
            input
        } else {
            let mut storage = Vec::new();
            if storage.try_reserve_exact(1).is_err() {
                if let Err(incident) = routes.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(None);
            }
            storage.push(SelectedPortCloseTraceState {
                incident: None,
                send_closed: None,
                send_routes: None,
                connect_receive: None,
                connect_receive_routes: None,
                event: None,
                routes: None,
                retirement: None,
                unregister: None,
                unregister_event: None,
                closing_name_route: None,
                links: Vec::new(),
                downs: None,
                closed_delivery: None,
                connected_delivery: None,
                control_send: None,
                completion: None,
                output_delivery: None,
                close_sources: None,
                connect: None,
                input: None,
                control_schedule: None,
            });

            PreparedSelectedPortCloseTrace { storage }
        };
        trace.storage[0].send_routes = Some(routes);
        trace.storage[0].control_send = Some(SelectedPortControlSend {
            port: port.clone(),
            receiver: receiver.clone(),
            phase: SelectedPortControlSendPhase::Reply,
        });
        Ok(Some(trace))
    }

    #[cfg(feature = "beam")]
    fn advance_port_control_send(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        source: &mut SelectedPortCloseTraceState,
    ) -> Result<(), ()> {
        let Some(mut control) = source.control_send.take() else {
            return Ok(());
        };
        if matches!(control.phase, SelectedPortControlSendPhase::Reply) {
            let Some(SelectedPortCloseTraceCompletion::Caller(_, completion)) =
                source.completion.as_ref()
            else {
                source.control_send = Some(control);
                return Ok(());
            };
            let dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::Control {
                result: Ok(bytes),
                ..
            } = &completion.result
            else {
                source.control_send = Some(control);
                return Ok(());
            };
            let mut copy = Vec::new();
            if copy.try_reserve_exact(bytes.len()).is_err() {
                source.control_send = Some(control);
                return Err(());
            }
            copy.extend_from_slice(bytes);
            let port = control.port.clone();
            let plan = match PreparedTermBuildPlan::build(0, move |builder, _| {
                let port = builder.port(port)?;
                let tag = builder.atom(erly_symbols::Atom::known("control"))?;
                let bytes = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(copy))?;
                let payload = builder.tuple(&[tag, bytes])?;
                let message = builder.tuple(&[port, payload])?;
                builder.select_result(message)
            }) {
                Ok(plan) => plan,
                Err(_) => {
                    source.control_send = Some(control);
                    return Err(());
                }
            };
            control.phase = SelectedPortControlSendPhase::Building {
                owned: Vec::new(),
                plan,
            };
        }
        if let SelectedPortControlSendPhase::Building { owned, plan } = control.phase {
            let atoms = self.state.arc_atom_table();
            match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.state.term_domain_lease(),
                owned,
                plan,
                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            ) {
                Ok((message, incident)) => {
                    if incident {
                        tracing::error!(target: "dreamvm_sched::port_send", "response build retirement contained an incident");
                    }
                    control.phase = SelectedPortControlSendPhase::Message(message);
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    control.phase = SelectedPortControlSendPhase::Building { owned, plan };
                    source.control_send = Some(control);
                    return Err(());
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                }) => {
                    if retirement_incident {
                        tracing::error!(target: "dreamvm_sched::port_send", "refused response build retirement contained an incident");
                    }
                    // The original reply remains authoritative after the builder retires its scratch.
                    control.phase = SelectedPortControlSendPhase::Reply;
                    source.control_send = Some(control);
                    return Err(());
                }
            }
        }
        if let SelectedPortControlSendPhase::Message(message) = &control.phase {
            let event = prepare_selected_port_lifecycle_trace(
                &mut self.state,
                table,
                &control.port,
                source
                    .send_routes
                    .as_ref()
                    .expect("original response routes")
                    .routes(),
                SelectedPortLifecycleTrace::SendMessage {
                    receiver: &control.receiver,
                    message,
                    recipient_exists: true,
                },
                None,
                self.host_op_router
                    .as_ref()
                    .map(|router| router.senders.as_slice()),
            );
            match event {
                Ok(event) => source.send_closed = Some(event),
                Err(()) => {
                    source.control_send = Some(control);
                    return Err(());
                }
            }
        }
        // The durable event now owns its exact message; retire the preparation source offloan.
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(control))),
            &mut source.incident,
        );
        Ok(())
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "same original close header borrows its preadmitted route"
    )]
    pub(crate) fn prepare_port_closed_send_trace(
        &mut self,
        trace: &mut PreparedSelectedPortCloseTrace,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        receiver: &DreamPid,
        scheduler_id: u32,
    ) -> Result<(), ()> {
        trace.prepare_closed_send(
            &mut self.state,
            table,
            sessions,
            port,
            receiver,
            scheduler_id,
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        )
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "original Port lifecycle input roles retain distinct qualification"
    )]
    pub(crate) fn prepare_port_process_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        operation: &erly_symbols::Atom,
        peer: &DreamPid,
        scheduler_id: u32,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        PreparedSelectedPortCloseTrace::prepare_process_event(
            &mut self.state,
            table,
            sessions,
            port,
            operation,
            peer,
            scheduler_id,
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        )
    }

    #[cfg(feature = "beam")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_port_connect_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        peer: &DreamPid,
        receiver: &DreamPid,
        scheduler_id: u32,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        let mut trace = self.prepare_port_process_trace(
            table,
            sessions,
            port,
            &erly_symbols::Atom::known("getting_linked"),
            peer,
            scheduler_id,
        )?;
        if trace
            .prepare_connect_receive(
                &mut self.state,
                table,
                sessions,
                port,
                receiver,
                peer,
                scheduler_id,
                self.host_op_router
                    .as_ref()
                    .map(|router| router.senders.as_slice()),
            )
            .is_err()
        {
            return Err(Some(trace));
        }
        match trace.prepare_connected_send(
            &mut self.state,
            table,
            sessions,
            port,
            receiver,
            scheduler_id,
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        ) {
            Ok(()) => Ok(trace),
            Err(()) => Err(Some(trace)),
        }
    }

    /// Admit one natural output event and its original recipient arrival before FIFO withdrawal.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_output_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        scheduler_id: u32,
    ) -> Result<Option<PreparedSelectedPortCloseTrace>, Option<PreparedSelectedPortCloseTrace>>
    {
        let Some(front) = table.selected_port_delivery_front() else {
            return Ok(None);
        };
        let (port, receiver, binary_mode, _, message) = front.parts();
        use dreamvm_port::PortMessage;
        let read_output = match message {
            PortMessage::Data(_) | PortMessage::LineData { .. } | PortMessage::RamReply { .. } => {
                true
            }
            PortMessage::Eof | PortMessage::ExitStatus(_) => false,
            // Accepted close/connect heads already authored their exact SEND event.
            PortMessage::Closed
            | PortMessage::Connected
            | PortMessage::DriverExit(_)
            | PortMessage::Exit
            | PortMessage::ReadEpisode(_)
            | PortMessage::ReadProgress => return Ok(None),
        };
        let Some(vm) = self.vm_registries.as_ref().map(Arc::clone) else {
            return Ok(None);
        };
        let domain = table.identity_domain().clone();
        let Some(identity) =
            dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, &domain)
        else {
            return Ok(None);
        };
        let routes = {
            let sessions = vm
                .trace
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions
                .selected_port_trace_routes(
                    &identity,
                    &domain,
                    dreamvm_trace::registry::SelectedPortTraceClass::Send,
                )
                .map_err(|_| None)?
        };
        if routes.routes().is_empty() {
            if let Err(incident) = routes.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Ok(None);
        }
        let port = port.clone();
        let receiver = receiver.clone();
        let mut storage = Vec::new();
        if storage.try_reserve_exact(1).is_err() {
            if let Err(incident) = routes.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(None);
        }
        storage.push(SelectedPortCloseTraceState {
            incident: None,
            send_closed: None,
            send_routes: None,
            connect_receive: None,
            connect_receive_routes: None,
            event: None,
            routes: Some(routes),
            retirement: None,
            unregister: None,
            unregister_event: None,
            closing_name_route: None,
            links: Vec::new(),
            downs: None,
            closed_delivery: None,
            connected_delivery: None,
            control_send: None,
            completion: None,
            output_delivery: None,
            close_sources: None,
            connect: None,
            input: None,
            control_schedule: None,
        });
        let mut trace = PreparedSelectedPortCloseTrace { storage };
        let route = match self.state.prepare_resident_delivery_route(&receiver) {
            Ok(route) => route,
            Err(_) => return Err(Some(trace)),
        };
        let recipient_exists = route.is_some();
        if read_output && !recipient_exists {
            if let Err(incident) = trace.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Ok(None);
        }
        let (_, _, _, _, message) = table
            .selected_port_delivery_front()
            .expect("original output front is unchanged")
            .parts();
        let plan =
            match dreamvm_port::prepare_selected_port_message_plan(&port, message, binary_mode) {
                Ok(plan) => plan,
                Err(_) => {
                    if let Some(incident) = retire_selected_send_values(route) {
                        retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                    }
                    return Err(Some(trace));
                }
            };
        let (payload, build_incident) = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            self.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
        ) {
            Ok(result) => result,
            Err(_) => {
                if let Some(incident) = retire_selected_send_values(route) {
                    retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                }
                return Err(Some(trace));
            }
        };
        if build_incident {
            tracing::error!(target: "dreamvm_sched::port_send", "output build retirement contained an incident");
        }
        // Both the notification and the arrival borrow one canonical graph.
        let arrival = if let Some(route) = route {
            let staged =
                match dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
                    payload.clone(),
                    dreamvm_resources::SelectedMessageFrom::Port(port.clone()),
                ) {
                    Ok(staged) => staged,
                    Err(refused) => {
                        for incident in [
                            retire_selected_send_values(refused),
                            retire_selected_send_values(route),
                            retire_selected_send_values(payload),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                        }
                        return Err(Some(trace));
                    }
                };
            match route.prepare_user_message_recover(staged) {
                Ok(arrival) => Some(arrival),
                Err((route, staged)) => {
                    for incident in [
                        retire_selected_send_values(route),
                        retire_selected_send_values(staged),
                        retire_selected_send_values(payload),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                    }
                    return Err(Some(trace));
                }
            }
        } else {
            None
        };
        let event = prepare_selected_port_lifecycle_trace(
            &mut self.state,
            table,
            &port,
            trace.storage[0]
                .routes
                .as_ref()
                .expect("original output routes")
                .routes(),
            SelectedPortLifecycleTrace::SendMessage {
                receiver: &receiver,
                message: &payload,
                recipient_exists,
            },
            Some(scheduler_id),
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        );
        if let Some(incident) = retire_selected_send_values(payload) {
            retain_first_panic(Err(incident), &mut trace.storage[0].incident);
        }
        match event {
            Ok(event) => trace.storage[0].event = Some(event),
            Err(()) => {
                if let Some(incident) = retire_selected_send_values(arrival) {
                    retain_first_panic(Err(incident), &mut trace.storage[0].incident);
                }
                return Err(Some(trace));
            }
        }
        // The durable header and admitted arrival now precede the irreversible pop.
        let original = table
            .take_selected_port_delivery_front()
            .expect("the prepared original output FIFO front is unchanged");
        trace.storage[0].output_delivery = Some((original, arrival));
        Ok(Some(trace))
    }

    /// Admit scheduling on the original read FIFO source before callback work.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_read_episode_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        scheduler_id: u32,
    ) -> Result<Option<PreparedSelectedPortCloseTrace>, Option<PreparedSelectedPortCloseTrace>>
    {
        if self.vm_registries.is_none() {
            return Ok(None);
        }
        let port = table
            .selected_port_delivery_front()
            .expect("original read source")
            .parts()
            .0
            .clone();
        let mut trace = self.prepare_port_queued_input(table, &port, None, scheduler_id)?;
        // Readiness has no RECEIVE message. Retire that unused borrowed
        // snapshot outside its original registry guard before source withdrawal.
        if let Some(routes) = trace.storage[0].routes.take() {
            retain_first_panic(routes.retire(), &mut trace.storage[0].incident);
        }
        let mut original = table
            .take_selected_port_delivery_front()
            .expect("same original read FIFO source");
        assert!(original.is_read_episode());
        if let Some(earlier) = original.take_read_incident() {
            let later = trace.storage[0].incident.take();
            trace.storage[0].incident = Some(earlier);
            if let Some(later) = later {
                retain_first_panic(Err(later), &mut trace.storage[0].incident);
            }
        }
        trace.storage[0].output_delivery = Some((original, None));
        Ok(Some(trace))
    }

    /// Drive one accepted read callback from its sole cold Home header.
    #[cfg(feature = "beam")]
    fn drive_selected_read_episode(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        mut head: PendingSelectedHostRelationship,
    ) {
        use SelectedPortControlSchedulePhase as Phase;
        let mut trace = head.1.take().expect("original read header");
        let source = &mut trace.storage[0];
        let phase = source
            .control_schedule
            .as_ref()
            .expect("read scheduling admission")
            .phase;
        if matches!(phase, Phase::In | Phase::Receive) {
            match self.advance_port_control_schedule(table, source) {
                Ok(true) => {
                    source
                        .control_schedule
                        .as_mut()
                        .expect("same read phase")
                        .phase = Phase::Ready;
                }
                Ok(false) | Err(()) => {
                    head.1 = Some(trace);
                    self.pending_selected_host_relationship = Some(head);
                    return;
                }
            }
        }
        if matches!(
            source
                .control_schedule
                .as_ref()
                .expect("same read phase")
                .phase,
            Phase::Out | Phase::Complete
        ) {
            match self.advance_port_control_schedule(table, source) {
                Ok(true) => {}
                Ok(false) | Err(()) => {
                    head.1 = Some(trace);
                    self.pending_selected_host_relationship = Some(head);
                    return;
                }
            }
            let (original, arrival) = source
                .output_delivery
                .take()
                .expect("same finished read source");
            assert!(arrival.is_none());
            let mut first = source.incident.take();
            retain_first_panic(original.retire_completed(), &mut first);
            retain_first_panic(trace.retire(), &mut first);
            if let Some(incident) = first {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        }
        // Original raw input and framing remain unchanged on storage refusal.
        let alive = match table.prepare_selected_read_episode(
            &mut source
                .output_delivery
                .as_mut()
                .expect("original read source")
                .0,
        ) {
            Ok(alive) => alive,
            Err(_) => {
                head.1 = Some(trace);
                self.pending_selected_host_relationship = Some(head);
                return;
            }
        };
        if !alive {
            // No callback runs after canonical Live withdrawal. Cancellation
            // closes the original disposition-only rearm instead of replaying.
            let mut first = source.incident.take();
            retain_first_panic(trace.retire(), &mut first);
            if let Some(incident) = first {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        }
        let progress = matches!(
            source
                .output_delivery
                .as_ref()
                .expect("same callback source")
                .0
                .parts()
                .4,
            dreamvm_port::PortMessage::ReadProgress
        );
        if progress {
            source
                .control_schedule
                .as_mut()
                .expect("same callback")
                .phase = Phase::Out;
            head.1 = Some(trace);
            self.pending_selected_host_relationship = Some(head);
            return;
        }
        if source.event.is_none() && source.routes.is_none() {
            let scheduler_id = source
                .control_schedule
                .as_ref()
                .expect("original read admission")
                .scheduler_id;
            let mut arrival = None;
            match self.prepare_read_output_trace(
                table,
                &source
                    .output_delivery
                    .as_ref()
                    .expect("original read source")
                    .0,
                scheduler_id,
                &mut arrival,
            ) {
                Ok(Some(mut output)) => {
                    source.event = output.storage[0].event.take();
                    source.routes = output.storage[0].routes.take();
                    source
                        .output_delivery
                        .as_mut()
                        .expect("original read source")
                        .1 = arrival;
                    if let Some(incident) = output.storage[0].incident.take() {
                        retain_first_panic(Err(incident), &mut source.incident);
                    }
                    retain_first_panic(output.retire(), &mut source.incident);
                }
                Err(refused) => {
                    if let Some(refused) = refused {
                        retain_first_panic(refused.retire(), &mut source.incident);
                    }
                    head.1 = Some(trace);
                    self.pending_selected_host_relationship = Some(head);
                    return;
                }
                Ok(None) => {
                    let (port, owner, binary, _, message) = source
                        .output_delivery
                        .as_ref()
                        .expect("original callback output")
                        .0
                        .parts();
                    let plan = match dreamvm_port::prepare_selected_port_message_plan(
                        port, message, binary,
                    ) {
                        Ok(plan) => plan,
                        Err(_) => {
                            head.1 = Some(trace);
                            self.pending_selected_host_relationship = Some(head);
                            return;
                        }
                    };
                    if self
                        .publish_selected_port_message(owner, port, plan)
                        .is_err()
                    {
                        head.1 = Some(trace);
                        self.pending_selected_host_relationship = Some(head);
                        return;
                    }
                    source
                        .output_delivery
                        .as_mut()
                        .expect("accepted callback output")
                        .0
                        .advance_read_episode();
                    head.1 = Some(trace);
                    self.pending_selected_host_relationship = Some(head);
                    return;
                }
            }
        }
        if let Some(event) = source.event.as_mut() {
            match self.advance_rootless_trace_postlease(table, event) {
                Ok((_work, incident)) => retain_first_panic(incident, &mut source.incident),
                Err(()) => {
                    head.1 = Some(trace);
                    self.pending_selected_host_relationship = Some(head);
                    return;
                }
            }
        }
        if let Some(event) = source.event.take() {
            retain_first_panic(event.retire(), &mut source.incident);
        }
        if let Some(arrival) = source
            .output_delivery
            .as_mut()
            .expect("original output arrival")
            .1
            .take()
        {
            retain_first_panic(
                self.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, arrival)
                })
                .map(|_| ()),
                &mut source.incident,
            );
        }
        if let Some(routes) = source.routes.take() {
            retain_first_panic(routes.retire(), &mut source.incident);
        }
        source
            .output_delivery
            .as_mut()
            .expect("accepted traced output")
            .0
            .advance_read_episode();
        head.1 = Some(trace);
        self.pending_selected_host_relationship = Some(head);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_connected_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        receiver: &DreamPid,
        scheduler_id: u32,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        PreparedSelectedPortCloseTrace::prepare_connected_event(
            &mut self.state,
            table,
            sessions,
            port,
            receiver,
            scheduler_id,
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        )
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "original Port and name roles retain distinct qualification"
    )]
    pub(crate) fn prepare_port_name_trace(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        operation: &erly_symbols::Atom,
        name: &erly_symbols::Atom,
        scheduler_id: u32,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        PreparedSelectedPortCloseTrace::prepare_name_event(
            &mut self.state,
            table,
            sessions,
            port,
            operation,
            name,
            scheduler_id,
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn retain_port_receive_input(
        &mut self,
        mut trace: PreparedSelectedPortCloseTrace,
        request: dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        trace.storage[0].input = Some((request.port.clone(), false));
        self.pending_selected_host_relationship = Some(PendingSelectedHostRelationship(
            Some(HostOp::SelectedPortHome(request)),
            Some(trace),
            Vec::new(),
        ));
    }

    #[cfg(feature = "beam")]
    pub(crate) fn take_ready_port_receive_input(
        &mut self,
        port: &dreamvm_term::Port,
    ) -> Option<PreparedSelectedPortCloseTrace> {
        let head = self.pending_selected_host_relationship.as_mut()?;
        let trace = head.1.as_ref()?;
        let (original, ready) = trace.storage[0].input.as_ref()?;
        assert!(
            original == port && *ready && head.0.is_none() && head.2.is_empty(),
            "exact ready input head"
        );
        let mut head = self
            .pending_selected_host_relationship
            .take()
            .expect("same input head");
        head.1.take()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn port_receive_input_incident(
        input: &mut Option<PreparedSelectedPortCloseTrace>,
        later: Option<crate::host_attachment::HostPanic>,
    ) -> Option<crate::host_attachment::HostPanic> {
        let mut first = input
            .as_mut()
            .and_then(|input| input.storage[0].incident.take());
        if let Some(later) = later {
            retain_first_panic(Err(later), &mut first);
        }
        first
    }

    #[cfg(feature = "beam")]
    pub(crate) fn finish_port_receive_input(
        &mut self,
        mut input: PreparedSelectedPortCloseTrace,
    ) -> std::thread::Result<()> {
        if let Some(head) = self.pending_selected_host_relationship.as_mut()
            && matches!(head.0, Some(HostOp::SelectedPortHome(_)))
        {
            if head.1.is_none() {
                if let Some(HostOp::SelectedPortHome(request)) = head.0.as_ref()
                    && let dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::ConnectAwait { prepared, .. } = &request.call
                {
                    assert!(prepared.port() == &request.port, "same original grant Port");
                    input.storage[0].connect = Some((request.port.clone(), prepared.target().clone()));
                }
                head.1 = Some(input);
                return Ok(());
            }
            // A granted ConnectAwait may already carry its own lifecycle event.
            // Move only this same completed input phase into that original head.
            let mut input = input;
            let trace = head.1.as_mut().expect("same grant lifecycle header");
            assert!(trace.storage[0].input.is_none());
            trace.storage[0].input = input.storage[0].input.take();
            assert!(trace.storage[0].control_schedule.is_none());
            trace.storage[0].control_schedule = input.storage[0].control_schedule.take();
            let mut first = input.storage[0].incident.take();
            if let Some(later) = trace.storage[0].incident.take() {
                retain_first_panic(Err(later), &mut first);
            }
            trace.storage[0].incident = first;
            return input.retire();
        }
        input.retire()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_receive_input(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        port: &dreamvm_term::Port,
        message: &OwnedTerm,
        scheduler_id: u32,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        let vm = self.vm_registries.as_ref().map(Arc::clone).ok_or(None)?;
        let sessions = vm
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        PreparedSelectedPortCloseTrace::prepare_atomic_event(
            &mut self.state,
            table,
            &sessions,
            port,
            SelectedPortLifecycleTrace::Receive { message },
            scheduler_id,
            self.host_op_router
                .as_ref()
                .map(|router| router.senders.as_slice()),
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_control_input(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        port: &dreamvm_term::Port,
        message: &OwnedTerm,
        scheduler_id: u32,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        self.prepare_port_queued_input(table, port, Some(message), scheduler_id)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_queued_input(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        port: &dreamvm_term::Port,
        message: Option<&OwnedTerm>,
        scheduler_id: u32,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        self.prepare_port_command_input(
            table,
            port,
            message,
            scheduler_id,
            dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_port_command_input(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        port: &dreamvm_term::Port,
        message: Option<&OwnedTerm>,
        scheduler_id: u32,
        execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution,
    ) -> Result<PreparedSelectedPortCloseTrace, Option<PreparedSelectedPortCloseTrace>> {
        let vm = self.vm_registries.as_ref().map(Arc::clone).ok_or(None)?;
        let sessions = vm
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut prepared = PreparedSelectedPortCloseTrace::prepare_event_routes(
            table,
            &sessions,
            port,
            dreamvm_trace::registry::SelectedPortTraceClass::Receive,
        )?;
        let domain = table.identity_domain();
        let identity = dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, domain)
            .expect("original local control Port");
        let routes = match sessions.selected_port_trace_routes(
            &identity,
            domain,
            dreamvm_trace::registry::SelectedPortTraceClass::Schedule,
        ) {
            Ok(routes) => routes,
            Err(_) => return Err(Some(prepared)),
        };
        let phase = if routes.routes().is_empty() {
            SelectedPortControlSchedulePhase::Receive
        } else {
            SelectedPortControlSchedulePhase::In
        };
        prepared.storage[0].control_schedule = Some(SelectedPortControlSchedule {
            execution,
            port: port.clone(),
            message: message.cloned(),
            routes,
            event: None,
            out_event: None,
            phase,
            scheduler_id,
        });
        // Both callbacks retain their original destination/role credits before
        // the operation. Clock completion waits for each actual emission.
        let schedule = prepared.storage[0]
            .control_schedule
            .as_mut()
            .expect("original queued descriptor");
        if !schedule.routes.routes().is_empty() {
            for entering in [true, false] {
                let event = match prepare_selected_port_lifecycle_trace(
                    &mut self.state,
                    table,
                    port,
                    schedule.routes.routes(),
                    SelectedPortLifecycleTrace::Schedule {
                        entering,
                        location: match execution {
                            dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Immediate =>
                                dreamvm_process::inbox::ResidentPortScheduleWhere::Operation(erly_symbols::Atom::known("command")),
                            dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued =>
                                dreamvm_process::inbox::ResidentPortScheduleWhere::Queued,
                        },
                    },
                    Some(scheduler_id),
                    self.host_op_router
                        .as_ref()
                        .map(|router| router.senders.as_slice()),
                ) {
                    Ok(event) => event,
                    Err(()) => return Err(Some(prepared)),
                };
                if entering {
                    schedule.event = Some(event);
                } else {
                    schedule.out_event = Some(event);
                }
            }
        }
        Ok(prepared)
    }

    // Materialization refusals retain the exact original route and graph roles.
    // A timestamp is selected only when its actual callback boundary is reached.
    #[cfg(feature = "beam")]
    fn advance_port_control_schedule(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        source: &mut SelectedPortCloseTraceState,
    ) -> Result<bool, ()> {
        let Some(schedule) = source.control_schedule.as_mut() else {
            return Ok(true);
        };
        use SelectedPortControlSchedulePhase as Phase;
        match schedule.phase {
            Phase::Ready | Phase::Complete => Ok(true),
            Phase::In | Phase::Out => {
                if schedule.routes.routes().is_empty() {
                    assert!(schedule.phase == Phase::Out);
                    schedule.phase = Phase::Complete;
                    return Ok(true);
                }
                if schedule.phase == Phase::Out {
                    // kill_port deletes its trace refs before the Closed ACK.
                    // A dead Port therefore has no queued scheduling Out.
                    if table
                        .selected_port_home(&schedule.port)
                        .map_err(|_| ())?
                        .is_none()
                    {
                        schedule.phase = Phase::Complete;
                        if let Some(event) = schedule.out_event.take() {
                            retain_first_panic(event.retire(), &mut source.incident);
                        }
                        return Ok(true);
                    }
                    if schedule.event.is_none() {
                        schedule.event = schedule.out_event.take();
                    }
                }
                assert!(
                    schedule.event.is_some(),
                    "original queued event credits precede the effect"
                );
                if let Some(event) = schedule.event.as_mut() {
                    let (_, incident) = self.advance_rootless_trace_postlease(table, event)?;
                    retain_first_panic(incident, &mut source.incident);
                }
                schedule.phase = if schedule.phase == Phase::In {
                    Phase::Receive
                } else {
                    Phase::Complete
                };
                if let Some(event) = schedule.event.take() {
                    retain_first_panic(event.retire(), &mut source.incident);
                }
                // One event boundary consumes at most the existing preparation
                // budget per turn. The next phase resumes from this same head.
                Ok(false)
            }
            Phase::Receive => {
                // Non-bang connect emits RECEIVE only after its owner effect.
                // Its queued input descriptor therefore carries no message.
                if schedule.message.is_none() {
                    return Ok(true);
                }
                if source.event.is_none() {
                    let routes = source
                        .routes
                        .as_ref()
                        .expect("original input route snapshot");
                    if !routes.routes().is_empty() {
                        source.event = Some(prepare_selected_port_lifecycle_trace(
                            &mut self.state,
                            table,
                            &schedule.port,
                            routes.routes(),
                            SelectedPortLifecycleTrace::Receive {
                                message: schedule
                                    .message
                                    .as_ref()
                                    .expect("original callback input"),
                            },
                            Some(schedule.scheduler_id),
                            self.host_op_router
                                .as_ref()
                                .map(|router| router.senders.as_slice()),
                        )?);
                    }
                }
                // The ordinary input branch completes RECEIVE and records Ready.
                Ok(true)
            }
        }
    }

    // The completed input and executed lifecycle share the same cold header.
    // This is also the admitted slot for the callback's eventual scheduler Out.
    #[cfg(feature = "beam")]
    pub(crate) fn join_port_receive_completion(
        input: Option<PreparedSelectedPortCloseTrace>,
        trace: Option<PreparedSelectedPortCloseTrace>,
    ) -> Option<PreparedSelectedPortCloseTrace> {
        let input = input.map(|mut input| {
            if let Some(schedule) = input.storage[0].control_schedule.as_mut() {
                assert!(schedule.phase == SelectedPortControlSchedulePhase::Ready);
                schedule.phase = SelectedPortControlSchedulePhase::Out;
            }
            input
        });
        match (input, trace) {
            (Some(mut input), Some(mut trace)) => {
                assert!(
                    input.storage[0]
                        .input
                        .as_ref()
                        .is_some_and(|(_, ready)| *ready)
                );
                input.storage[0].input = None;
                assert!(trace.storage[0].control_schedule.is_none());
                trace.storage[0].control_schedule = input.storage[0].control_schedule.take();
                retain_first_panic(input.retire(), &mut trace.storage[0].incident);
                Some(trace)
            }
            (Some(mut input), None) => {
                input.storage[0].input = None;
                Some(input)
            }
            (None, trace) => trace.map(|mut trace| {
                // A target grant keeps this same header while awaiting its
                // actual outcome. It has no second input/header withdrawal.
                if trace.storage[0]
                    .input
                    .as_ref()
                    .is_some_and(|(_, ready)| *ready)
                {
                    trace.storage[0].input = None;
                    if let Some(schedule) = trace.storage[0].control_schedule.as_mut() {
                        assert!(schedule.phase == SelectedPortControlSchedulePhase::Ready);
                        schedule.phase = SelectedPortControlSchedulePhase::Out;
                    }
                }
                trace
            }),
        }
    }

    /// Preserve the sole original Port operation at the existing FIFO head.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_port_home(
        &mut self,
        request: dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest,
    ) {
        if let Some(head) = self.pending_selected_host_relationship.as_mut() {
            assert!(head.0.is_none() && head.2.is_empty());
            let trace = head
                .1
                .as_ref()
                .expect("same original unexecuted connect event");
            assert!(trace.storage[0].completion.is_none());
            let (port, target) = trace.storage[0]
                .connect
                .as_ref()
                .expect("original grant qualifiers");
            let dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::ConnectAwait {
                prepared,
                ..
            } = &request.call
            else {
                unreachable!("only the original grant can rejoin its event head");
            };
            assert!(
                &request.port == port && prepared.port() == port && prepared.target() == target
            );
            head.0 = Some(HostOp::SelectedPortHome(request));
            return;
        }
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship =
            Some(PendingSelectedHostRelationship::from_operation(Some(
                HostOp::SelectedPortHome(request),
            )));
    }

    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_classic_datagram(
        &mut self,
        pid: &DreamPid,
    ) -> Option<std::thread::Result<bool>> {
        let pending = self.with_beam_task_mut(pid, |task| {
            let published = match task.pending_resident_materialization.as_ref() {
                Some(crate::task::PendingResidentMaterialization::ClassicDatagram(pending)) => {
                    pending.request.is_none() && pending.published.is_some()
                }
                Some(crate::task::PendingResidentMaterialization::Send(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                )) => pending.request.is_none(),
                _ => false,
            };
            published
                .then(|| task.pending_resident_materialization.take())
                .flatten()
        })??;
        Some(
            match pending {
                crate::task::PendingResidentMaterialization::ClassicDatagram(pending) => {
                    pending.retire_after_lease(true)
                }
                crate::task::PendingResidentMaterialization::Send(
                    crate::task::PendingResidentSend::ClassicDatagram(pending),
                ) => pending.retire_after_lease(),
                _ => unreachable!("qualified original callback keeps its same task purpose"),
            }
            .map(|()| true),
        )
    }

    /// Serve an original same-Home command before ordered ingress, if the
    /// actual command seat and every earlier arrival permit that episode.
    #[cfg(feature = "beam")]
    pub(crate) fn take_immediate_selected_port_command(
        &mut self,
        pid: &DreamPid,
        table: &dreamvm_port::PortTable,
    ) -> Option<dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest> {
        use crate::port_home_operation::PortHomePhase as Phase;
        use crate::task::PendingResidentMaterialization as Purpose;
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortCommandExecution, SelectedPortHomeCall as Call,
        };
        if self.resident_has_pending_owner_exit(pid) || self.selected_host_op_cutoff_active() {
            return None;
        }
        let eligible = self.with_beam_task_mut(pid, |task| {
            let Some(Purpose::PortHome(pending)) = task.pending_resident_materialization.as_ref()
            else {
                return false;
            };
            if pending.home != table.original_home() || !pending.validates(&task.interp) {
                return false;
            }
            let Phase::Admission(source) = &pending.phase else {
                return false;
            };
            // Current command producers reject force as notsup before input
            // admission. This exclusion preserves that refusal; FORCE itself
            // does not require queued execution in OTP.
            let asynchronous = match &source.call {
                Call::CommandSource { policy, .. } if !policy.force => false,
                Call::BangCommandSource { policy, .. } if !policy.force => true,
                Call::Bang {
                    operation: dreamvm_port::ResidentPortBang::Command { .. },
                    policy,
                    ..
                } if !policy.force => true,
                _ => return false,
            };
            table.permits_immediate_command(&source.port, asynchronous)
        })?;
        if !eligible {
            return None;
        }
        #[cfg(test)]
        let original_test_source = TEST_PORT_COMMAND_PRIOR_ARRIVAL.with(|arrival| {
            if arrival
                .borrow()
                .as_ref()
                .is_none_or(|(actor, _)| actor != pid)
            {
                return None;
            }
            let (_, operation) = arrival.borrow_mut().take().unwrap();
            let original = self
                .with_beam_task_mut(pid, |task| {
                    let Some(Purpose::PortHome(pending)) =
                        task.pending_resident_materialization.as_ref()
                    else {
                        panic!("real command purpose remains admitted");
                    };
                    let Phase::Admission(source) = &pending.phase else {
                        panic!("earlier arrival is injected before effect acceptance");
                    };
                    let Call::CommandSource { data, .. } = &source.call else {
                        panic!("the original real BIF owns its command source");
                    };
                    (source.port.clone(), source.resume_ip, data.clone())
                })
                .unwrap();
            self.captured_host_op_sender()
                .send_recovering(operation)
                .expect("one genuine earlier source enters original Home ingress");
            Some(original)
        });
        let gate = self.selected_ingress_gate.clone();
        let source = gate.with_open(|| {
            // An accepted earlier arrival becomes the SAME existing head.
            // No source is dropped and no callback executes under this guard.
            if let Some(earlier) = self
                .take_one_trusted_host_op()
                .or_else(|| self.take_one_bounded_host_op())
            {
                self.pending_selected_host_relationship = Some(
                    PendingSelectedHostRelationship::from_operation(Some(earlier)),
                );
                #[cfg(test)]
                if let Some((port, resume_ip, data)) = &original_test_source {
                    self.with_beam_task_mut(pid, |task| {
                        let Some(Purpose::PortHome(pending)) =
                            task.pending_resident_materialization.as_ref()
                        else {
                            panic!("earlier arrival preserves the original command purpose");
                        };
                        assert!(pending.validates(&task.interp));
                        let Phase::Admission(source) = &pending.phase else {
                            panic!("earlier arrival must leave the original command unexecuted");
                        };
                        let Call::CommandSource { data: retained, .. } = &source.call else {
                            panic!("earlier arrival preserves the original command shape");
                        };
                        assert_eq!(&source.port, port);
                        assert_eq!(source.resume_ip, *resume_ip);
                        assert!(retained.has_same_retained_root(data));
                        assert_eq!(
                            source.command_execution,
                            SelectedPortCommandExecution::Queued
                        );
                    })
                    .unwrap();
                }
                return None;
            }
            self.with_beam_task_mut(pid, |task| {
                let Some(Purpose::PortHome(pending)) =
                    task.pending_resident_materialization.as_mut()
                else {
                    return None;
                };
                let Phase::Admission(mut source) =
                    std::mem::replace(&mut pending.phase, Phase::Running)
                else {
                    unreachable!("qualified original command admission");
                };
                source = match source.qualify() {
                    Ok(source) => source,
                    Err(source) => {
                        pending.phase = Phase::Admission(source);
                        return None;
                    }
                };
                source.command_execution = SelectedPortCommandExecution::Immediate;
                Some(source)
            })
            .flatten()
        })??;
        let mut lease = self
            .residents
            .lease_pid(pid)
            .expect("qualified immediate command keeps its original resident seat")
            .expect("qualified immediate command keeps its original caller");
        lease.process_mut().status = ProcessStatus::TrapWaiting;
        lease.finish_parked();
        Some(source)
    }

    /// Advance the original primitive caller only after its previous lease ends.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_port_home(
        &mut self,
        pid: &DreamPid,
        port_table: &mut dreamvm_port::PortTable,
    ) -> Option<std::thread::Result<bool>> {
        use crate::port_home_operation::PortHomePhase as Phase;
        use crate::task::PendingResidentMaterialization as Purpose;
        if self.resident_has_pending_owner_exit(pid) {
            return Some(Ok(false));
        }
        let mut pending = self.with_beam_task_mut(pid, |task| {
            let Some(Purpose::PortHome(pending)) = task.pending_resident_materialization.as_ref()
            else {
                return None;
            };
            if pending.has_request() && !pending.validates(&task.interp) {
                return None;
            }
            match task.pending_resident_materialization.take() {
                Some(Purpose::PortHome(pending)) => Some(pending),
                _ => unreachable!("the original Home purpose was qualified"),
            }
        })??;
        if !pending.has_request() {
            let trapped = self
                .with_resident(pid, |process| process.pending_trap.is_some())
                .unwrap_or(false);
            return Some(pending.retire_after_lease().map(|()| !trapped));
        }
        if let Some(incident) = pending
            .bang
            .as_mut()
            .and_then(|bang| bang.containment.as_mut())
            .and_then(|containment| containment.terminal.holder_drop_panic.take())
        {
            let mut first = Some(incident);
            retain_first_panic(pending.retire_after_lease(), &mut first);
            return Some(Err(first.expect("original trace incident is retained")));
        }
        if let Some(trace) = &mut pending.link_trace {
            let progress = self.advance_rootless_trace_postlease(port_table, trace);
            let complete = match progress {
                Err(()) => false,
                Ok((_, Ok(()))) => true,
                Ok((_, Err(incident))) => {
                    let mut first = Some(incident);
                    retain_first_panic(pending.retire_after_lease(), &mut first);
                    return Some(Err(first.expect("original link trace incident")));
                }
            };
            if !complete {
                self.with_beam_task_mut(pid, |task| {
                    task.pending_resident_materialization
                        .set(Some(Purpose::PortHome(pending)))
                });
                return Some(Ok(true));
            }
            if let Some(trace) = pending.link_trace.take()
                && let Err(incident) = trace.retire()
            {
                return Some(Err(incident));
            }
        }
        if matches!(pending.phase, Phase::BusyCommandFailed(_)) {
            return Some(pending.retire_after_lease().map(|()| true));
        }
        if matches!(pending.phase, Phase::BusyCommand(_)) {
            self.with_beam_task_mut(pid, |task| {
                task.pending_resident_materialization
                    .set(Some(Purpose::PortHome(pending)));
            })
            .expect("the original busy request stays retained");
            return Some(Ok(false));
        }
        if let Phase::Completed(completion) = &pending.phase {
            if completion.incident.is_some() {
                return Some(pending.retire_after_lease().map(|()| false));
            }
            self.with_beam_task_mut(pid, |task| {
                task.pending_resident_materialization
                    .set(Some(Purpose::PortHome(pending)));
            })
            .expect("the failed preparation retains its original completed source");
            return Some(Ok(true));
        }
        let home = pending.home;
        let phase = std::mem::replace(&mut pending.phase, Phase::Running);
        let source = match phase {
            Phase::Admission(source) => Some(source),
            phase => {
                pending.phase = phase;
                None
            }
        };
        self.with_beam_task_mut(pid, |task| {
            task.pending_resident_materialization
                .set(Some(Purpose::PortHome(pending)));
        })
        .expect("the original owner retains its purpose before ingress publication");
        let Some(source) = source else {
            return Some(Ok(false));
        };
        if let Err(source) = self.enqueue_selected_port_home(home, source) {
            let mut source = Some(source);
            self.with_beam_task_mut(pid, |task| {
                let Some(Purpose::PortHome(pending)) =
                    task.pending_resident_materialization.as_mut()
                else {
                    return;
                };
                if matches!(&pending.phase, Phase::Running) {
                    pending.phase =
                        Phase::Admission(source.take().expect("one refused Home input"));
                }
            });
            if let Some(source) = source {
                return Some(source.retire().map(|()| false));
            }
            return Some(Ok(true));
        }
        let mut lease = self
            .residents
            .lease_pid(pid)
            .expect("accepted Home ingress keeps a coherent resident seat")
            .expect("accepted Home ingress retains the original parked owner");
        lease.process_mut().status = ProcessStatus::TrapWaiting;
        lease.finish_parked();
        Some(Ok(false))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_primitive_port_connect(
        &mut self,
        pid: &DreamPid,
    ) -> Option<std::thread::Result<bool>> {
        use crate::primitive_port_connect::PrimitiveConnectPhase as Phase;
        use crate::task::PendingResidentMaterialization as Purpose;
        let generation = self
            .state
            .pid_directory_handle()
            .directory_generation(pid)?;
        if self.resident_has_pending_owner_exit(pid) {
            return Some(Ok(false));
        }
        let mut pending = self.with_beam_task_mut(pid, |task| {
            let Some(Purpose::PrimitivePortConnect(pending)) =
                task.pending_resident_materialization.as_ref()
            else {
                return None;
            };
            if !pending.validates(&task.interp) {
                return None;
            }
            match task.pending_resident_materialization.take() {
                Some(Purpose::PrimitivePortConnect(pending)) => Some(pending),
                _ => unreachable!("same original primitive purpose"),
            }
        })??;
        let phase = std::mem::replace(&mut pending.phase, Phase::Running);
        let nominate = match phase {
            Phase::Published(incident) => {
                pending.phase = Phase::Published(incident);
                return Some(pending.retire_after_lease().map(|()| true));
            }
            Phase::Admission {
                mut grant,
                mut wait,
            } => {
                let route = self.state.prepare_resident_delivery_route(
                    pending
                        .prepared
                        .as_ref()
                        .expect("original connect token")
                        .target(),
                );
                match route {
                    Err(_) => {
                        pending.phase = Phase::Admission { grant, wait };
                        true
                    }
                    Ok(None) => {
                        pending.phase = Phase::Completed(Default::default());
                        // No target effect was accepted. Both root-free dormant
                        // halves retire independently outside all owner loans.
                        for retired in [
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(grant))),
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(wait))),
                        ] {
                            if let Err(incident) = retired {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                        }
                        true
                    }
                    Ok(Some(route)) => {
                        if grant.is_none() {
                            let (ack, original_wait) = dreamvm_resources::inet_control::SelectedPrimitivePortConnectAck::channel();
                            match pending
                                .prepared
                                .as_mut()
                                .expect("original token")
                                .prepare_target_grant(ack)
                            {
                                Ok(original_grant) => {
                                    grant = Some(original_grant);
                                    wait = Some(original_wait);
                                }
                                Err(ack) => {
                                    pending.phase = Phase::Admission { grant, wait };
                                    drop(route);
                                    drop(ack);
                                    drop(original_wait);
                                    self.with_beam_task_mut(pid, |task| {
                                        task.pending_resident_materialization
                                            .set(Some(Purpose::PrimitivePortConnect(pending)))
                                    })
                                    .expect("same unchanged primitive request");
                                    return Some(Ok(true));
                                }
                            }
                        }
                        match route.prepare_primitive_port_connect_grant(
                            grant.take().expect("original admitted grant"),
                        ) {
                            Err((route, original_grant)) => {
                                pending.phase = Phase::Admission {
                                    grant: Some(original_grant),
                                    wait,
                                };
                                drop(route);
                                true
                            }
                            Ok(delivery) => {
                                let effects = dreamvm_node_substrate::ResidentHostEffects::bind(
                                    self.captured_host_op_sender(),
                                    pid.clone(),
                                    generation,
                                );
                                pending
                                    .start_wait(wait.take().expect("same original wait"), effects);
                                let publication = self.with_resident_owner(|owner| {
                                    dreamvm_process::commit_prepared_resident_signal_delivery(
                                        owner, delivery,
                                    )
                                });
                                if let Err(refused) = publication {
                                    // The existing publication helper has already
                                    // retained or rejected the original signal before
                                    // returning this wake/retirement incident. Preserve
                                    // that incident without replaying the delivery.
                                    pending.incident = Some(refused);
                                }
                                false
                            }
                        }
                    }
                }
            }
            Phase::Completed(outcome) => {
                pending.phase = Phase::Completed(outcome);
                true
            }
            Phase::Running => {
                pending.phase = Phase::Running;
                false
            }
        };
        let running = matches!(pending.phase, Phase::Running);
        self.with_beam_task_mut(pid, |task| {
            assert!(task.pending_resident_materialization.is_none());
            task.pending_resident_materialization
                .set(Some(Purpose::PrimitivePortConnect(pending)));
        })
        .expect("original purpose restores before any HostOp drain");
        if running {
            let mut lease = self
                .residents
                .lease_pid(pid)
                .expect("accepted primitive ingress keeps a coherent resident seat")
                .expect("original primitive caller remains resident");
            lease.process_mut().status = ProcessStatus::TrapWaiting;
            lease.finish_parked();
        }
        Some(Ok(nominate))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn accept_primitive_port_connect_completion(
        &mut self,
        caller: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        resume_ip: usize,
        port: dreamvm_term::Port,
        outcome: dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome,
    ) {
        use crate::primitive_port_connect::PrimitiveConnectPhase as Phase;
        use crate::task::PendingResidentMaterialization as Purpose;
        let mut source = Some(outcome);
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
            == Some(generation)
            && self.residents.claim_current_thread().is_ok()
            && let Ok(Some(mut lease)) = self.residents.lease_pid(&caller)
        {
            let accepted = lease
                .with_active_beam(|scope| {
                    let (task, _, _, resident) = scope.into_parts();
                    if resident.process().status != ProcessStatus::TrapWaiting
                        || task.interp.ip != resume_ip
                    {
                        return false;
                    }
                    let Some(Purpose::PrimitivePortConnect(pending)) =
                        task.pending_resident_materialization.as_mut()
                    else {
                        return false;
                    };
                    if !matches!(pending.phase, Phase::Running)
                        || !pending.validates(&task.interp)
                        || pending
                            .prepared
                            .as_ref()
                            .is_none_or(|prepared| prepared.port() != &port)
                    {
                        return false;
                    }
                    pending.phase =
                        Phase::Completed(source.take().expect("one original target outcome"));
                    true
                })
                .unwrap_or(false);
            if accepted {
                lease.process_mut().status = ProcessStatus::Runnable;
                let _ = lease.finish_queued(false);
            } else {
                lease
                    .restore_origin()
                    .expect("unaccepted primitive outcome restores original seat");
            }
        }
        if let Some(outcome) = source
            && let Err(incident) = outcome.retire()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    /// Advance only the original classic birth purpose after its invoking lease.
    /// `true` nominates retry or normal resume; `false` waits for the host lane.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_classic_birth(
        &mut self,
        pid: &DreamPid,
        table: &mut dreamvm_port::PortTable,
        monitors: std::sync::Arc<dreamvm_bif_inet::InetMonitorRegistry>,
    ) -> Option<std::thread::Result<bool>> {
        use crate::task::{
            PendingResidentClassicBirth as Pending, PendingResidentClassicBirthPhase as Phase,
            PendingResidentMaterialization as Purpose,
        };
        use dreamvm_bif_inet::ClassicBirthFailure as Failure;
        let generation = self
            .state
            .pid_directory_handle()
            .directory_generation(pid)?;
        if self.resident_has_pending_owner_exit(pid) {
            return Some(Ok(false));
        }
        let mut pending = self.with_beam_task_mut(pid, |task| {
            let Some(Purpose::ClassicBirth(pending)) =
                task.pending_resident_materialization.as_ref()
            else {
                return None;
            };
            if let Some(request) = pending.request.as_ref()
                && (task.interp.ip != request.resume_ip()
                    || task.interp.direct_port_source_ready(request).is_err())
            {
                return None;
            }
            match task.pending_resident_materialization.take() {
                Some(Purpose::ClassicBirth(pending)) => Some(pending),
                _ => unreachable!("the original classic purpose owns this Task seat"),
            }
        })??;
        let mut activation_incident = None;
        if !matches!(pending.phase, Phase::Published { .. })
            && let Some(trace) = pending.trace.take()
        {
            retain_first_panic(trace.retire(), &mut activation_incident);
        }
        let phase = std::mem::replace(&mut pending.phase, Phase::Withdrawn);
        let nominate = match phase {
            Phase::Admission(plan) => {
                let lifecycle = self.state.pid_directory_handle().try_admit_lifecycle();
                match lifecycle {
                    Err(dreamvm_process::PidReserveError::Lifecycle(
                        dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                    )) => {
                        pending.phase = Phase::Admission(plan);
                        true
                    }
                    Err(error) => {
                        let failure = match error {
                            dreamvm_process::PidReserveError::Lifecycle(
                                dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Terminal,
                            ) => Failure::Error(erly_symbols::Atom::known("closed")),
                            _ => Failure::Raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit),
                        };
                        pending.phase = Phase::Rejected { plan, failure };
                        true
                    }
                    Ok(lifecycle) => {
                        match table.prepare_classic_port_admission(
                            pid.clone(),
                            monitors,
                            std::sync::Arc::clone(plan.context().deliveries()),
                        ) {
                            Err(error) => {
                                pending.phase = Phase::Rejected {
                                    plan,
                                    failure: Failure::Error(error.atom()),
                                };
                                drop(lifecycle);
                                true
                            }
                            Ok(mut admission) => {
                                let weak = match plan.registry() {
                                    dreamvm_bif_inet::ClassicBirthRegistry::Tcp(route) => route
                                        .prepare_classic_locator(
                                            admission.port().clone(),
                                            admission.identity_domain(),
                                        ),
                                    dreamvm_bif_inet::ClassicBirthRegistry::Udp(route) => route
                                        .prepare_classic_locator(
                                            admission.port().clone(),
                                            admission.identity_domain(),
                                        ),
                                };
                                if let Err(error) = weak {
                                    table.rollback_classic_port_admission(&mut admission)
                                        .expect("the original unstarted birth rolls back its exact Pending seat");
                                    let retirement = admission.retire();
                                    let failure = match error {
                                        dreamvm_bif_inet::ClassicLocatorAdmissionFailure::Allocation =>
                                            Failure::Raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit),
                                        _ => Failure::Raise(dreamvm_bif_traits::ExceptionSpec::Badarg),
                                    };
                                    pending.phase = Phase::Rejected { plan, failure };
                                    drop(lifecycle);
                                    self.with_beam_task_mut(pid, |task| {
                                        assert!(task.pending_resident_materialization.is_none());
                                        task.pending_resident_materialization.set(Some(Purpose::ClassicBirth(pending)));
                                    }).expect("the exact refused purpose returns before nominating its caller");
                                    return Some(retirement.map(|()| true));
                                }
                                let effects = dreamvm_node_substrate::ResidentHostEffects::bind(
                                    self.host_op_sender(),
                                    pid.clone(),
                                    generation,
                                );
                                // Capture an observer failure without unwinding the admitted
                                // Port, original call or lifecycle source. Enqueue activation
                                // still precedes the first worker poll; accepted start and
                                // restoration finish before existing owner containment runs.
                                activation_incident =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        admission.birth_activity().activate()
                                    }))
                                    .err();
                                let request =
                                    pending.request.take().expect("one original birth request");
                                pending = Pending::start_admitted(
                                    request, plan, admission, lifecycle, effects,
                                );
                                false
                            }
                        }
                    }
                }
            }
            Phase::Published {
                admission,
                lifecycle,
                route,
                worker,
                cancellation,
                result,
            } => {
                assert!(
                    pending.request.is_none(),
                    "result publication consumes the original call first"
                );
                pending.phase = Phase::Running {
                    admission,
                    lifecycle,
                    route,
                    worker,
                    cancellation,
                };
                let trace = pending.trace.take();
                let mut first =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| result.activate()))
                        .err();
                retain_first_panic(pending.cancel_and_retire(table), &mut first);
                if let Some(mut trace) = trace {
                    if let Some(incident) = first.take() {
                        if trace.terminal_incident.is_none() {
                            trace.terminal_incident = Some(incident);
                        } else {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    self.with_beam_task_mut(pid, |task| {
                        assert!(task.pending_resident_materialization.is_none());
                        task.pending_resident_materialization
                            .set(Some(Purpose::RootlessTrace(trace)));
                    })
                    .expect("same original caller retains its trace purpose");
                }
                return Some(match first {
                    Some(incident) => Err(incident),
                    None => Ok(true),
                });
            }
            phase @ (Phase::Completed { result: Err(_), .. } | Phase::Failure { .. })
                if pending.request.is_none() =>
            {
                pending.phase = phase;
                return Some(pending.cancel_and_retire(table).map(|()| true));
            }
            Phase::Rejected { plan, failure } if pending.request.is_none() => {
                pending.phase = Phase::Rejected { plan, failure };
                return Some(pending.cancel_and_retire(table).map(|()| true));
            }
            phase @ (Phase::Completed { .. } | Phase::Rejected { .. } | Phase::Failure { .. }) => {
                pending.phase = phase;
                true
            }
            phase => {
                pending.phase = phase;
                false
            }
        };
        let running = matches!(&pending.phase, Phase::Running { .. });
        self.with_beam_task_mut(pid, |task| {
            assert!(task.pending_resident_materialization.is_none());
            task.pending_resident_materialization
                .set(Some(Purpose::ClassicBirth(pending)));
        })
        .expect("the original purpose returns before any queued host completion is drained");
        if running {
            let mut lease = self
                .residents
                .lease_pid(pid)
                .expect("the admitted birth keeps coherent resident membership")
                .expect("the admitted worker retains its exact resident");
            lease.process_mut().status = ProcessStatus::TrapWaiting;
            lease.finish_parked();
        }
        Some(match activation_incident {
            Some(incident) => Err(incident),
            None => Ok(nominate),
        })
    }

    #[cfg(feature = "beam")]
    pub(crate) fn advance_selected_port_name(
        &mut self,
        pid: &DreamPid,
    ) -> Option<std::thread::Result<bool>> {
        use crate::task::{PendingResidentMaterialization as Purpose, PortNamePhase as Phase};
        if self.resident_has_pending_owner_exit(pid) {
            return Some(Ok(false));
        }
        let mut pending = self.with_beam_task_mut(pid, |task| {
            let Some(Purpose::NameRegistry(pending)) =
                task.pending_resident_materialization.as_ref()
            else {
                return None;
            };
            pending.port_home.as_ref()?;
            if let Some(call) = pending.call.as_ref() {
                task.interp.direct_process_bif_source_ip(call).ok()?;
            }
            match task.pending_resident_materialization.take() {
                Some(Purpose::NameRegistry(pending)) => Some(pending),
                _ => unreachable!("the original name purpose was qualified"),
            }
        })??;
        if pending.call.is_none() {
            return Some(pending.retire().map(|()| true));
        }
        let home = pending
            .port_home
            .as_mut()
            .expect("original Port name source");
        if let Phase::Completed(completion) = &mut home.phase {
            if completion.incident.is_some() {
                return Some(pending.retire().map(|()| false));
            }
            if let Some(operation) = completion.retry.take() {
                pending.operation = Some(operation);
                let home = pending
                    .port_home
                    .take()
                    .expect("same uneffected target receipt");
                self.with_beam_task_mut(pid, |task| {
                    task.pending_resident_materialization
                        .set(Some(Purpose::NameRegistry(pending)))
                })
                .expect("same name caller remains admitted");
                return Some(home.retire().map(|()| true));
            }
            self.with_beam_task_mut(pid, |task| {
                task.pending_resident_materialization
                    .set(Some(Purpose::NameRegistry(pending)))
            })
            .expect("the original name result remains qualified");
            return Some(Ok(true));
        }
        let home_id = home.home;
        let source = match std::mem::replace(&mut home.phase, Phase::Running) {
            Phase::Admission(source) => Some(source),
            phase => {
                home.phase = phase;
                None
            }
        };
        self.with_beam_task_mut(pid, |task| {
            task.pending_resident_materialization
                .set(Some(Purpose::NameRegistry(pending)))
        })
        .expect("restore original name purpose before ingress");
        let Some(source) = source else {
            return Some(Ok(false));
        };
        let sender = match &self.host_op_router {
            Some(router) => router
                .senders
                .get(home_id)
                .expect("original Live Port Home has one ingress")
                .clone(),
            None => self.captured_host_op_sender(),
        };
        let sent = sender.send_recovering(HostOp::SelectedPortName(source));
        if let Err(rejected) = sent {
            let HostOp::SelectedPortName(source) = rejected.into_op() else {
                unreachable!("same rejected name source");
            };
            let mut source = Some(source);
            self.with_beam_task_mut(pid, |task| {
                if let Some(Purpose::NameRegistry(pending)) =
                    task.pending_resident_materialization.as_mut()
                    && let Some(home) = pending.port_home.as_mut()
                    && matches!(home.phase, Phase::Running)
                    && home.home == home_id
                    && source.as_ref().is_some_and(|source| {
                        source.port == home.port
                            && pending.call.as_ref().is_some_and(|call| {
                                task.interp.direct_process_bif_source_ip(call).ok()
                                    == Some(source.resume_ip)
                            })
                    })
                {
                    home.phase = Phase::Admission(source.take().expect("same refused name source"));
                }
            });
            if let Some(source) = source {
                return Some(source.retire().map(|()| false));
            }
            return Some(Ok(true));
        }
        let mut lease = self
            .residents
            .lease_pid(pid)
            .expect("original name caller directory")
            .expect("original name caller remains resident");
        lease.process_mut().status = ProcessStatus::TrapWaiting;
        lease.finish_parked();
        Some(Ok(false))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn accept_port_name_completion(
        &mut self,
        caller: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        completion: dreamvm_node_substrate::selected_port_home::SelectedPortNameCompletion,
    ) {
        let mut source = Some(completion);
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
            == Some(generation)
            && self.residents.claim_current_thread().is_ok()
            && let Ok(Some(mut lease)) = self.residents.lease_pid(&caller)
        {
            let accepted = lease
                .with_active_beam(|scope| {
                    let (task, _, _, resident) = scope.into_parts();
                    if resident.process().status != ProcessStatus::TrapWaiting {
                        return false;
                    }
                    let Some(crate::task::PendingResidentMaterialization::NameRegistry(pending)) =
                        task.pending_resident_materialization.as_mut()
                    else {
                        return false;
                    };
                    let Some(call) = pending.call.as_ref() else {
                        return false;
                    };
                    let Some(home) = pending.port_home.as_mut() else {
                        return false;
                    };
                    let completion = source.as_ref().expect("one original name result");
                    if !matches!(home.phase, crate::task::PortNamePhase::Running)
                        || home.port != completion.port
                        || task.interp.direct_process_bif_source_ip(call).ok()
                            != Some(completion.resume_ip)
                    {
                        return false;
                    }
                    home.phase = crate::task::PortNamePhase::Completed(
                        source.take().expect("one qualified name result"),
                    );
                    true
                })
                .unwrap_or(false);
            if accepted {
                lease.process_mut().status = ProcessStatus::Runnable;
                let _ = lease.finish_queued(false);
            } else {
                lease
                    .restore_origin()
                    .expect("rejected name completion restores original seat");
            }
        }
        if let Some(source) = source
            && let Err(incident) = source.retire()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    /// Transfer the sole executed result to the original parked Port home call.
    /// Rejected sources retire only after the exact resident lease is restored.
    #[cfg(feature = "beam")]
    pub(crate) fn accept_port_demonitor_ack(
        &mut self,
        ack: dreamvm_resources::cross_sched::SelectedPortDemonitorAck,
    ) {
        let (caller, port, reference, resume_ip, flush, info, was_active, incident) =
            ack.into_parts();
        let current = self
            .state
            .pid_directory_handle()
            .directory_generation(&caller);
        let generation = current.and_then(|current| {
            if port.local_parts(self.state.identity_domain()).is_none()
                || reference
                    .local_parts(self.state.identity_domain())
                    .is_none()
            {
                return None;
            }
            self.with_beam_task(&caller, |task| {
                let Some(crate::task::PendingResidentMaterialization::PortHome(pending)) =
                    task.pending_resident_materialization.as_ref()
                else {
                    return None;
                };
                let qualifier = pending.demonitor_ack.as_ref()?;
                (qualifier.generation == current
                    && qualifier.reference == reference
                    && qualifier.options.flush == flush
                    && qualifier.options.info == info
                    && pending.port == port
                    && task.interp.ip == resume_ip
                    && pending.validates(&task.interp)
                    && matches!(
                        pending.phase,
                        crate::port_home_operation::PortHomePhase::Running
                    ))
                .then_some(qualifier.generation)
            })
            .flatten()
        });
        let Some(generation) = generation else {
            if let Some(incident) = incident {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        };
        self.accept_port_home_completion(
            caller,
            generation,
            dreamvm_node_substrate::selected_port_home::SelectedPortHomeCompletion {
                port,
                resume_ip,
                incident,
                result:
                    dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::Demonitor {
                        reference,
                        options: dreamvm_port::ResidentPortDemonitorOptions { flush, info },
                        was_active,
                    },
            },
        );
    }

    #[cfg(feature = "beam")]
    pub(crate) fn record_consumed_port_link_exit(
        &mut self,
        caller: &DreamPid,
        port: &dreamvm_term::Port,
    ) {
        self.with_beam_task_mut(caller, |task| {
            if let Some(crate::task::PendingResidentMaterialization::PortHome(pending)) =
                task.pending_resident_materialization.as_mut()
                && pending.port == *port
                && let Some(link) = &mut pending.link
            {
                link.exit_consumed = true;
            }
        });
    }

    #[cfg(feature = "beam")]
    pub(crate) fn accept_port_home_completion(
        &mut self,
        caller: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        completion: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCompletion,
    ) {
        let mut source = Some(completion);
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
            == Some(generation)
            && self.residents.claim_current_thread().is_ok()
            && let Ok(Some(mut lease)) = self.residents.lease_pid(&caller)
        {
            let accepted = lease
                .with_active_beam(|scope| {
                    let (task, _, _, resident) = scope.into_parts();
                    if resident.process().status != ProcessStatus::TrapWaiting {
                        return false;
                    }
                    let Some(crate::task::PendingResidentMaterialization::PortHome(pending)) =
                        task.pending_resident_materialization.as_mut()
                    else {
                        return false;
                    };
                    let completion = source.as_ref().expect("one original home completion");
                    if !pending.validates(&task.interp)
                        || !matches!(
                            pending.phase,
                            crate::port_home_operation::PortHomePhase::Running
                        )
                        || pending.port != completion.port
                        || task.interp.ip != completion.resume_ip
                    {
                        return false;
                    }
                    pending.phase = crate::port_home_operation::PortHomePhase::Completed(
                        source.take().expect("one qualified home result"),
                    );
                    true
                })
                .unwrap_or(false);
            if accepted {
                lease.process_mut().status = ProcessStatus::Runnable;
                let _ = lease.finish_queued(false);
            } else {
                lease
                    .restore_origin()
                    .expect("rejected result restores original seat");
            }
        }
        if let Some(rejected) = source
            && let Err(incident) = rejected.retire()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    /// Transfer the sole host completion to the original parked birth purpose.
    /// Rejected sources retire only after the exact resident lease is restored.
    #[cfg(feature = "beam")]
    pub(crate) fn accept_classic_birth_completion(
        &mut self,
        caller: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        resume_ip: usize,
        port: dreamvm_term::Port,
        result: Result<
            dreamvm_bif_inet::PreparedClassicBirth,
            dreamvm_bif_inet::ClassicBirthFailure,
        >,
    ) {
        let mut source = Some(result);
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
            == Some(generation)
            && self.residents.claim_current_thread().is_ok()
            && let Ok(Some(mut lease)) = self.residents.lease_pid(&caller)
        {
            let accepted = lease
                .with_active_beam(|scope| {
                    let (task, _heap_scope, _store_roots, resident) = scope.into_parts();
                    if resident.process().status != ProcessStatus::TrapWaiting
                        || task.interp.ip != resume_ip
                    {
                        return false;
                    }
                    let Some(crate::task::PendingResidentMaterialization::ClassicBirth(pending)) =
                        task.pending_resident_materialization.as_mut()
                    else {
                        return false;
                    };
                    match pending.accept_completion(
                        resume_ip,
                        &port,
                        source.take().expect("one original host completion"),
                    ) {
                        Ok(()) => true,
                        Err(rejected) => {
                            source = Some(rejected);
                            false
                        }
                    }
                })
                .unwrap_or(false);
            if accepted {
                lease.process_mut().status = ProcessStatus::Runnable;
                let _ = lease.finish_queued(false);
            } else {
                lease
                    .restore_origin()
                    .expect("rejected completion restores original seat");
            }
        }
        if let Some(rejected) = source {
            dreamvm_node_substrate::retire_classic_birth_result(rejected);
        }
    }

    /// Fold selected signals with the VM's exact configured tracer port table.
    #[cfg(feature = "beam")]
    pub(crate) fn drain_selected_process_signals_with_ports(
        &mut self,
        resident_pid: &DreamPid,
        service: Option<bool>,
        port_table: &mut dreamvm_port::PortTable,
        deliveries: &Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    ) -> bool {
        if self.resident_has_pending_owner_exit(resident_pid) {
            return false;
        }
        let service = service.unwrap_or_else(|| !self.resident_has_pending_service(resident_pid));
        self.drain_native_process_signals_with_service(
            resident_pid,
            service,
            None,
            Some(port_table),
            Some(deliveries),
        )
    }

    /// Install one parsed active-HTTP delivery on its exact destination owner.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_http_delivery(
        &mut self,
        pid: &DreamPid,
        parsed: dreamvm_resources::http_delivery::HttpParsed,
        socket: dreamvm_resources::socket_delivery::SocketIdentity,
        kind: dreamvm_resources::socket_delivery::SocketKind,
        emit_passive: bool,
    ) -> SelectedSocketDataAdmission {
        let Some(owner_kind) = self.resident_execution_kind(pid) else {
            return SelectedSocketDataAdmission::Absent;
        };
        let install =
            |process: &mut dreamvm_process::Process, nil: ExecutionWord, parsed, socket| {
                let Ok(builder) =
                    dreamvm_resources::http_delivery::SelectedDeferredHttpMessageBuilder::try_new(
                        parsed,
                        socket,
                        kind,
                        emit_passive,
                        nil,
                    )
                else {
                    return false;
                };
                process
                    .try_push_selected_deferred_message_builder(Box::new(builder))
                    .is_ok()
            };
        let admitted = match owner_kind {
            ResidentExecutionKind::Beam | ResidentExecutionKind::Taskless => {
                let Ok((_state, residents, _absence)) = self.split_resident_gc_owner(pid) else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("a classified HTTP destination retains Store authority")
                else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let admitted = match owner_kind {
                    ResidentExecutionKind::Beam => lease
                        .with_active_beam(|scope| {
                            let (_task, heap_scope, _store, mut resident) = scope.into_parts();
                            install(resident.process_mut(), heap_scope.nil(), parsed, socket)
                        })
                        .ok(),
                    ResidentExecutionKind::Taskless => lease
                        .with_taskless_gc_scope(|process, heap_scope, _store| {
                            install(process, heap_scope.nil(), parsed, socket)
                        })
                        .ok(),
                    _ => unreachable!(),
                };
                let _ = lease.restore_origin();
                let Some(admitted) = admitted else {
                    return SelectedSocketDataAdmission::Retry;
                };
                admitted
            }
            ResidentExecutionKind::RustHost => {
                let Some((directory, key)) = self.host_attachments.active_identity(pid) else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let Ok((_state, residents, _native_owner)) = self.split_rust_host_gc_owner(
                    pid,
                    directory,
                    crate::host_attachment::RustHostEffectPurpose::Live,
                ) else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("an active HTTP RustHost retains Store authority")
                else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let admitted = lease
                    .with_rust_host_gc_scope(key, |process, heap_scope, _store| {
                        install(process, heap_scope.nil(), parsed, socket)
                    })
                    .ok();
                let _ = lease.restore_origin();
                let Some(admitted) = admitted else {
                    return SelectedSocketDataAdmission::Retry;
                };
                admitted
            }
            ResidentExecutionKind::PendingSpawn | ResidentExecutionKind::Fiber => {
                return SelectedSocketDataAdmission::Retry;
            }
        };
        if admitted {
            SelectedSocketDataAdmission::Installed
        } else {
            SelectedSocketDataAdmission::Retry
        }
    }

    /// Install one raw active socket delivery without consuming its source on
    /// destination admission refusal.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_socket_data_delivery(
        &mut self,
        pid: &DreamPid,
        builder: dreamvm_resources::socket_delivery::SelectedDeferredSocketDataBuilder,
    ) -> SelectedSocketDataAdmission {
        self.install_selected_socket_deferred_builder(pid, Box::new(builder))
    }

    /// Install one standalone active-count passive notice under its exact
    /// retained socket placeholder authority.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_socket_passive_delivery(
        &mut self,
        pid: &DreamPid,
        builder: dreamvm_resources::socket_delivery::SelectedDeferredSocketPassiveBuilder,
    ) -> SelectedSocketDataAdmission {
        self.install_selected_socket_deferred_builder(pid, Box::new(builder))
    }

    /// Install one bounded classic inet port-data delivery while retaining its
    /// typed scheduler source through destination admission.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_socket_port_data_delivery(
        &mut self,
        pid: &DreamPid,
        builder: dreamvm_resources::socket_delivery::SelectedDeferredSocketPortDataBuilder,
    ) -> SelectedSocketDataAdmission {
        self.install_selected_socket_deferred_builder(pid, Box::new(builder))
    }

    /// Install one bounded typed UDP datagram while retaining its scheduler
    /// source until destination placeholder admission succeeds.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_socket_datagram_delivery(
        &mut self,
        pid: &DreamPid,
        builder: dreamvm_resources::socket_delivery::SelectedDeferredSocketDatagramBuilder,
    ) -> SelectedSocketDataAdmission {
        self.install_selected_socket_deferred_builder(pid, Box::new(builder))
    }

    /// Install one bounded typed SCTP delivery while retaining its scheduler
    /// source until destination placeholder admission succeeds.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_socket_sctp_delivery(
        &mut self,
        pid: &DreamPid,
        builder: dreamvm_resources::socket_delivery::SelectedDeferredSocketSctpBuilder,
    ) -> SelectedSocketDataAdmission {
        self.install_selected_socket_deferred_builder(pid, Box::new(builder))
    }

    /// Install one bounded framed binary delivery under the exact retained
    /// socket placeholder authority.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_socket_framed_delivery(
        &mut self,
        pid: &DreamPid,
        builder: dreamvm_resources::socket_delivery::SelectedDeferredSocketFramedBuilder,
    ) -> SelectedSocketDataAdmission {
        self.install_selected_socket_deferred_builder(pid, Box::new(builder))
    }

    /// Install one bounded list-mode socket delivery under the same exact
    /// placeholder authority as a raw binary delivery.
    #[cfg(feature = "beam")]
    pub(crate) fn install_selected_socket_list_delivery(
        &mut self,
        pid: &DreamPid,
        builder: dreamvm_resources::socket_delivery::SelectedDeferredSocketListBuilder,
    ) -> SelectedSocketDataAdmission {
        self.install_selected_socket_deferred_builder(pid, Box::new(builder))
    }

    #[cfg(feature = "beam")]
    fn install_selected_socket_deferred_builder(
        &mut self,
        pid: &DreamPid,
        builder: Box<dyn dreamvm_error::DeferredMessageBuilder>,
    ) -> SelectedSocketDataAdmission {
        let Some(owner_kind) = self.resident_execution_kind(pid) else {
            return SelectedSocketDataAdmission::Absent;
        };
        let mut builder = Some(builder);
        let mut install = |process: &mut dreamvm_process::Process| {
            let builder = builder
                .take()
                .expect("one selected socket admission visits one destination");
            process
                .try_push_selected_deferred_message_builder(builder)
                .is_ok()
        };
        let admitted = match owner_kind {
            ResidentExecutionKind::Beam | ResidentExecutionKind::Taskless => {
                let Ok((_state, residents, _absence)) = self.split_resident_gc_owner(pid) else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("a classified socket destination retains Store authority")
                else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let admitted = match owner_kind {
                    ResidentExecutionKind::Beam => lease
                        .with_active_beam(|scope| {
                            let (_task, _heap_scope, _store, mut resident) = scope.into_parts();
                            install(resident.process_mut())
                        })
                        .ok(),
                    ResidentExecutionKind::Taskless => lease
                        .with_taskless_gc_scope(|process, _heap_scope, _store| install(process))
                        .ok(),
                    _ => unreachable!(),
                };
                let _ = lease.restore_origin();
                let Some(admitted) = admitted else {
                    return SelectedSocketDataAdmission::Retry;
                };
                admitted
            }
            ResidentExecutionKind::RustHost => {
                let Some((directory, key)) = self.host_attachments.active_identity(pid) else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let Ok((_state, residents, _native_owner)) = self.split_rust_host_gc_owner(
                    pid,
                    directory,
                    crate::host_attachment::RustHostEffectPurpose::Live,
                ) else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("an active socket RustHost retains Store authority")
                else {
                    return SelectedSocketDataAdmission::Retry;
                };
                let admitted = lease
                    .with_rust_host_gc_scope(key, |process, _heap_scope, _store| install(process))
                    .ok();
                let _ = lease.restore_origin();
                let Some(admitted) = admitted else {
                    return SelectedSocketDataAdmission::Retry;
                };
                admitted
            }
            ResidentExecutionKind::PendingSpawn | ResidentExecutionKind::Fiber => {
                return SelectedSocketDataAdmission::Retry;
            }
        };
        if admitted {
            SelectedSocketDataAdmission::Installed
        } else {
            SelectedSocketDataAdmission::Retry
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn advance_original_home_port_trace_change(
        &mut self,
        table: &dreamvm_port::PortTable,
        actor: &DreamPid,
        transfer: &mut dreamvm_process::SelectedTraceChangeRequest,
    ) -> Option<(
        dreamvm_error::SelectedTraceChangeOutcome,
        Option<crate::host_attachment::HostPanic>,
    )> {
        use dreamvm_error::{SelectedTraceChangeOutcome as Outcome, YieldingTraceTarget};
        let YieldingTraceTarget::Port(port) = &transfer.request.target else {
            return Some((Outcome::Badarg, None));
        };
        match table.selected_port_home(port) {
            Ok(Some(home)) if home == table.original_home() => {}
            Ok(None) => return Some((Outcome::TargetGone, None)),
            _ => return Some((Outcome::Badarg, None)),
        }
        if let Some(admission) = transfer.admission.as_ref() {
            if transfer.probe.is_none() {
                match self.prepare_selected_trace_change_probe(actor, &transfer.request) {
                    Ok(probe) => transfer.probe = probe,
                    Err(outcome) => return Some((outcome, None)),
                }
            }
            let probe = transfer.probe.as_mut()?;
            match self.advance_selected_trace_change_probe(
                actor,
                &transfer.request,
                admission,
                probe,
            ) {
                Ok(Ok(SelectedTraceProbeStep::Advanced | SelectedTraceProbeStep::Retry)) => {
                    return None;
                }
                Ok(Ok(SelectedTraceProbeStep::Ready)) => {}
                Ok(Err(outcome)) => return Some((outcome, None)),
                Err(incident) => return Some((Outcome::Retired, Some(incident))),
            }
        }
        self.settle_selected_port_trace_change(
            port,
            &transfer.request,
            transfer.admission.as_ref(),
            transfer.probe.as_deref(),
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn transfer_selected_port_trace_change_home(
        &mut self,
        actor: &DreamPid,
        table: Option<&dreamvm_port::PortTable>,
        request: &dreamvm_error::YieldingTrace4Request,
    ) -> Result<bool, dreamvm_error::SelectedTraceChangeOutcome> {
        use dreamvm_error::{SelectedTraceChangeOutcome as Outcome, YieldingTraceTarget};
        let YieldingTraceTarget::Port(port) = &request.target else {
            unreachable!("only Port subjects transfer to Home");
        };
        let table = table.ok_or(Outcome::Retired)?;
        let home = table
            .selected_port_home(port)
            .map_err(|_| Outcome::Badarg)?
            .ok_or(Outcome::TargetGone)?;
        let sender = match self.host_op_router.as_ref() {
            Some(router) => Some(router.senders.get(home).ok_or(Outcome::Retired)?.clone()),
            None if home == table.original_home() => {
                if self.pending_selected_host_relationship.is_some() {
                    return Ok(false);
                }
                None
            }
            None => return Err(Outcome::Retired),
        };
        let domain = self.state.identity_domain().clone();
        let (index, source) = self
            .with_resident_mut(actor, |process| {
                process.inbox.take_selected_trace_change_home_source(false)
            })
            .flatten()
            .expect("the same actor retains its original front trace request");
        let operation = HostOp::SelectedPortTraceMutation(
            dreamvm_node_substrate::selected_port_trace_mutation::SelectedPortTraceMutation::new(
                domain,
                actor.clone(),
                source,
            ),
        );
        let accepted = if let Some(sender) = sender {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                sender.send_recovering(operation)
            })) {
                Ok(Ok(())) => true,
                Ok(Err(rejected)) => {
                    let HostOp::SelectedPortTraceMutation(source) = rejected.into_op() else {
                        unreachable!("exact original mutation source");
                    };
                    let original = source.into_source();
                    self.with_resident_mut(actor, |process| {
                        process
                            .inbox
                            .restore_selected_trace_change_home_source(index, original);
                    })
                    .expect("same synchronous actor retains its arrival seat");
                    return Ok(false);
                }
                Err(incident) => {
                    // HostOpSender notifies only after exact queue acceptance.
                    // Never restore or replay the accepted original request.
                    crate::host_attachment::retire_panic_contained(incident);
                    true
                }
            }
        } else {
            self.pending_selected_host_relationship = Some(
                PendingSelectedHostRelationship::from_operation(Some(operation)),
            );
            true
        };
        if accepted {
            self.with_resident_mut(actor, |process| {
                process.inbox.commit_selected_trace_change_home_slot(index)
            })
            .expect("same actor settles only its transferred arrival slot");
        }
        Ok(accepted)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_port_trace_mutation(
        &mut self,
        source: dreamvm_node_substrate::selected_port_trace_mutation::SelectedPortTraceMutation,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship =
            Some(PendingSelectedHostRelationship::from_operation(Some(
                HostOp::SelectedPortTraceMutation(source),
            )));
    }

    #[cfg(feature = "beam")]
    pub(crate) fn settle_selected_port_trace_change(
        &mut self,
        port: &dreamvm_term::Port,
        request: &dreamvm_error::YieldingTrace4Request,
        admission: Option<&Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
        probe: Option<&dreamvm_process::SelectedTraceChangeProbe>,
    ) -> Option<(
        dreamvm_error::SelectedTraceChangeOutcome,
        Option<crate::host_attachment::HostPanic>,
    )> {
        use dreamvm_error::{SelectedTraceChangeOutcome as Outcome, YieldingTrace4Purpose};
        use dreamvm_trace::registry::{
            SelectedTraceDestination as Destination, SelectedTraceeAssociation as Association,
            SelectedTraceePrepareRejection as Prepare,
            SelectedTraceePublicationRejection as Rejection,
        };
        if !matches!(request.purpose, YieldingTrace4Purpose::Ordinary) {
            return Some((Outcome::Badarg, None));
        }
        let vm = self.vm_registries.as_ref().map(Arc::clone)?;
        let domain = self.state.identity_domain().clone();
        let Some(identity) =
            dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, &domain)
        else {
            return Some((Outcome::Badarg, None));
        };
        let mut reservation = None;
        let mut proposed = None;
        let mut session_pin = None;
        let mut prepared = None;
        let mut displaced = None;
        let mut first = None;
        let mut accepted = false;
        let outcome = {
            let mut sessions = vm
                .trace
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut prepare = || {
                // Activation requires every canonical withdrawal to hold this
                // same guard. The Live observation cannot escape that fence.
                match vm.system_profile_port_is_alive(port) {
                    Some(true) => {}
                    Some(false) => return Some(Outcome::TargetGone),
                    None => return Some(Outcome::Retired),
                }
                if sessions.get(request.session_id).is_none() {
                    return Some(Outcome::MissingSession);
                }
                if let Some(probe) = probe
                    && !sessions.selected_port_tracee_snapshot_matches(
                        &probe.snapshot,
                        &identity,
                        &domain,
                    )
                {
                    return Some(Outcome::Retired);
                }
                reservation = Some(
                    match sessions.reserve_selected_port_tracee(request.session_id, 1) {
                        Ok(reservation) => reservation,
                        Err(Rejection::Allocation) => return None,
                        Err(Rejection::MissingSession) => return Some(Outcome::MissingSession),
                        Err(Rejection::IdentityExhausted) => return Some(Outcome::Retired),
                    },
                );
                if request.enable || request.destination.is_some() {
                    proposed = match &request.destination {
                        Some(dreamvm_error::YieldingTraceDestination::Process(pid)) => {
                            Some(Association::Direct(Destination::Process(pid.clone())))
                        }
                        Some(dreamvm_error::YieldingTraceDestination::Port(port)) => {
                            Some(Association::Direct(Destination::Port(port.clone())))
                        }
                        Some(dreamvm_error::YieldingTraceDestination::Module { module, state }) => {
                            Some(Association::Direct(Destination::Module {
                                module: module.clone(),
                                state: state.clone(),
                            }))
                        }
                        None => {
                            session_pin = sessions.selected_session_handle(request.session_id);
                            session_pin
                                .as_ref()
                                .map(|handle| Association::Session(Arc::downgrade(handle)))
                        }
                    };
                }
                let change = self.with_resident_ops(|ops| {
                    sessions.prepare_selected_port_tracee_change(
                        request.session_id,
                        &identity,
                        &domain,
                        request.enable,
                        request.flags,
                        proposed.as_ref(),
                        |left, right| {
                            probe
                                .and_then(|probe| probe.associations_match)
                                .map(Ok)
                                .unwrap_or_else(|| selected_trace4_associations_match(left, right))
                        },
                        |old, _port| match old.destination() {
                            None => Ok(false),
                            Some(Destination::Process(pid)) => Ok(ops.is_alive_observed(&pid)),
                            Some(Destination::Port(port)) => {
                                vm.system_profile_port_is_alive(&port).ok_or(())
                            }
                            Some(Destination::Module { module, state }) => {
                                if module.as_str() != "erl_tracer" {
                                    return probe
                                        .and_then(|probe| probe.callback.as_ref())
                                        .and_then(|callback| callback.enabled)
                                        .ok_or(());
                                }
                                let (pid, port) = state.trace_state_endpoint().map_err(|_| ())?;
                                match (pid, port) {
                                    (Some(pid), None) => Ok(ops.is_alive_observed(&pid)),
                                    (None, Some(port)) => {
                                        vm.system_profile_port_is_alive(&port).ok_or(())
                                    }
                                    (None, None) => Ok(false),
                                    (Some(_), Some(_)) => Err(()),
                                }
                            }
                        },
                    )
                });
                prepared = Some(match change {
                    Ok(change) => change,
                    Err(Prepare::MissingSession) => return Some(Outcome::MissingSession),
                    Err(Prepare::AlreadyTraced) => return Some(Outcome::Badarg),
                    Err(Prepare::MissingTracer | Prepare::Probe(())) => {
                        return Some(Outcome::Retired);
                    }
                });
                Some(Outcome::Applied { changed: false })
            };
            match prepare() {
                Some(Outcome::Applied { .. }) => {
                    let mut published = false;
                    let mut commit = || {
                        displaced = sessions
                            .publish_selected_port_tracee(
                                reservation.as_ref().expect("same admitted Port session"),
                                &identity,
                                &domain,
                                prepared
                                    .take()
                                    .expect("one prepared Port publication")
                                    .publication,
                            )
                            .expect("same registry guard retains the admitted session");
                        published = true;
                        accepted = true;
                    };
                    match admission {
                        Some(admission) => {
                            match admission.with_publication_permission(&domain, &mut commit) {
                                Ok(Ok(())) => {
                                    assert!(
                                        published,
                                        "Port publication consumes its admitted permission once"
                                    );
                                    Some(Outcome::Applied { changed: false })
                                }
                                Ok(Err(_)) => Some(Outcome::Retired),
                                Err(incident) => {
                                    first = Some(incident);
                                    Some(if published {
                                        Outcome::Applied { changed: false }
                                    } else {
                                        Outcome::Retired
                                    })
                                }
                            }
                        }
                        None => Some(Outcome::Retired),
                    }
                }
                outcome => outcome,
            }
        };
        // The original actor and registry loans end before any source retires.
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(prepared))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(proposed))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(session_pin))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reservation))),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced))),
            &mut first,
        );
        if accepted {
            Some((Outcome::Applied { changed: false }, first))
        } else if first.is_some() {
            Some((Outcome::Retired, first))
        } else {
            outcome.map(|outcome| (outcome, None))
        }
    }

    /// Allocation-complete selected busy-dist park settlement.
    #[cfg(feature = "beam")]
    pub(crate) fn settle_selected_dist_port_suspend(
        &mut self,
        sender: &DreamPid,
        dist_port: &dreamvm_term::Port,
    ) -> Result<(), ()> {
        self.with_resident_owner(|owner| owner.settle_selected_dist_port_suspend(sender, dist_port))
    }

    /// Snapshot this scheduler's exact busy-dist resume cohort.
    #[cfg(feature = "beam")]
    pub(crate) fn try_snapshot_selected_dist_port_parked(
        &mut self,
        dist_port: &dreamvm_term::Port,
    ) -> Result<Vec<DreamPid>, ()> {
        self.with_resident_owner(|owner| owner.try_snapshot_selected_dist_port_parked(dist_port))
    }

    /// Settle one sender retained by the selected busy-dist resume cursor.
    #[cfg(feature = "beam")]
    pub(crate) fn settle_selected_dist_port_resume_sender(
        &mut self,
        sender: &DreamPid,
        dist_port: &dreamvm_term::Port,
    ) -> Result<(), ()> {
        self.with_resident_owner(|owner| {
            owner.settle_selected_dist_port_resume_sender(sender, dist_port)
        })
    }

    /// Settle one selected file-device receive event before host dispatch.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "retry returns the exact retained message and token transaction without allocating on refusal"
    )]
    fn settle_selected_file_device_receive(
        &mut self,
        pending: SelectedFileDeviceReceiveSettlement,
    ) -> Result<(), SelectedFileDeviceReceiveSettlement> {
        let SelectedFileDeviceReceiveSettlement {
            receiver,
            state: pending,
        } = pending;
        let prepared = match pending {
            SelectedFileDeviceReceiveSettlementState::Native { message, token } => {
                let Some(vm) = self.vm_registries.as_deref() else {
                    return Err(SelectedFileDeviceReceiveSettlement {
                        receiver,
                        state: SelectedFileDeviceReceiveSettlementState::Native { message, token },
                    });
                };
                let Some((tracer, recipe)) =
                    dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event(
                        vm, &receiver, message, token,
                    )
                else {
                    return Ok(());
                };
                (tracer, recipe)
            }
            SelectedFileDeviceReceiveSettlementState::Recipe { tracer, recipe } => (tracer, recipe),
        };
        let (tracer, recipe) = prepared;
        let route = match self.state.prepare_resident_delivery_route(&tracer) {
            Ok(Some(route)) => route,
            Ok(None) => {
                drop(recipe);
                return Ok(());
            }
            Err(()) => {
                return Err(SelectedFileDeviceReceiveSettlement {
                    receiver,
                    state: SelectedFileDeviceReceiveSettlementState::Recipe { tracer, recipe },
                });
            }
        };
        let delivery = match route.prepare_seq_trace_receive(recipe) {
            Ok(delivery) => delivery,
            Err(error) => {
                return Err(SelectedFileDeviceReceiveSettlement {
                    receiver,
                    state: SelectedFileDeviceReceiveSettlementState::Recipe {
                        tracer,
                        recipe: error.into_recipe(),
                    },
                });
            }
        };
        let mut context = ResidentCallbackContext {
            state: &mut self.state,
            residents: ResidentAccess::Unleased(&mut self.residents),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        if let Err(incident) =
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery)
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        Ok(())
    }

    /// Drive selected file devices, settling receive tracing before callback.
    ///
    /// The service is withdrawn from the kernel while one purpose-specific
    /// transaction runs. A failed trace route returns the exact recipe to the
    /// driver. A successful route releases callback dispatch for a later pass,
    /// so ETF conversion can neither precede the trace nor replay removal.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_file_device_service_with(
        &mut self,
        mut observe: impl FnMut(&'static str, u32, Duration),
    ) -> bool {
        let Some(mut service) = self.file_device_service.take() else {
            return false;
        };
        let started = Instant::now();
        if self.residents.claim_current_thread().is_err() {
            self.file_device_service = Some(service);
            return false;
        }
        let mut context = FileDeviceServiceContext {
            state: &mut self.state,
            residents: &mut self.residents,
            work_performed: 0,
            _scope: std::marker::PhantomData,
        };
        let messages = service.drive(&mut context);
        let detach_work = context.work_performed;
        observe(service.type_name(), messages, started.elapsed());
        if service.is_closed() {
            return messages > 0 || detach_work != 0;
        }
        let mut progressed = messages > 0 || detach_work != 0;
        if let Some(pending) = service.take_pending_receive_settlement() {
            progressed |= match self.settle_selected_file_device_receive(pending) {
                Ok(()) => {
                    service.commit_pending_receive_settlement();
                    true
                }
                Err(pending) => {
                    service.restore_pending_receive_settlement(pending);
                    false
                }
            };
        }
        self.file_device_service = Some(service);
        progressed
    }

    #[cfg(feature = "beam")]
    pub(crate) fn file_device_mailbox_work_pending(&self) -> bool {
        self.file_device_service
            .as_ref()
            .is_some_and(|service| service.has_pending_mailbox_work())
    }
}
