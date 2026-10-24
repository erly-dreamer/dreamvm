//! Selected port lifecycle: close trace, control scheduling, host relationships and birth heads.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedPortCloseTrace {
    pub(crate) storage: Vec<SelectedPortCloseTraceState>,
}

#[cfg(feature = "beam")]
// Only an accepted cold Home header owns these original displaced sources.
// Keep them inline: transferring an already committed close cannot allocate.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedPortCloseSources {
    Natural(
        dreamvm_port::SelectedPortDelivery,
        dreamvm_port::SelectedPortRetirement,
    ),
    Exit(dreamvm_port::SelectedCommittedPortExit),
    Bang(dreamvm_port::SelectedClosedPort, OwnedTerm),
}

#[cfg(feature = "beam")]
pub(crate) struct SelectedPortCloseTraceState {
    pub(crate) incident: Option<Box<dyn std::any::Any + Send>>,
    pub(crate) send_closed: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) send_routes: Option<dreamvm_trace::registry::SelectedPortTraceRouteSnapshot>,
    pub(crate) connect_receive: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) connect_receive_routes:
        Option<dreamvm_trace::registry::SelectedPortTraceRouteSnapshot>,
    pub(crate) event: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) routes: Option<dreamvm_trace::registry::SelectedPortTraceRouteSnapshot>,
    pub(crate) retirement: Option<dreamvm_trace::registry::PreparedSelectedPortTraceRetirement>,
    pub(crate) unregister: Option<SelectedPortNameCleanup>,
    pub(crate) unregister_event: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) closing_name_route: Option<dreamvm_port::SelectedPortLiveRetirement>,
    pub(crate) links: Vec<dreamvm_process::PreparedResidentPortExitDelivery>,
    pub(crate) downs: Option<dreamvm_port::PreparedPortTraceMonitorDownRetention>,
    pub(crate) closed_delivery: Option<dreamvm_port::PreparedPortClosedDelivery>,
    pub(crate) connected_delivery: Option<dreamvm_port::PreparedPortConnectedDelivery>,
    pub(crate) control_send: Option<SelectedPortControlSend>,
    pub(crate) completion: Option<SelectedPortCloseTraceCompletion>,
    // Original output FIFO source and its already-admitted canonical arrival.
    pub(crate) output_delivery: Option<(
        dreamvm_port::SelectedPortDelivery,
        Option<dreamvm_process::PreparedResidentSignalDelivery>,
    )>,
    pub(crate) close_sources: Option<SelectedPortCloseSources>,
    pub(crate) connect: Option<(dreamvm_term::Port, DreamPid)>,
    pub(crate) input: Option<(dreamvm_term::Port, bool)>,
    pub(crate) control_schedule: Option<SelectedPortControlSchedule>,
}

// This descriptor stays in the original cold Home header. It owns no request
// or result channel; each phase refers to the same admitted callback/result.
#[cfg(feature = "beam")]
pub(crate) struct SelectedPortControlSchedule {
    pub(crate) execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution,
    pub(crate) port: dreamvm_term::Port,
    pub(crate) message: Option<OwnedTerm>,
    pub(crate) routes: dreamvm_trace::registry::SelectedPortTraceRouteSnapshot,
    pub(crate) event: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) out_event: Option<PreparedSelectedRelationshipTrace>,
    pub(crate) phase: SelectedPortControlSchedulePhase,
    pub(crate) scheduler_id: u32,
}

#[cfg(feature = "beam")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectedPortControlSchedulePhase {
    In,
    Receive,
    Ready,
    Out,
    Complete,
}

#[cfg(feature = "beam")]
impl SelectedPortControlSchedule {
    fn retire(mut self) -> std::thread::Result<()> {
        let mut first = None;
        for event in [self.event.take(), self.out_event.take()]
            .into_iter()
            .flatten()
        {
            retain_first_panic(event.retire(), &mut first);
        }
        retain_first_panic(self.routes.retire(), &mut first);
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.message))),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }
}

#[cfg(feature = "beam")]
pub(crate) struct SelectedPortControlSend {
    pub(crate) port: dreamvm_term::Port,
    pub(crate) receiver: DreamPid,
    pub(crate) phase: SelectedPortControlSendPhase,
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "port-control message preparation retains the original reply plan across retry without allocating a holder"
)]
pub(crate) enum SelectedPortControlSendPhase {
    Reply,
    Building {
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    },
    Message(OwnedTerm),
}

#[cfg(feature = "beam")]
pub(crate) struct SelectedPortNameCleanup {
    port: dreamvm_term::Port,
    name: dreamvm_term::AtomIndex,
    registry: dreamvm_process::name_registry::SharedNameRegistry,
}

#[cfg(feature = "beam")]
impl SelectedPortNameCleanup {
    fn commit(&self) {
        let mut registry = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.selected_unregister(
            &self.name,
            &mut |target| matches!(target, Ok(RegName::Port(port)) if port == self.port),
        );
    }
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "the preadmitted cold header retains the original executed completion without allocating after close"
)]
pub(crate) enum SelectedPortCloseTraceCompletion {
    Caller(
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeDestination,
        dreamvm_node_substrate::selected_port_home::SelectedPortHomeCompletion,
    ),
    Driver {
        incident: Option<Box<dyn std::any::Any + Send>>,
        receipt: Option<dreamvm_resources::socket_delivery::ClosedSocketNoticeReceipt>,
    },
    NameCaller(
        dreamvm_node_substrate::ResidentHostEffects,
        dreamvm_node_substrate::selected_port_home::SelectedPortNameCompletion,
    ),
}

#[cfg(feature = "beam")]
impl PreparedSelectedPortCloseTrace {
    #[allow(
        clippy::too_many_arguments,
        reason = "original lifecycle and captured home routes retain distinct roles"
    )]
    pub(crate) fn prepare_process_event(
        state: &mut ProcessState,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        operation: &erly_symbols::Atom,
        peer: &DreamPid,
        scheduler_id: u32,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<Self, Option<Self>> {
        Self::prepare_atomic_event(
            state,
            table,
            sessions,
            port,
            SelectedPortLifecycleTrace::Process { operation, peer },
            scheduler_id,
            port_senders,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "original Port and name roles retain distinct qualification"
    )]
    pub(crate) fn prepare_name_event(
        state: &mut ProcessState,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        operation: &erly_symbols::Atom,
        name: &erly_symbols::Atom,
        scheduler_id: u32,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<Self, Option<Self>> {
        Self::prepare_atomic_event(
            state,
            table,
            sessions,
            port,
            SelectedPortLifecycleTrace::Name { operation, name },
            scheduler_id,
            port_senders,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_connected_event(
        state: &mut ProcessState,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        receiver: &DreamPid,
        scheduler_id: u32,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<Self, Option<Self>> {
        Self::prepare_atomic_event(
            state,
            table,
            sessions,
            port,
            SelectedPortLifecycleTrace::SendConnected { receiver },
            scheduler_id,
            port_senders,
        )
    }

    pub(crate) fn prepare_event_routes(
        table: &dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        class: dreamvm_trace::registry::SelectedPortTraceClass,
    ) -> Result<Self, Option<Self>> {
        let domain = table.identity_domain();
        let identity = dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, domain)
            .ok_or(None)?;
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| None)?;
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
        let mut prepared = Self { storage };
        match sessions.selected_port_trace_routes(&identity, domain, class) {
            Ok(routes) => prepared.storage[0].routes = Some(routes),
            Err(_) => return Err(Some(prepared)),
        }
        Ok(prepared)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_atomic_event(
        state: &mut ProcessState,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        event: SelectedPortLifecycleTrace<'_>,
        scheduler_id: u32,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<Self, Option<Self>> {
        let mut prepared = Self::prepare_event_routes(
            table,
            sessions,
            port,
            match &event {
                SelectedPortLifecycleTrace::Receive { .. } => {
                    dreamvm_trace::registry::SelectedPortTraceClass::Receive
                }
                SelectedPortLifecycleTrace::SendConnected { .. }
                | SelectedPortLifecycleTrace::SendClosed { .. }
                | SelectedPortLifecycleTrace::SendMessage { .. } => {
                    dreamvm_trace::registry::SelectedPortTraceClass::Send
                }
                _ => dreamvm_trace::registry::SelectedPortTraceClass::Ports,
            },
        )?;
        let routes = prepared.storage[0]
            .routes
            .as_ref()
            .expect("original lifecycle route snapshot");
        if !routes.routes().is_empty() {
            match prepare_selected_port_lifecycle_trace(
                state,
                table,
                port,
                routes.routes(),
                event,
                Some(scheduler_id),
                port_senders,
            ) {
                Ok(event) => prepared.storage[0].event = Some(event),
                Err(()) => return Err(Some(prepared)),
            }
        }
        Ok(prepared)
    }

    pub(crate) fn prepare(
        state: &mut ProcessState,
        table: &mut dreamvm_port::PortTable,
        sessions: &mut dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        reason: &OwnedTerm,
        scheduler_id: u32,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<Self, Option<Self>> {
        let domain = table.identity_domain().clone();
        let identity = dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, &domain)
            .ok_or(None)?;
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| None)?;
        let retirement = sessions
            .prepare_selected_port_trace_retirement(identity.clone(), &domain)
            .map_err(|_| None)?;
        storage.push(SelectedPortCloseTraceState {
            incident: None,
            send_closed: None,
            send_routes: None,
            connect_receive: None,
            connect_receive_routes: None,
            event: None,
            routes: None,
            retirement: Some(retirement),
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
        let mut prepared = Self { storage };
        match table.prepare_trace_monitor_down_retention(port) {
            Ok(downs) => prepared.storage[0].downs = Some(downs),
            Err(_) => return Err(Some(prepared)),
        }
        match sessions.selected_port_trace_routes(
            &identity,
            &domain,
            dreamvm_trace::registry::SelectedPortTraceClass::Ports,
        ) {
            Ok(routes) => prepared.storage[0].routes = Some(routes),
            Err(_) => return Err(Some(prepared)),
        }
        let routes = prepared.storage[0]
            .routes
            .as_ref()
            .expect("original route snapshot");
        if !routes.routes().is_empty() {
            match prepare_selected_port_lifecycle_trace(
                state,
                table,
                port,
                routes.routes(),
                SelectedPortLifecycleTrace::Closed { reason },
                Some(scheduler_id),
                port_senders,
            ) {
                Ok(event) => prepared.storage[0].event = Some(event),
                Err(()) => return Err(Some(prepared)),
            }
        }
        let registry = state.name_registry_handle();
        let name = registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .selected_port_name(port);
        if let Some(name) = name {
            prepared.storage[0].unregister = Some(SelectedPortNameCleanup {
                port: port.clone(),
                name: name.clone(),
                registry,
            });
            let routes = prepared.storage[0]
                .routes
                .as_ref()
                .expect("same original close routes");
            if !routes.routes().is_empty() {
                match prepare_selected_port_lifecycle_trace(
                    state,
                    table,
                    port,
                    routes.routes(),
                    SelectedPortLifecycleTrace::Name {
                        operation: &erly_symbols::Atom::known("unregister"),
                        name: name.atom(),
                    },
                    Some(scheduler_id),
                    port_senders,
                ) {
                    Ok(event) => prepared.storage[0].unregister_event = Some(event),
                    Err(()) => return Err(Some(prepared)),
                }
            }
        }
        Ok(prepared)
    }

    pub(crate) fn retain_notifications(
        &mut self,
        table: &mut dreamvm_port::PortTable,
        checkpoint: usize,
        links: Vec<dreamvm_process::PreparedResidentPortExitDelivery>,
    ) {
        let source = &mut self.storage[0];
        assert!(source.links.is_empty());
        source.links = links;
        table.withdraw_trace_monitor_down_suffix(
            checkpoint,
            source.downs.as_mut().expect("original retained DOWN seats"),
        );
    }

    pub(crate) fn retain_closing_name_route(
        &mut self,
        closed: &mut dreamvm_port::SelectedClosedPort,
    ) {
        let source = &mut self.storage[0];
        assert!(source.closing_name_route.is_none());
        source.closing_name_route = closed.take_closing_name_route();
        // A still-flushing driver has already transferred this exact token
        // back to its original query-only Closing seat.
    }

    pub(crate) fn retain_natural_sources(
        &mut self,
        removal: &mut dreamvm_port::SelectedPortRemoval,
    ) {
        if let Some(incident) = removal.take_observer_incident() {
            retain_first_panic(Err(incident), &mut self.storage[0].incident);
        }
        assert!(self.storage[0].closing_name_route.is_none());
        self.storage[0].closing_name_route = removal.take_closing_name_route();
    }

    pub(crate) fn retain_natural_retirement(
        &mut self,
        delivery: dreamvm_port::SelectedPortDelivery,
        sources: dreamvm_port::SelectedPortRetirement,
    ) {
        assert!(self.storage[0].close_sources.is_none());
        self.storage[0].close_sources = Some(SelectedPortCloseSources::Natural(delivery, sources));
    }

    pub(crate) fn retain_committed_close(
        &mut self,
        committed: dreamvm_port::SelectedCommittedPortExit,
    ) {
        assert!(self.storage[0].close_sources.is_none());
        self.storage[0].close_sources = Some(SelectedPortCloseSources::Exit(committed));
    }

    pub(crate) fn retain_bang_close(
        &mut self,
        closed: dreamvm_port::SelectedClosedPort,
        reason: OwnedTerm,
    ) {
        assert!(self.storage[0].close_sources.is_none());
        self.storage[0].close_sources = Some(SelectedPortCloseSources::Bang(closed, reason));
    }

    pub(crate) fn finish_close_callbacks(&mut self) {
        match self.storage[0].close_sources.as_mut() {
            Some(SelectedPortCloseSources::Exit(committed)) => committed.finish_close_callbacks(),
            Some(SelectedPortCloseSources::Bang(closed, reason)) => {
                let _ = closed.finish_close_callbacks(reason, reason);
            }
            Some(SelectedPortCloseSources::Natural(..)) | None => {}
        }
    }

    pub(crate) fn retain_classic_flush(&mut self, table: &mut dreamvm_port::PortTable) {
        match self.storage[0].close_sources.as_mut() {
            Some(SelectedPortCloseSources::Exit(committed)) => {
                committed.retain_classic_flush(table);
            }
            Some(SelectedPortCloseSources::Bang(closed, _)) => {
                closed.retain_classic_flush(table);
            }
            Some(SelectedPortCloseSources::Natural(..)) | None => {}
        }
    }

    pub(crate) fn finish_close_sources(&mut self) -> std::thread::Result<()> {
        let Some(sources) = self.storage[0].close_sources.take() else {
            return Ok(());
        };
        let mut first = None;
        match sources {
            SelectedPortCloseSources::Natural(delivery, sources) => {
                retain_first_panic(sources.retire(), &mut first);
                retain_first_panic(delivery.retire(), &mut first);
            }
            SelectedPortCloseSources::Exit(mut committed) => {
                committed.finish_close_callbacks();
                let (mut closed, reason, replaced_reason) = committed.into_parts();
                self.retain_closing_name_route(&mut closed);
                retain_first_panic(closed.retire_port_data(), &mut first);
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason))),
                    &mut first,
                );
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(replaced_reason)
                    })),
                    &mut first,
                );
            }
            SelectedPortCloseSources::Bang(mut closed, reason) => {
                let _ = closed.finish_close_callbacks(&reason, &reason);
                self.retain_closing_name_route(&mut closed);
                retain_first_panic(closed.retire_port_data(), &mut first);
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason))),
                    &mut first,
                );
            }
        }
        // Exact name removal precedes stop; this second call only retires the
        // original Closing route transferred after its callbacks have finished.
        retain_first_panic(self.finish_name_unregister(), &mut first);
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn finish_name_unregister(&mut self) -> std::thread::Result<()> {
        let source = &mut self.storage[0];
        let mut first = None;
        if let Some(cleanup) = source.unregister.take() {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cleanup.commit())),
                &mut first,
            );
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cleanup))),
                &mut first,
            );
        }
        if let Some(route) = source.closing_name_route.take() {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(route))),
                &mut first,
            );
        }
        first.map_or(Ok(()), Err)
    }

    /// Admit the original BIF connect input before graph publication. OTP's
    /// non-bang set_port_connected publishes RECEIVE after changing owner,
    /// unlike the bang branch, which traces before that change.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_connect_receive(
        &mut self,
        state: &mut ProcessState,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        caller: &DreamPid,
        target: &DreamPid,
        scheduler_id: u32,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<(), ()> {
        let domain = table.identity_domain();
        let identity =
            dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, domain).ok_or(())?;
        self.storage[0].connect_receive_routes = Some(
            sessions
                .selected_port_trace_routes(
                    &identity,
                    domain,
                    dreamvm_trace::registry::SelectedPortTraceClass::Receive,
                )
                .map_err(|_| ())?,
        );
        let routes = self.storage[0]
            .connect_receive_routes
            .as_ref()
            .expect("original BIF connect RECEIVE routes");
        if routes.routes().is_empty() {
            return Ok(());
        }
        let caller = caller.clone();
        let target = target.clone();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _roots| {
            let caller = builder.pid(caller)?;
            let tag = builder.atom(erly_symbols::Atom::known("connect"))?;
            let target = builder.pid(target)?;
            let payload = builder.tuple(&[tag, target])?;
            let message = builder.tuple(&[caller, payload])?;
            builder.select_result(message)
        })
        .map_err(|_| ())?;
        let atoms = state.arc_atom_table();
        // This unpublished message has only qualified canonical identities.
        // No graph-bearing driver or tracer owner is part of its build plan.
        let message = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            state.term_domain_lease(),
            Vec::new(),
            plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
        ) {
            Ok((message, incident)) => {
                if incident {
                    tracing::error!(target: "dreamvm_sched::port_receive", "connect input build retirement contained an incident");
                }
                message
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                drop((owned, plan));
                return Err(());
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                retirement_incident,
            }) => {
                if retirement_incident {
                    tracing::error!(target: "dreamvm_sched::port_receive", "connect input refusal retirement contained an incident");
                }
                return Err(());
            }
        };
        let prepared = prepare_selected_port_lifecycle_trace(
            state,
            table,
            port,
            routes.routes(),
            SelectedPortLifecycleTrace::Receive { message: &message },
            Some(scheduler_id),
            port_senders,
        );
        // Event preparation retains the same immutable message source. The
        // local scalar-only role is never the final tracer or resource owner.
        drop(message);
        self.storage[0].connect_receive = Some(prepared?);
        Ok(())
    }

    /// Admit the exact ACK SEND before the same accepted close executes.
    #[allow(
        clippy::too_many_arguments,
        reason = "original connected ACK sources and captured route remain distinct"
    )]
    pub(crate) fn prepare_connected_send(
        &mut self,
        state: &mut ProcessState,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        receiver: &DreamPid,
        scheduler_id: u32,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<(), ()> {
        let domain = table.identity_domain();
        let identity =
            dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, domain).ok_or(())?;
        let routes = sessions
            .selected_port_trace_routes(
                &identity,
                domain,
                dreamvm_trace::registry::SelectedPortTraceClass::Send,
            )
            .map_err(|_| ())?;
        self.storage[0].send_routes = Some(routes);
        let routes = self.storage[0]
            .send_routes
            .as_ref()
            .expect("original SEND route snapshot");
        if !routes.routes().is_empty() {
            self.storage[0].send_closed = Some(prepare_selected_port_lifecycle_trace(
                state,
                table,
                port,
                routes.routes(),
                SelectedPortLifecycleTrace::SendConnected { receiver },
                Some(scheduler_id),
                port_senders,
            )?);
        }
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "original close ACK sources and captured route remain distinct"
    )]
    pub(crate) fn prepare_closed_send(
        &mut self,
        state: &mut ProcessState,
        table: &mut dreamvm_port::PortTable,
        sessions: &dreamvm_trace::registry::SessionMap,
        port: &dreamvm_term::Port,
        receiver: &DreamPid,
        scheduler_id: u32,
        port_senders: Option<&[dreamvm_node_substrate::HostOpSender]>,
    ) -> Result<(), ()> {
        let domain = table.identity_domain();
        let identity =
            dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(port, domain).ok_or(())?;
        let routes = sessions
            .selected_port_trace_routes(
                &identity,
                domain,
                dreamvm_trace::registry::SelectedPortTraceClass::Send,
            )
            .map_err(|_| ())?;
        self.storage[0].send_routes = Some(routes);
        let routes = self.storage[0]
            .send_routes
            .as_ref()
            .expect("original SEND route snapshot");
        if !routes.routes().is_empty() {
            self.storage[0].send_closed = Some(prepare_selected_port_lifecycle_trace(
                state,
                table,
                port,
                routes.routes(),
                SelectedPortLifecycleTrace::SendClosed { receiver },
                Some(scheduler_id),
                port_senders,
            )?);
        }
        Ok(())
    }

    pub(crate) fn retain_closed_delivery(
        &mut self,
        delivery: dreamvm_port::PreparedPortClosedDelivery,
    ) {
        assert!(self.storage[0].closed_delivery.is_none());
        self.storage[0].closed_delivery = Some(delivery);
    }

    pub(crate) fn retain_connected_delivery(
        &mut self,
        delivery: dreamvm_port::PreparedPortConnectedDelivery,
    ) {
        assert!(self.storage[0].connected_delivery.is_none());
        self.storage[0].connected_delivery = Some(delivery);
    }

    pub(crate) fn has_queued_schedule(&self) -> bool {
        self.storage[0].control_schedule.is_some()
    }

    pub(crate) fn discard_unaccepted_connect_events(&mut self) -> std::thread::Result<()> {
        let source = &mut self.storage[0];
        let mut first = None;
        for event in [
            source.event.take(),
            source.connect_receive.take(),
            source.send_closed.take(),
        ]
        .into_iter()
        .flatten()
        {
            retain_first_panic(event.retire(), &mut first);
        }
        for routes in [
            source.routes.take(),
            source.connect_receive_routes.take(),
            source.send_routes.take(),
        ]
        .into_iter()
        .flatten()
        {
            retain_first_panic(routes.retire(), &mut first);
        }
        if let Some(delivery) = source.connected_delivery.take() {
            retain_first_panic(delivery.retire(), &mut first);
        }
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn discard_connect_link_event(&mut self) -> std::thread::Result<()> {
        self.storage[0]
            .event
            .take()
            .map_or(Ok(()), |event| event.retire())
    }

    pub(crate) fn fence_owner_exit_downs(&mut self, receipt: &dreamvm_port::PortOwnerExitReceipt) {
        self.storage[0]
            .downs
            .as_mut()
            .expect("original retained DOWN seats")
            .fence_owner_exit(receipt);
    }

    pub(crate) fn publish_link_notifications(
        &mut self,
        kernel: &mut ProcessKernel,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<()> {
        let mut first = None;
        let source = &mut self.storage[0];
        for link in source.links.drain(..) {
            retain_first_panic(kernel.commit_selected_natural_port_exit(link), &mut first);
        }
        if let Some(downs) = source.downs.as_mut() {
            table.restore_trace_monitor_down_suffix(downs);
        }
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn publish_notifications(
        &mut self,
        kernel: &mut ProcessKernel,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<()> {
        let mut first = self.publish_link_notifications(kernel, table).err();
        let source = &mut self.storage[0];
        if let Some((output, arrival)) = source.output_delivery.take() {
            if let Some(arrival) = arrival {
                retain_first_panic(
                    kernel
                        .with_resident_owner(|owner| {
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                owner, arrival,
                            )
                        })
                        .map(|_| ()),
                    &mut first,
                );
            }
            retain_first_panic(output.retire(), &mut first);
        }
        if let Some(delivery) = source.connected_delivery.take() {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| delivery.commit(table))),
                &mut first,
            );
        }
        if let Some(delivery) = source.closed_delivery.take() {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| delivery.commit(table))),
                &mut first,
            );
        }
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn is_builtin(&self) -> bool {
        self.storage[0].close_sources.is_none()
            && self.storage[0].control_schedule.is_none()
            && self.storage[0]
                .event
                .as_ref()
                .is_none_or(|event| !event.needs_postlease())
            && self.storage[0]
                .unregister_event
                .as_ref()
                .is_none_or(|event| !event.needs_postlease())
            && self.storage[0]
                .connect_receive
                .as_ref()
                .is_none_or(|event| !event.needs_postlease())
            && self.storage[0]
                .send_closed
                .as_ref()
                .is_none_or(|event| !event.needs_postlease())
    }

    pub(crate) fn publish_builtin(
        &mut self,
        kernel: &mut ProcessKernel,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<()> {
        assert!(
            self.is_builtin(),
            "custom callbacks retain their original Home head"
        );
        let mut first = None;
        if let Some(event) = self.storage[0].event.take() {
            retain_first_panic(
                kernel.with_resident_owner(|owner| {
                    publish_selected_relationship_trace(owner, Some(table), event)
                }),
                &mut first,
            );
        }
        retain_first_panic(self.finish_name_unregister(), &mut first);
        for event in [
            self.storage[0].unregister_event.take(),
            self.storage[0].connect_receive.take(),
            self.storage[0].send_closed.take(),
        ]
        .into_iter()
        .flatten()
        {
            retain_first_panic(
                kernel.with_resident_owner(|owner| {
                    publish_selected_relationship_trace(owner, Some(table), event)
                }),
                &mut first,
            );
        }
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn commit_retirement(
        &mut self,
        sessions: &mut dreamvm_trace::registry::SessionMap,
        domain: &dreamvm_term::VmIdentityDomain,
    ) {
        sessions.commit_selected_port_trace_retirement(
            self.storage[0]
                .retirement
                .as_mut()
                .expect("original close retirement"),
            domain,
        );
    }

    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let cleanup_incident = self.finish_name_unregister().err();
        self.finish_close_callbacks();
        let stop_incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match self.storage[0].close_sources.as_ref() {
                Some(SelectedPortCloseSources::Exit(committed)) => committed.stop_classic_flush(),
                Some(SelectedPortCloseSources::Bang(closed, _)) => closed.stop_classic_flush(),
                Some(SelectedPortCloseSources::Natural(..)) | None => {}
            }
        }))
        .err();
        let close_incident = self.finish_close_sources().err();
        let mut first;
        let mut source = self.storage.pop().expect("one original close trace header");
        first = source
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
        if let Some(incident) = cleanup_incident {
            retain_first_panic(Err(incident), &mut first);
        }
        if let Some(incident) = stop_incident {
            retain_first_panic(Err(incident), &mut first);
        }
        if let Some(schedule) = source.control_schedule.take() {
            retain_first_panic(schedule.retire(), &mut first);
        }
        if let Some((delivery, arrival)) = source.output_delivery.take() {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(arrival))),
                &mut first,
            );
            retain_first_panic(delivery.retire(), &mut first);
        }
        if let Some(incident) = close_incident {
            retain_first_panic(Err(incident), &mut first);
        }
        if let Some(event) = source.event.take() {
            retain_first_panic(event.retire(), &mut first);
        }
        if let Some(event) = source.unregister_event.take() {
            retain_first_panic(event.retire(), &mut first);
        }
        if let Some(event) = source.connect_receive.take() {
            retain_first_panic(event.retire(), &mut first);
        }
        if let Some(routes) = source.connect_receive_routes.take() {
            retain_first_panic(routes.retire(), &mut first);
        }
        if let Some(event) = source.send_closed.take() {
            retain_first_panic(event.retire(), &mut first);
        }
        if let Some(control) = source.control_send.take() {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(control))),
                &mut first,
            );
        }
        if let Some(routes) = source.send_routes.take() {
            retain_first_panic(routes.retire(), &mut first);
        }
        if let Some(routes) = source.routes.take() {
            retain_first_panic(routes.retire(), &mut first);
        }
        if let Some(retirement) = source.retirement.take() {
            retain_first_panic(retirement.retire(), &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source.unregister))),
            &mut first,
        );
        for link in source.links {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(link))),
                &mut first,
            );
        }
        if let Some(downs) = source.downs {
            retain_first_panic(downs.retire(), &mut first);
        }
        if let Some(delivery) = source.connected_delivery {
            retain_first_panic(delivery.retire(), &mut first);
        }
        if let Some(delivery) = source.closed_delivery {
            retain_first_panic(delivery.retire(), &mut first);
        }
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source.connect))),
            &mut first,
        );
        if let Some(completion) = source.completion {
            match completion {
                SelectedPortCloseTraceCompletion::Caller(destination, completion) => {
                    retain_first_panic(completion.retire(), &mut first);
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop(destination)
                        })),
                        &mut first,
                    );
                }
                SelectedPortCloseTraceCompletion::NameCaller(destination, completion) => {
                    retain_first_panic(completion.retire(), &mut first);
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop(destination)
                        })),
                        &mut first,
                    );
                }
                SelectedPortCloseTraceCompletion::Driver { incident, receipt } => {
                    if let Some(incident) = incident {
                        if first.is_none() {
                            first = Some(incident);
                        } else {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receipt))),
                        &mut first,
                    );
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// Sole owner of process lifecycle, resident execution, and host ingress for
/// one scheduler.
pub(crate) struct PendingSelectedHostRelationship(
    pub(crate) Option<HostOp>,
    #[cfg(feature = "beam")] pub(crate) Option<PreparedSelectedPortCloseTrace>,
    #[cfg(feature = "beam")] pub(crate) Vec<PendingSelectedRootlessTrace>,
);

#[cfg(not(feature = "beam"))]
pub(crate) enum SelectedNativeHostLinkOutcome {
    Linked,
    Missing,
    Contained,
}

impl PendingSelectedHostRelationship {
    pub(crate) fn from_operation(operation: Option<HostOp>) -> Self {
        Self(
            operation,
            #[cfg(feature = "beam")]
            None,
            #[cfg(feature = "beam")]
            Vec::new(),
        )
    }

    pub(crate) fn take(mut self) -> HostOp {
        self.0
            .take()
            .expect("one retained host relationship is consumed once")
    }
}

impl Drop for PendingSelectedHostRelationship {
    fn drop(&mut self) {
        #[cfg(feature = "beam")]
        if let Some(trace) = self.1.take()
            && let Err(incident) = trace.retire()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        #[cfg(feature = "beam")]
        for birth in self.2.drain(..) {
            if let Err(incident) = birth.retire() {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        let Some(op) = self.0.take() else { return };
        match op {
            HostOp::Resident { op, .. } => op.reject_process_gone(),
            HostOp::OffVmSendSource { source, .. } => {
                if let Some(incident) = source.retire_with_incident() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            HostOp::RequestInProcess { request, .. } => {
                request.reject(dreamvm_messaging::ProcessCallError::Closed)
            }
            HostOp::Monitor { ack: Some(ack), .. }
            | HostOp::Demonitor { ack: Some(ack), .. }
            | HostOp::Link { ack: Some(ack), .. }
            | HostOp::Unlink { ack: Some(ack), .. } => {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            HostOp::Monitor { ack: None, .. }
            | HostOp::Demonitor { ack: None, .. }
            | HostOp::Link { ack: None, .. }
            | HostOp::Unlink { ack: None, .. }
            | HostOp::CommitMonitor { .. }
            | HostOp::CommitLink { .. } => {}
            #[cfg(feature = "beam")]
            HostOp::ClassicDriverFailed { .. } => {}
            #[cfg(feature = "beam")]
            HostOp::SelectedPortHome(request) => {
                if let Err(incident) = request.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            #[cfg(feature = "beam")]
            HostOp::SelectedPortName(request) => {
                if let Err(incident) = request.retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            #[cfg(feature = "beam")]
            HostOp::SelectedPortTraceMutation(frame) => {
                if let Err(incident) = frame.into_request().retire() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            #[cfg(feature = "beam")]
            HostOp::SelectedPortTraceFrame(frame) => {
                if let Err(incident) = frame.retire(false) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            _ => unreachable!("a retained host relationship has one classified variant"),
        }
    }
}

/// A real vacant original Home head, borrowed across birth publication.
#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedPortBirthHead<'head> {
    head: &'head mut Option<PendingSelectedHostRelationship>,
    source: Vec<PendingSelectedRootlessTrace>,
}

#[cfg(feature = "beam")]
impl<'head> PreparedSelectedPortBirthHead<'head> {
    pub(crate) fn prepare(
        head: Option<&'head mut Option<PendingSelectedHostRelationship>>,
    ) -> Result<Self, ()> {
        let head = head.ok_or(())?;
        if head.is_some() {
            return Err(());
        }
        let mut source = Vec::new();
        source.try_reserve_exact(1).map_err(|_| ())?;
        Ok(Self { head, source })
    }

    pub(crate) fn publish(mut self, source: PendingSelectedRootlessTrace) {
        // The exclusive head loan spans admission, Live publication and transfer.
        self.source.push(source);
        *self.head = Some(PendingSelectedHostRelationship(None, None, self.source));
    }
}
