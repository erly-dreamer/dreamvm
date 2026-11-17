//! Off-VM call, send and eval custody for selected host publications.

use crate::process_kernel::*;

pub(crate) fn owned_build_hard_atom_cap(
    preparation: &Option<
        dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure<
            core::convert::Infallible,
            dreamvm_atom_table::AtomTableError,
        >,
    >,
) -> bool {
    use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as Preparation;
    use dreamvm_term::OwnedTermImportBatchPreparationRejection as Import;
    use dreamvm_term::OwnedTermTermBuildPreparationRejection as Build;
    use dreamvm_term::TermBuildPlanPreparationRejection as Plan;
    matches!(
        preparation,
        Some(Preparation::Build(
            Build::OwnedTerm(Import::AtomResolution(
                dreamvm_atom_table::AtomTableError::CapExceeded { .. }
                    | dreamvm_atom_table::AtomTableError::ProcessCapacityExceeded { .. }
            )) | Build::Plan(Plan::AtomResolution(
                dreamvm_atom_table::AtomTableError::CapExceeded { .. }
                    | dreamvm_atom_table::AtomTableError::ProcessCapacityExceeded { .. }
            ))
        ))
    )
}

/// One selected off-VM call retained at the HostOp FIFO cutoff.
///
/// The semantic source is `Send` and crosses only the ingress channel. Its
/// thread-bound build plan is minted here, under scheduler ownership, and is
/// consumed into one canonical immutable owner before route publication.
pub(crate) struct PendingSelectedOffVmCall {
    alias: DreamRef,
    from: DreamPid,
    dest: PendingSelectedOffVmCallDestination,
    state: PendingSelectedOffVmCallState,
}

pub(crate) enum PendingSelectedOffVmCallDestination {
    Call(SendDest),
    Materialize,
}

/// Immediate continuation applies only to the finite successful preparation phases.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectedOffVmCallDrive {
    Idle,
    Attempted,
    PhaseAdvanced,
}

#[allow(
    clippy::large_enum_variant,
    reason = "off-VM call refusal retains the exact source and build plan without allocating a new holder"
)]
pub(crate) enum PendingSelectedOffVmCallState {
    Semantic(OffVmCallSource),
    Build {
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    },
    Owned(OwnedTerm),
}

/// One selected fire-and-forget send retained at the HostOp FIFO cutoff.
///
/// Each state transition consumes its predecessor. Allocation pressure
/// restores the exact current state, so semantic encoding, owner construction,
/// and destination publication are each performed at most once.
pub(crate) struct PendingSelectedOffVmSend {
    pub(crate) from: DreamPid,
    pub(crate) purpose: PendingSelectedHostPublicationPurpose,
    pub(crate) state: PendingSelectedOffVmSendState,
}

pub(crate) enum PendingSelectedHostPublicationPurpose {
    #[cfg(feature = "beam")]
    Send { dest: SendDest },
    #[cfg(not(feature = "beam"))]
    NativeSend {
        generation: Option<DirectoryGeneration>,
        dest: SendDest,
        purpose: RustHostEffectPurpose,
    },
    Exit {
        to: DreamPid,
        generation: DirectoryGeneration,
        ack: Option<ProcessEffectAck>,
    },
    NativeExit {
        generation: DirectoryGeneration,
        disposition: SelectedNativeExitDisposition,
        startup: Option<PendingSelectedNativeStartup>,
    },
    NativeTimer {
        generation: DirectoryGeneration,
        timer_ref: DreamRef,
        destination: dreamvm_timer::SelectedTimerDestination,
        deadline: u64,
        kind: dreamvm_timer::DeliveryKind,
        deferred: bool,
        ack: Option<ProcessEffectAck>,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum SelectedNativeExitDisposition {
    Normal,
    Kill,
    SystemLimit,
    Owned,
}

pub(crate) struct PendingSelectedNativeStartup {
    pub(crate) kind: Option<crate::spawn_child::ChildExecutionKind>,
    pub(crate) ticket: Arc<crate::spawn_child::StartupCloseTicket>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the FIFO send head moves its original build state across retry without another allocation"
)]
pub(crate) enum PendingSelectedOffVmSendState {
    Semantic(SelectedHostSendSource),
    Build {
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
        retirement_incident: bool,
        wrap_native_timer: bool,
    },
    NativeTimerWrap(OwnedTerm),
    Owned(OwnedTerm),
}

/// One selected off-VM eval retained at the HostOp FIFO cutoff while its
/// destination-neutral argument recipes become canonical owners.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedOffVmEval {
    alias: DreamRef,
    module: erly_symbols::Atom,
    function: erly_symbols::Atom,
    remaining: Vec<dreamvm_nif::EncodeSource>,
    current: Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>,
    arguments: Vec<OwnedTerm>,
    undef_stacktrace: Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>,
}

/// One fully built selected eval request ready for private-child admission.
#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedOffVmEval {
    pub(crate) alias: DreamRef,
    pub(crate) module: erly_symbols::Atom,
    pub(crate) function: erly_symbols::Atom,
    pub(crate) arguments: Vec<OwnedTerm>,
    pub(crate) undef_stacktrace: Option<OwnedTerm>,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedClockOffsetNotifications<OwnerLocal> {
    pub(crate) generation: u64,
    pub(crate) deliveries: Vec<dreamvm_process::PreparedTimeOffsetDelivery<OwnerLocal>>,
}

// Snapshot only canonical locator identities. Offset construction and every
// destination admission happen after the cohort loan has been released.
#[cfg(feature = "beam")]
pub(crate) fn prepare_clock_offset_notifications<O: dreamvm_process::ResidentOwner>(
    owner: &mut O,
    vm: &dreamvm_bif_erlang::vm_registries::VmRegistries,
    offset: Option<dreamvm_timer::OffsetChange>,
) -> Result<PreparedClockOffsetNotifications<O::PreparedOwnerLocalArrival>, ()> {
    let (generation, locators) = {
        let cohort = vm.clock_monitors.lock();
        let mut locators = Vec::new();
        let count = if offset.is_some() {
            cohort.entries().len()
        } else {
            0
        };
        locators.try_reserve_exact(count).map_err(|_| ())?;
        locators.extend(
            cohort
                .entries()
                .iter()
                .take(count)
                .map(|entry| (entry.observer.clone(), entry.reference.clone())),
        );
        (cohort.generation(), locators)
    };
    let mut deliveries = Vec::new();
    deliveries
        .try_reserve_exact(locators.len())
        .map_err(|_| ())?;
    if locators.is_empty() {
        return Ok(PreparedClockOffsetNotifications {
            generation,
            deliveries,
        });
    }
    let offset = offset
        .expect("a notification cohort has an original offset change")
        .current_ns;
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let value = builder.signed_integer(offset)?;
        builder.select_result(value)
    })
    .map_err(|_| ())?;
    let (source, incident) = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
        owner.state().term_domain_lease(),
        Vec::new(),
        plan,
        |atom: erly_symbols::Atom| owner.state().atom_table().intern(atom.as_str()),
    ) {
        Ok(built) => built,
        Err(failure) => {
            if let Some(incident) = retire_selected_send_values(failure) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(());
        }
    };
    if incident {
        tracing::error!(target: "dreamvm_sched::clock", "offset construction contained source retirement panic");
    }
    let result = (|| {
        for (observer, reference) in locators {
            let Some(route) = owner.state().prepare_resident_delivery_route(&observer)? else {
                continue;
            };
            let mut roots =
                dreamvm_term::OwnedTermCohort::reserve_exact_storage(1).map_err(|_| ())?;
            roots.push(source.clone());
            let roots = dreamvm_term::OwnedTermCohort::from_preallocated(roots).map_err(|_| ())?;
            let recipe = match dreamvm_process::ResidentSignalPublicationRecipe::time_offset_change(
                reference, roots,
            ) {
                Ok(recipe) => recipe,
                Err(rejection) => {
                    if let Some(incident) = retire_selected_send_values((route, rejection)) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(());
                }
            };
            match dreamvm_process::prepare_time_offset_delivery(owner, route, recipe) {
                Ok(delivery) => deliveries.push(delivery),
                Err(rejected) => {
                    if let Some(incident) = retire_selected_send_values(rejected) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(());
                }
            }
        }
        Ok(())
    })();
    if let Some(incident) = retire_selected_send_values(source) {
        crate::host_attachment::retire_panic_contained(incident);
    }
    if result.is_err() {
        if let Some(incident) = retire_selected_send_values(deliveries) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        return Err(());
    }
    Ok(PreparedClockOffsetNotifications {
        generation,
        deliveries,
    })
}

#[cfg(feature = "beam")]
pub(crate) fn off_vm_monitor_target_to_send_dest(target: &OffVmRemoteChannelTarget) -> SendDest {
    match target {
        OffVmRemoteChannelTarget::Pid(pid) => SendDest::RemotePid(pid.clone()),
        OffVmRemoteChannelTarget::Name { node, name } => SendDest::RemoteName {
            node: erly_symbols::NodeName::parse(node.as_str())
                .expect("a validated wire monitor node remains a node name"),
            name: name.clone(),
        },
    }
}

impl ProcessKernel {
    /// Build the local off-VM handle used for sends and native gen calls.
    ///
    /// # Panics
    ///
    /// Panics if [`dreamvm_term::VmIdentityDomain::mint_pid`] rejects the
    /// freshly generated `(id, serial)` pair.
    /// [`dreamvm_process::PidGenerator::next`] only
    /// ever issues an `id` within the 28-bit range `mint_pid`'s numeric
    /// check enforces, so in practice this can only fire via
    /// `mint_pid`'s other failure mode: the identity domain's distribution
    /// lifecycle has already reached `Terminal` (this VM's distributed
    /// identity retired, e.g. after `net_kernel:stop/0`). Calling
    /// `eval_handle` on a process kernel whose node has already gone through
    /// that transition is reachable from ordinary shutdown-time use of this
    /// public API, not only from an internal wiring bug.
    #[must_use]
    pub fn eval_handle(&self) -> EvalHandle {
        self.try_eval_handle()
            .expect("eval_handle requires a live VM identity")
    }

    /// Try to build an off-VM handle while the VM identity remains live.
    #[must_use]
    pub fn try_eval_handle(&self) -> Option<EvalHandle> {
        let caller_number = self.state().arc_pid_gen().next();
        let caller = self
            .state()
            .identity_domain()
            .mint_pid(caller_number.id, caller_number.serial)
            .ok()?;
        self.external_ingress_active.store(true, Ordering::Relaxed);
        Some(EvalHandle::with_live_node(
            self.host_op_bounded_sender(),
            self.host_op_sender(),
            Arc::clone(&self.eval_pending),
            self.live_node.clone(),
            caller,
            Arc::clone(&self.external_ingress_notify),
            self.reply_scope.clone(),
        ))
    }

    /// Native-only builds have no transient BEAM eval runners.
    #[doc(hidden)]
    #[must_use]
    pub fn off_vm_eval_runner_count(&self) -> usize {
        0
    }

    /// Number of off-VM reply senders waiting for the process kernel to accept
    /// their call operation.
    #[doc(hidden)]
    #[must_use]
    pub fn off_vm_eval_pending_count(&self) -> usize {
        self.eval_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Remove the reply route deposited for an admitted eval or call.
    pub(crate) fn take_pending_eval(
        &self,
        alias: &DreamRef,
    ) -> Option<dreamvm_process::CompletionSender> {
        self.eval_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(alias)
    }

    /// Whether a deposited off-VM reply route remains live.
    fn has_pending_eval(&self, alias: &DreamRef) -> bool {
        self.eval_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(alias)
    }

    /// Restore the exact reply route after a prepublication rejection.
    pub(crate) fn restore_pending_eval(
        &self,
        alias: DreamRef,
        sender: dreamvm_process::CompletionSender,
    ) {
        let replaced = self
            .eval_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(alias, sender);
        assert!(
            replaced.is_none(),
            "one off-VM alias retains exactly one reply route"
        );
    }

    /// Retain one selected eval at the HostOp FIFO cutoff before any argument
    /// recipe becomes destination-owned state.
    #[cfg(feature = "beam")]
    pub(crate) fn accept_selected_off_vm_eval(
        &mut self,
        alias: DreamRef,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        mut arguments: Vec<dreamvm_nif::EncodeSource>,
    ) {
        if alias.local_parts(self.state().identity_domain()).is_none()
            || self.pending_selected_off_vm_eval.is_some()
        {
            if let Some(sender) = self.take_pending_eval(&alias) {
                sender.complete_eval(dreamvm_process::SelectedEvalCompletion::SystemLimit);
            }
            drop(arguments);
            return;
        }
        let mut built = Vec::new();
        if built.try_reserve_exact(arguments.len()).is_err() {
            if let Some(sender) = self.take_pending_eval(&alias) {
                sender.complete_eval(dreamvm_process::SelectedEvalCompletion::SystemLimit);
            }
            drop(arguments);
            return;
        }
        arguments.reverse();
        self.pending_selected_off_vm_eval = Some(PendingSelectedOffVmEval {
            alias,
            module,
            function,
            remaining: arguments,
            current: None,
            arguments: built,
            undef_stacktrace: None,
        });
    }

    /// Advance one selected eval argument build while retaining exact recipe
    /// and owner sources on every recoverable terminal.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_selected_off_vm_eval(&mut self) -> Option<PreparedSelectedOffVmEval> {
        self.pending_selected_off_vm_eval.as_ref()?;
        self.drive_pending_selected_off_vm_eval()
    }

    // Keep the large owned phase transport out of the empty service probe.
    #[cfg(feature = "beam")]
    #[inline(never)]
    fn drive_pending_selected_off_vm_eval(&mut self) -> Option<PreparedSelectedOffVmEval> {
        let mut pending = self.pending_selected_off_vm_eval.take()?;
        if !self.has_pending_eval(&pending.alias) {
            drop(pending);
            return None;
        }
        if let Some((owned, plan)) = pending.undef_stacktrace.take() {
            match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_with_scratch(
                &mut self.scratch_build_heap,
                self.state.term_domain_lease(),
                owned,
                plan,
                |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
            )
            .map_err(|failure| failure.outcome)
            {
                Ok((stacktrace, retirement_incident)) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::off_vm_eval",
                            "selected eval undef retirement contained a panic"
                        );
                    }
                    return Some(PreparedSelectedOffVmEval {
                        alias: pending.alias,
                        module: pending.module,
                        function: pending.function,
                        arguments: pending.arguments,
                        undef_stacktrace: Some(stacktrace),
                    });
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    pending.undef_stacktrace = Some((owned, plan));
                    self.pending_selected_off_vm_eval = Some(pending);
                    return None;
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                }) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::off_vm_eval",
                            "selected eval undef publication contained a panic"
                        );
                    }
                    if let Some(sender) = self.take_pending_eval(&pending.alias) {
                        sender.complete_eval(dreamvm_process::SelectedEvalCompletion::SystemLimit);
                    }
                    drop(pending);
                    return None;
                }
            }
        }
        if pending.current.is_none() {
            let Some(source) = pending.remaining.pop() else {
                return Some(PreparedSelectedOffVmEval {
                    alias: pending.alias,
                    module: pending.module,
                    function: pending.function,
                    arguments: pending.arguments,
                    undef_stacktrace: None,
                });
            };
            let recipe = match source.seal_in(self.state().identity_domain()) {
                Ok(recipe) => recipe,
                Err(failure) => {
                    let (source, formed_roles) = failure.into_parts();
                    drop((source, formed_roles));
                    if let Some(sender) = self.take_pending_eval(&pending.alias) {
                        sender.complete_eval(dreamvm_process::SelectedEvalCompletion::SystemLimit);
                    }
                    drop(pending);
                    return None;
                }
            };
            pending.current = Some(recipe.into_parts());
        }
        let (mut owned, plan) = pending
            .current
            .take()
            .expect("one selected eval argument build is current");
        if plan.can_forward_single_fragment_role(self.state.term_domain_lease(), &owned) {
            let argument = owned.pop().expect("one qualified immutable argument role");
            // The preadmitted argument vector now owns the original Fragment.
            // Only owner-free plan storage and the empty role vector retire.
            pending.arguments.push(argument);
            drop((owned, plan));
            self.pending_selected_off_vm_eval = Some(pending);
            return None;
        }
        match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_with_scratch(
            &mut self.scratch_build_heap,
            self.state.term_domain_lease(),
            owned,
            plan,
            |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
        )
        .map_err(|failure| failure.outcome)
        {
            Ok((argument, retirement_incident)) => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::off_vm_eval",
                        "selected eval argument retirement contained a panic"
                    );
                }
                pending.arguments.push(argument);
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                pending.current = Some((owned, plan));
            }
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                retirement_incident,
            }) => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::off_vm_eval",
                        "selected eval argument publication contained a panic"
                    );
                }
                if let Some(sender) = self.take_pending_eval(&pending.alias) {
                    sender.complete_eval(dreamvm_process::SelectedEvalCompletion::SystemLimit);
                }
                drop(pending);
                return None;
            }
        }
        self.pending_selected_off_vm_eval = Some(pending);
        None
    }

    /// Restore one fully built eval after private-child admission pressure.
    #[cfg(feature = "beam")]
    pub(crate) fn restore_selected_off_vm_eval(&mut self, request: PreparedSelectedOffVmEval) {
        assert!(
            self.pending_selected_off_vm_eval.is_none(),
            "one selected eval owns the HostOp FIFO cutoff"
        );
        assert!(
            request.undef_stacktrace.is_none(),
            "an absent-target terminal does not retry child admission"
        );
        self.pending_selected_off_vm_eval = Some(PendingSelectedOffVmEval {
            alias: request.alias,
            module: request.module,
            function: request.function,
            remaining: Vec::new(),
            current: None,
            arguments: request.arguments,
            undef_stacktrace: None,
        });
    }

    /// Restore an absent-target stacktrace build with its exact shared roles.
    #[cfg(feature = "beam")]
    pub(crate) fn restore_selected_off_vm_eval_undef(
        &mut self,
        request: PreparedSelectedOffVmEval,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) {
        assert!(
            self.pending_selected_off_vm_eval.is_none(),
            "one selected eval owns the HostOp FIFO cutoff"
        );
        assert!(request.undef_stacktrace.is_none());
        self.pending_selected_off_vm_eval = Some(PendingSelectedOffVmEval {
            alias: request.alias,
            module: request.module,
            function: request.function,
            remaining: Vec::new(),
            current: None,
            arguments: request.arguments,
            undef_stacktrace: Some((owned, plan)),
        });
    }

    /// Whether a selected eval currently owns the HostOp FIFO cutoff.
    #[cfg(feature = "beam")]
    pub(crate) fn selected_off_vm_eval_pending(&self) -> bool {
        self.pending_selected_off_vm_eval.is_some()
    }

    /// Retain one selected fire-and-forget send at the HostOp FIFO cutoff.
    #[cfg(feature = "beam")]
    pub(crate) fn accept_selected_off_vm_send(
        &mut self,
        from: DreamPid,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) {
        if from.local_parts(self.state().identity_domain()).is_none()
            || self.selected_host_op_cutoff_active()
        {
            if let Some(incident) = source.retire_with_incident() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        }
        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
            from,
            purpose: PendingSelectedHostPublicationPurpose::Send { dest },
            state: PendingSelectedOffVmSendState::Semantic(source),
        });
    }

    /// Retain a native-only selected send at the same FIFO cutoff as timers.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn accept_selected_off_vm_send(
        &mut self,
        from: DreamPid,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) {
        self.accept_selected_native_host_send(from, None, dest, source);
    }

    /// Advance one bounded selected fire-and-forget send state transition.
    pub(crate) fn drive_selected_off_vm_send(&mut self) -> bool {
        if self.pending_selected_off_vm_send.is_none() {
            return false;
        }
        self.drive_pending_selected_off_vm_send()
    }

    // Keep the large owned phase transport out of the empty service probe.
    #[inline(never)]
    fn drive_pending_selected_off_vm_send(&mut self) -> bool {
        loop {
            let Some(mut pending) = self.pending_selected_off_vm_send.take() else {
                return false;
            };
            #[cfg(not(feature = "beam"))]
            let stale_native_send = match &pending.purpose {
                PendingSelectedHostPublicationPurpose::NativeSend {
                    generation,
                    purpose,
                    ..
                } => match purpose {
                    RustHostEffectPurpose::Live => generation.is_some_and(|generation| {
                        self.state()
                            .pid_directory_handle()
                            .directory_generation(&pending.from)
                            != Some(generation)
                            || !self.contains_resident(&pending.from)
                            || self
                                .host_attachments
                                .selected_native_effect_identity(&pending.from)
                                .map(|(active, _)| active)
                                != Some(generation)
                    }),
                    RustHostEffectPurpose::TerminalCallback => {
                        !generation.is_some_and(|generation| {
                            self.hosted_callback_close_matches(&pending.from, generation)
                        })
                    }
                },
                _ => false,
            };
            #[cfg(not(feature = "beam"))]
            if stale_native_send {
                let incident = match pending.state {
                    PendingSelectedOffVmSendState::Semantic(source) => {
                        source.retire_with_incident()
                    }
                    PendingSelectedOffVmSendState::Build { owned, plan, .. } => {
                        retire_selected_send_values((owned, plan))
                    }
                    PendingSelectedOffVmSendState::Owned(message)
                    | PendingSelectedOffVmSendState::NativeTimerWrap(message) => {
                        retire_selected_send_values(message)
                    }
                };
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return true;
            }
            let phase = std::mem::discriminant(&pending.state);
            pending.state = match pending.state {
                PendingSelectedOffVmSendState::Semantic(mut source) => {
                    match source.prepare_in(self.state().identity_domain()) {
                        dreamvm_node_substrate::SelectedHostSendPreparation::Owned { message } => {
                            if let Some(incident) = source.retire_with_incident() {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            if matches!(
                                &pending.purpose,
                                PendingSelectedHostPublicationPurpose::NativeTimer {
                                    kind: dreamvm_timer::DeliveryKind::Wrapped,
                                    ..
                                }
                            ) {
                                PendingSelectedOffVmSendState::NativeTimerWrap(message)
                            } else {
                                PendingSelectedOffVmSendState::Owned(message)
                            }
                        }
                        dreamvm_node_substrate::SelectedHostSendPreparation::Ready {
                            owned,
                            plan,
                            retirement_incident,
                        } => {
                            if let Some(incident) = source.retire_with_incident() {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            PendingSelectedOffVmSendState::Build {
                                owned,
                                plan,
                                retirement_incident,
                                wrap_native_timer: matches!(
                                    &pending.purpose,
                                    PendingSelectedHostPublicationPurpose::NativeTimer {
                                        kind: dreamvm_timer::DeliveryKind::Wrapped,
                                        ..
                                    }
                                ),
                            }
                        }
                        dreamvm_node_substrate::SelectedHostSendPreparation::Retry => {
                            PendingSelectedOffVmSendState::Semantic(source)
                        }
                        dreamvm_node_substrate::SelectedHostSendPreparation::Fatal { incident } => {
                            if let Some(incident) = incident {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            if let Some(incident) = source.retire_with_incident() {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            self.complete_selected_host_publication_failure(
                                pending.from,
                                pending.purpose,
                                ProcessEffectError::EncodingUnavailable,
                            );
                            return true;
                        }
                    }
                }
                PendingSelectedOffVmSendState::Build {
                    owned,
                    plan,
                    retirement_incident,
                    wrap_native_timer,
                } => match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_with_scratch(
                    &mut self.scratch_build_heap,
                    self.state.term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
                )
                .map_err(|failure| failure.outcome)
                {
                    Ok((message, build_retirement_incident)) => {
                        if retirement_incident || build_retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::off_vm_send",
                                "selected send source retirement contained a panic"
                            );
                        }
                        if wrap_native_timer {
                            PendingSelectedOffVmSendState::NativeTimerWrap(message)
                        } else {
                            PendingSelectedOffVmSendState::Owned(message)
                        }
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => PendingSelectedOffVmSendState::Build {
                        owned,
                        plan,
                        retirement_incident,
                        wrap_native_timer,
                    },
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident: build_retirement_incident,
                    }) => {
                        if retirement_incident || build_retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::off_vm_send",
                                "selected send owner construction contained a panic"
                            );
                        }
                        self.complete_selected_host_publication_failure(
                            pending.from,
                            pending.purpose,
                            ProcessEffectError::EncodingUnavailable,
                        );
                        return true;
                    }
                },
                PendingSelectedOffVmSendState::NativeTimerWrap(message) => {
                    let PendingSelectedHostPublicationPurpose::NativeTimer { timer_ref, .. } =
                        &pending.purpose
                    else {
                        unreachable!("only a wrapped native timer retains its application payload")
                    };
                    // The first build has released its lease. Seal the enclosing
                    // result separately and retain the exact payload on refusal.
                    match dreamvm_nif::EncodeRecipe::try_from_owned((
                        erly_symbols::Atom::known("timeout"),
                        timer_ref,
                        message,
                    )) {
                        Ok(recipe) => {
                            let (owned, plan) = recipe.into_parts();
                            PendingSelectedOffVmSendState::Build {
                                owned,
                                plan,
                                retirement_incident: false,
                                wrap_native_timer: false,
                            }
                        }
                        Err(failure) => {
                            let dreamvm_nif::EncodeFailure {
                                source: (_, _, message),
                                owned_roles,
                                rejection,
                            } = failure;
                            for role in owned_roles {
                                if let Some(incident) = retire_selected_send_values(role) {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                            }
                            if matches!(
                                rejection,
                                dreamvm_nif::EncodeRejection::Storage
                                    | dreamvm_nif::EncodeRejection::Plan(
                                        RegionSetTermBuildRejection::Allocation
                                            | RegionSetTermBuildRejection::Capacity
                                    )
                            ) {
                                PendingSelectedOffVmSendState::NativeTimerWrap(message)
                            } else {
                                if let Some(incident) = retire_selected_send_values(message) {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                self.complete_selected_host_publication_failure(
                                    pending.from,
                                    pending.purpose,
                                    ProcessEffectError::EncodingUnavailable,
                                );
                                return true;
                            }
                        }
                    }
                }
                PendingSelectedOffVmSendState::Owned(message) => {
                    return match pending.purpose {
                        #[cfg(feature = "beam")]
                        PendingSelectedHostPublicationPurpose::Send { dest } => {
                            self.settle_selected_off_vm_send(pending.from, dest, message)
                        }
                        #[cfg(not(feature = "beam"))]
                        PendingSelectedHostPublicationPurpose::NativeSend {
                            generation,
                            dest,
                            purpose,
                        } => {
                            let caller = pending.from.clone();
                            let progressed = self.settle_selected_native_host_send(
                                pending.from,
                                generation,
                                dest,
                                message,
                                purpose,
                            );
                            if self.pending_selected_off_vm_send.is_none() {
                                self.finish_process_request_send(&caller);
                            }
                            progressed
                        }
                        PendingSelectedHostPublicationPurpose::Exit {
                            to,
                            generation,
                            ack,
                        } => self.settle_selected_host_exit(
                            pending.from,
                            generation,
                            to,
                            message,
                            ack,
                        ),
                        PendingSelectedHostPublicationPurpose::NativeExit {
                            generation,
                            disposition,
                            startup,
                        } => self.settle_selected_native_exit(
                            pending.from,
                            generation,
                            disposition,
                            startup,
                            message,
                        ),
                        PendingSelectedHostPublicationPurpose::NativeTimer {
                            generation,
                            timer_ref,
                            destination,
                            deadline,
                            kind,
                            deferred,
                            ack,
                        } => self.settle_selected_native_timer(
                            pending.from,
                            generation,
                            timer_ref,
                            destination,
                            deadline,
                            kind,
                            deferred,
                            ack,
                            message,
                        ),
                    };
                }
            };
            let advanced = std::mem::discriminant(&pending.state) != phase;
            self.pending_selected_off_vm_send = Some(pending);
            if !advanced {
                return true;
            }
        }
    }

    /// Prepare an alias-directed message without erasing its receiver-side
    /// lifetime check. The immutable source stays with the caller on refusal.
    fn prepare_selected_off_vm_alias_message(
        &self,
        from: &DreamPid,
        alias: &DreamRef,
        message: &OwnedTerm,
    ) -> Result<Option<(DreamPid, dreamvm_process::PreparedResidentSignalDelivery)>, ()> {
        let Some(target) = self.state().resolve_alias(alias) else {
            return Ok(None);
        };
        let Some(route) = self.state().prepare_resident_delivery_route(&target)? else {
            return Ok(None);
        };
        let mut roots = Vec::new();
        roots.try_reserve_exact(1).map_err(|_| ())?;
        let recipe = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message.clone())
            .into_alias_signal_with_storage(
                alias.clone(),
                dreamvm_resources::SelectedMessageFrom::Process(from.clone()),
                false,
                roots,
            );
        match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => Ok(Some((target, delivery))),
            Err((route, recipe)) => {
                if let Some(incident) = retire_selected_send_values((route, recipe)) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                Err(())
            }
        }
    }

    #[cfg(feature = "beam")]
    fn settle_selected_off_vm_alias_send(
        &mut self,
        from: DreamPid,
        alias: DreamRef,
        message: OwnedTerm,
    ) -> bool {
        let retry = |this: &mut Self, from, alias, message| {
            this.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
                from,
                purpose: PendingSelectedHostPublicationPurpose::Send {
                    dest: SendDest::LocalAliasRef { alias_ref: alias },
                },
                state: PendingSelectedOffVmSendState::Owned(message),
            });
            true
        };
        match self.prepare_selected_off_vm_alias_message(&from, &alias, &message) {
            Ok(Some((_, delivery))) => {
                let committed = self.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                });
                if let Err(incident) = committed {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            Ok(None) => {
                let reservation = match self.state().reserve_selected_channel_alias(&alias) {
                    Ok(reservation) => reservation,
                    Err(()) => return retry(self, from, alias, message),
                };
                if let Some(sender) = reservation.and_then(|reservation| reservation.commit())
                    && let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            sender.send_owned(message.clone());
                        }))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            Err(()) => return retry(self, from, alias, message),
        }
        if let Some(incident) = retire_selected_send_values(message) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        true
    }

    /// Keep the request's destination alias distinct from its monitored reply
    /// alias. Admission refusal retains both identities at the HostOp cutoff.
    fn settle_selected_off_vm_alias_call(
        &mut self,
        reply_alias: DreamRef,
        from: DreamPid,
        destination_alias: DreamRef,
        message: OwnedTerm,
    ) -> bool {
        let retry = |this: &mut Self, reply_alias, from, destination_alias, message| {
            this.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
                alias: reply_alias,
                from,
                dest: PendingSelectedOffVmCallDestination::Call(SendDest::LocalAliasRef {
                    alias_ref: destination_alias,
                }),
                state: PendingSelectedOffVmCallState::Owned(message),
            });
            true
        };
        let (target, delivery) =
            match self.prepare_selected_off_vm_alias_message(&from, &destination_alias, &message) {
                Ok(Some(prepared)) => prepared,
                Ok(None) => {
                    self.fail_selected_off_vm_call(&reply_alias, "noproc");
                    if let Some(incident) = retire_selected_send_values(message) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return true;
                }
                Err(()) => return retry(self, reply_alias, from, destination_alias, message),
            };
        let Some(sender) = self.take_pending_eval(&reply_alias) else {
            if let Some(incident) = retire_selected_send_values((delivery, message)) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        };
        match self.state_mut().try_insert_monitored_channel_alias(
            reply_alias.clone(),
            target,
            sender,
        ) {
            Ok(()) => {}
            Err(dreamvm_process::SelectedMonitoredChannelAliasAdmissionFailure::Retry(sender)) => {
                self.restore_pending_eval(reply_alias.clone(), sender);
                if let Some(incident) = retire_selected_send_values(delivery) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return retry(self, reply_alias, from, destination_alias, message);
            }
            Err(dreamvm_process::SelectedMonitoredChannelAliasAdmissionFailure::NoProc(sender)) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        sender.server_down_owned(OwnedTerm::portable_atom(
                            erly_symbols::Atom::known("noproc"),
                        ));
                    }))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if let Some(incident) = retire_selected_send_values((delivery, message)) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return true;
            }
        }
        if let Err(incident) = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        }) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        if let Some(incident) = retire_selected_send_values(message) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        true
    }

    #[cfg(feature = "beam")]
    fn settle_selected_off_vm_send(
        &mut self,
        from: DreamPid,
        dest: SendDest,
        message: OwnedTerm,
    ) -> bool {
        match dest {
            SendDest::LocalPid(target) => {
                self.settle_selected_off_vm_local_send(from, target, message)
            }
            SendDest::LocalName(name) => {
                let target = self
                    .state()
                    .whereis_name(&AtomIndex::pack(name, 0, 0))
                    .and_then(|target| match target {
                        RegName::Pid(pid) => Some(pid),
                        RegName::Port(_) => None,
                    });
                match target {
                    Some(target) => self.settle_selected_off_vm_local_send(from, target, message),
                    None => true,
                }
            }
            SendDest::LocalAliasRef { alias_ref } => {
                self.settle_selected_off_vm_alias_send(from, alias_ref, message)
            }
            SendDest::RemotePid(target) => self.settle_selected_off_vm_remote_send(
                from,
                SendDest::RemotePid(target.clone()),
                DistSendTarget::Pid {
                    pid: target,
                    priority: false,
                },
                message,
            ),
            SendDest::RemoteName { node, name } => {
                let node_atom: erly_symbols::Atom = node
                    .as_str()
                    .parse()
                    .expect("a validated node name always fits in a BEAM atom");
                let wire_name = self.state().intern_atom_for_dist(&name);
                let wire_node = self.state().intern_atom_for_dist(&node_atom);
                self.settle_selected_off_vm_remote_send(
                    from,
                    SendDest::RemoteName { node, name },
                    DistSendTarget::RegName {
                        name: wire_name,
                        node: wire_node,
                        priority: false,
                    },
                    message,
                )
            }
            SendDest::AliasRef { alias_ref }
                if alias_ref
                    .local_parts(self.state().identity_domain())
                    .is_some() =>
            {
                self.settle_selected_off_vm_alias_send(from, alias_ref, message)
            }
            SendDest::AliasRef { alias_ref } => self.settle_selected_off_vm_remote_send(
                from,
                SendDest::AliasRef {
                    alias_ref: alias_ref.clone(),
                },
                DistSendTarget::AliasRef {
                    alias: alias_ref,
                    priority: false,
                },
                message,
            ),
        }
    }

    #[cfg(feature = "beam")]
    fn settle_selected_off_vm_local_send(
        &mut self,
        from: DreamPid,
        target: DreamPid,
        message: OwnedTerm,
    ) -> bool {
        if self
            .publish_selected_off_vm_local_message(&from, &target, &message)
            .is_err()
        {
            self.retry_selected_off_vm_local_send(from, target, message);
        } else if let Some(incident) = retire_selected_send_values(message) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        true
    }

    /// Calls and bare sends join the same accepted arrival frontier. Direct
    /// Inbox import here could let a call overtake older staged info or cast
    /// messages when their HostOps complete in one scheduler pass.
    #[cfg(feature = "beam")]
    fn publish_selected_off_vm_local_message(
        &mut self,
        from: &DreamPid,
        target: &DreamPid,
        message: &OwnedTerm,
    ) -> Result<bool, ()> {
        let Some(route) = self.state().prepare_resident_delivery_route(target)? else {
            return Ok(false);
        };
        let mut roles = Vec::new();
        roles.try_reserve_exact(1).map_err(|_| ())?;
        let staged = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message.clone())
            .into_local_message_with_storage(
                false,
                dreamvm_resources::SelectedMessageFrom::Process(from.clone()),
                roles,
            );
        let delivery = route
            .prepare_user_message_recover(staged)
            .map_err(|source| {
                if let Some(incident) = retire_selected_send_values(source) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            })?;
        match self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_message_delivery_with(owner, delivery, || {
                true
            })
        }) {
            Ok(Ok(true)) => Ok(true),
            Ok(Ok(false)) => Err(()),
            Ok(Err(delivery)) => {
                if let Some(incident) = retire_selected_send_values(delivery) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                Err(())
            }
            Err(incident) => {
                // Publication incidents cannot return an accepted source for
                // replay. The receiver's original owner contains the effect.
                crate::host_attachment::retire_panic_contained(incident);
                Ok(true)
            }
        }
    }

    #[cfg(feature = "beam")]
    fn retry_selected_off_vm_local_send(
        &mut self,
        from: DreamPid,
        target: DreamPid,
        message: OwnedTerm,
    ) {
        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
            from,
            purpose: PendingSelectedHostPublicationPurpose::Send {
                dest: SendDest::LocalPid(target),
            },
            state: PendingSelectedOffVmSendState::Owned(message),
        });
    }

    #[cfg(feature = "beam")]
    fn settle_selected_off_vm_remote_send(
        &mut self,
        from: DreamPid,
        dest: SendDest,
        target: DistSendTarget,
        message: OwnedTerm,
    ) -> bool {
        match self
            .state_mut()
            .prepare_owned_dist_send(target, from.clone())
        {
            Ok(admission) => {
                self.state_mut().commit_owned_dist_send(
                    admission,
                    ResidentOwnedSendPayload::from_owned_message(message),
                );
            }
            Err(()) => {
                self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
                    from,
                    purpose: PendingSelectedHostPublicationPurpose::Send { dest },
                    state: PendingSelectedOffVmSendState::Owned(message),
                });
            }
        }
        true
    }

    /// Retain one selected call at the HostOp FIFO cutoff.
    pub(crate) fn accept_selected_off_vm_call(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        dest: SendDest,
        source: OffVmCallSource,
    ) {
        self.accept_selected_off_vm_call_destination(
            alias,
            from,
            PendingSelectedOffVmCallDestination::Call(dest),
            source,
        );
    }

    pub(crate) fn accept_selected_off_vm_materialize(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        source: OffVmCallSource,
    ) {
        self.accept_selected_off_vm_call_destination(
            alias,
            from,
            PendingSelectedOffVmCallDestination::Materialize,
            source,
        );
    }

    fn accept_selected_off_vm_call_destination(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        dest: PendingSelectedOffVmCallDestination,
        source: OffVmCallSource,
    ) {
        if alias.local_parts(self.state().identity_domain()).is_none()
            || from.local_parts(self.state().identity_domain()).is_none()
            || self.pending_selected_off_vm_call.is_some()
        {
            self.fail_selected_off_vm_call(&alias, "system_limit");
            if let Some(incident) = retire_selected_send_values(source) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        }
        self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
            alias,
            from,
            dest,
            state: PendingSelectedOffVmCallState::Semantic(source),
        });
    }

    /// Advance one bounded selected off-VM call preparation or publication.
    pub(crate) fn drive_selected_off_vm_call(&mut self) -> SelectedOffVmCallDrive {
        if self.pending_selected_off_vm_call.is_none() {
            return SelectedOffVmCallDrive::Idle;
        }
        self.drive_pending_selected_off_vm_call()
    }

    // Keep the large owned phase transport out of the empty service probe.
    #[inline(never)]
    fn drive_pending_selected_off_vm_call(&mut self) -> SelectedOffVmCallDrive {
        let Some(mut pending) = self.pending_selected_off_vm_call.take() else {
            return SelectedOffVmCallDrive::Idle;
        };
        if !self.has_pending_eval(&pending.alias) {
            if let Some(incident) = retire_selected_send_values(pending) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return SelectedOffVmCallDrive::Attempted;
        }
        let mut phase_advanced = false;
        pending.state = match pending.state {
            PendingSelectedOffVmCallState::Semantic(source) => {
                match source.try_seal(self.state().identity_domain()) {
                    Ok((owned, plan)) => {
                        phase_advanced = true;
                        PendingSelectedOffVmCallState::Build { owned, plan }
                    }
                    Err(SelectedOffVmCallSealFailure::Retry(source)) => {
                        PendingSelectedOffVmCallState::Semantic(source)
                    }
                    Err(SelectedOffVmCallSealFailure::Fatal) => {
                        self.fail_selected_off_vm_call(&pending.alias, "system_limit");
                        return SelectedOffVmCallDrive::Attempted;
                    }
                }
            }
            PendingSelectedOffVmCallState::Build { owned, plan } => {
                let built = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_with_scratch(
                    &mut self.scratch_build_heap,
                    self.state.term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
                );
                let built = match built {
                    Ok(result) => Ok(result),
                    Err(failure) => {
                        let permanent = owned_build_hard_atom_cap(&failure.preparation);
                        if permanent {
                            if let Some(incident) = retire_selected_send_values(failure.outcome) {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            self.fail_selected_off_vm_call(&pending.alias, "system_limit");
                            return SelectedOffVmCallDrive::Attempted;
                        } else {
                            Err(failure.outcome)
                        }
                    }
                };
                match built {
                    Ok((message, retirement_incident)) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::off_vm_call",
                                "selected call source retirement contained a panic"
                            );
                        }
                        phase_advanced = true;
                        PendingSelectedOffVmCallState::Owned(message)
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => PendingSelectedOffVmCallState::Build { owned, plan },
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    }) => {
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::off_vm_call",
                                "selected call owner publication contained a panic"
                            );
                        }
                        self.fail_selected_off_vm_call(&pending.alias, "system_limit");
                        return SelectedOffVmCallDrive::Attempted;
                    }
                }
            }
            PendingSelectedOffVmCallState::Owned(message) => {
                let progressed = match pending.dest {
                    PendingSelectedOffVmCallDestination::Call(dest) => {
                        self.settle_selected_off_vm_call(pending.alias, pending.from, dest, message)
                    }
                    PendingSelectedOffVmCallDestination::Materialize => {
                        if let Some(sender) = self.take_pending_eval(&pending.alias) {
                            let incident =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    sender.send_owned(message)
                                }))
                                .err();
                            if let Some(incident) = incident {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                        } else if let Some(incident) = retire_selected_send_values(message) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        true
                    }
                };
                return if progressed {
                    SelectedOffVmCallDrive::Attempted
                } else {
                    SelectedOffVmCallDrive::Idle
                };
            }
        };
        self.pending_selected_off_vm_call = Some(pending);
        if phase_advanced {
            SelectedOffVmCallDrive::PhaseAdvanced
        } else {
            SelectedOffVmCallDrive::Attempted
        }
    }

    #[cfg(feature = "beam")]
    fn settle_selected_off_vm_call(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        dest: SendDest,
        message: OwnedTerm,
    ) -> bool {
        match dest {
            SendDest::LocalPid(target) => {
                self.settle_selected_off_vm_local_call(alias, from, target, message)
            }
            SendDest::LocalName(name) => {
                let target = self
                    .state()
                    .whereis_name(&AtomIndex::pack(name, 0, 0))
                    .and_then(|target| match target {
                        RegName::Pid(pid) => Some(pid),
                        RegName::Port(_) => None,
                    });
                match target {
                    Some(target) => {
                        self.settle_selected_off_vm_local_call(alias, from, target, message)
                    }
                    None => {
                        self.fail_selected_off_vm_call(&alias, "noproc");
                        true
                    }
                }
            }
            SendDest::RemotePid(target) => self.settle_selected_off_vm_remote_call(
                alias,
                from,
                OffVmRemoteChannelTarget::Pid(target.clone()),
                DistSendTarget::Pid {
                    pid: target,
                    priority: false,
                },
                message,
            ),
            SendDest::RemoteName { node, name } => {
                let node_atom: erly_symbols::Atom = node
                    .as_str()
                    .parse()
                    .expect("a validated node name always fits in a BEAM atom");
                let wire_name = self.state().intern_atom_for_dist(&name);
                let wire_node = self.state().intern_atom_for_dist(&node_atom);
                self.settle_selected_off_vm_remote_call(
                    alias,
                    from,
                    OffVmRemoteChannelTarget::Name {
                        node: node_atom,
                        name,
                    },
                    DistSendTarget::RegName {
                        name: wire_name,
                        node: wire_node,
                        priority: false,
                    },
                    message,
                )
            }
            SendDest::AliasRef { alias_ref }
                if alias_ref
                    .local_parts(self.state().identity_domain())
                    .is_some() =>
            {
                self.settle_selected_off_vm_alias_call(alias, from, alias_ref, message)
            }
            SendDest::AliasRef { alias_ref } => {
                let admission = match self.state_mut().prepare_owned_dist_off_vm_call_send(
                    DistSendTarget::AliasRef {
                        alias: alias_ref.clone(),
                        priority: false,
                    },
                    from.clone(),
                    alias.clone(),
                ) {
                    Ok(admission) => admission,
                    Err(()) => {
                        self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
                            alias,
                            from,
                            dest: PendingSelectedOffVmCallDestination::Call(SendDest::AliasRef {
                                alias_ref,
                            }),
                            state: PendingSelectedOffVmCallState::Owned(message),
                        });
                        return true;
                    }
                };
                let Some(sender) = self.take_pending_eval(&alias) else {
                    drop((admission, message));
                    return true;
                };
                match self
                    .state_mut()
                    .try_insert_channel_alias(alias.clone(), sender)
                {
                    Ok(()) => self.state_mut().commit_owned_dist_send(
                        admission,
                        ResidentOwnedSendPayload::from_owned_message(message),
                    ),
                    Err(sender) => {
                        self.restore_pending_eval(alias.clone(), sender);
                        self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
                            alias,
                            from,
                            dest: PendingSelectedOffVmCallDestination::Call(SendDest::AliasRef {
                                alias_ref,
                            }),
                            state: PendingSelectedOffVmCallState::Owned(message),
                        });
                    }
                }
                true
            }
            SendDest::LocalAliasRef { alias_ref } => {
                self.settle_selected_off_vm_alias_call(alias, from, alias_ref, message)
            }
        }
    }

    /// Native-only calls retain the same owned source and monitored reply
    /// alias, while their destination set is limited to local process routes.
    #[cfg(not(feature = "beam"))]
    fn settle_selected_off_vm_call(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        dest: SendDest,
        message: OwnedTerm,
    ) -> bool {
        let target = match dest {
            SendDest::LocalPid(target) => Some(target),
            SendDest::LocalName(name) => self
                .state()
                .whereis_name(&AtomIndex::pack(name, 0, 0))
                .and_then(|registered| match registered {
                    RegName::Pid(pid) => Some(pid),
                    RegName::Port(_) => None,
                }),
            SendDest::LocalAliasRef { alias_ref } | SendDest::AliasRef { alias_ref } => {
                return self.settle_selected_off_vm_alias_call(alias, from, alias_ref, message);
            }
            SendDest::RemotePid(_) | SendDest::RemoteName { .. } => {
                self.fail_selected_off_vm_call(&alias, "noconnection");
                drop(message);
                return true;
            }
        };
        match target {
            Some(target) => {
                self.settle_selected_native_off_vm_local_call(alias, from, target, message)
            }
            None => {
                self.fail_selected_off_vm_call(&alias, "noproc");
                drop(message);
                true
            }
        }
    }

    #[cfg(not(feature = "beam"))]
    fn retry_selected_native_off_vm_local_call(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        target: DreamPid,
        message: OwnedTerm,
    ) {
        self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
            alias,
            from,
            dest: PendingSelectedOffVmCallDestination::Call(SendDest::LocalPid(target)),
            state: PendingSelectedOffVmCallState::Owned(message),
        });
    }

    /// Prepare delivery before publishing the monitored alias. Once both
    /// admissions succeed, the resident signal commit has no retry branch.
    #[cfg(not(feature = "beam"))]
    fn settle_selected_native_off_vm_local_call(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        target: DreamPid,
        message: OwnedTerm,
    ) -> bool {
        let route = match self.state().prepare_resident_delivery_route(&target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                self.fail_selected_off_vm_call(&alias, "noproc");
                drop(message);
                return true;
            }
            Err(()) => {
                self.retry_selected_native_off_vm_local_call(alias, from, target, message);
                return true;
            }
        };
        let mut roles = Vec::new();
        if roles.try_reserve_exact(1).is_err() {
            drop(route);
            self.retry_selected_native_off_vm_local_call(alias, from, target, message);
            return true;
        }
        let payload =
            dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message.clone());
        let staged = payload.into_local_message_with_storage(
            false,
            dreamvm_resources::SelectedMessageFrom::Process(from.clone()),
            roles,
        );
        let delivery = match route.prepare_user_message_recover(staged) {
            Ok(delivery) => delivery,
            Err((route, staged)) => {
                if let Some(incident) = retire_selected_send_values((route, staged)) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.retry_selected_native_off_vm_local_call(alias, from, target, message);
                return true;
            }
        };
        let Some(sender) = self.take_pending_eval(&alias) else {
            if let Some(incident) = retire_selected_send_values((delivery, message)) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        };
        match self.state_mut().try_insert_monitored_channel_alias(
            alias.clone(),
            target.clone(),
            sender,
        ) {
            Ok(()) => {}
            Err(dreamvm_process::SelectedMonitoredChannelAliasAdmissionFailure::Retry(sender)) => {
                self.restore_pending_eval(alias.clone(), sender);
                if let Some(incident) = retire_selected_send_values(delivery) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                self.retry_selected_native_off_vm_local_call(alias, from, target, message);
                return true;
            }
            Err(dreamvm_process::SelectedMonitoredChannelAliasAdmissionFailure::NoProc(sender)) => {
                sender.server_down_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "noproc",
                )));
                if let Some(incident) = retire_selected_send_values((delivery, message)) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return true;
            }
        }
        let publication = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        });
        if let Err(incident) = publication {
            crate::host_attachment::retire_panic_contained(incident);
        }
        if let Some(incident) = retire_selected_send_values(message) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        true
    }

    #[cfg(feature = "beam")]
    fn settle_selected_off_vm_local_call(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        target: DreamPid,
        message: OwnedTerm,
    ) -> bool {
        let Some(sender) = self.take_pending_eval(&alias) else {
            drop(message);
            return true;
        };
        match self.state_mut().try_insert_monitored_channel_alias(
            alias.clone(),
            target.clone(),
            sender,
        ) {
            Ok(()) => {}
            Err(SelectedMonitoredChannelAliasAdmissionFailure::Retry(sender)) => {
                self.restore_pending_eval(alias.clone(), sender);
                self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
                    alias,
                    from,
                    dest: PendingSelectedOffVmCallDestination::Call(SendDest::LocalPid(target)),
                    state: PendingSelectedOffVmCallState::Owned(message),
                });
                return true;
            }
            Err(SelectedMonitoredChannelAliasAdmissionFailure::NoProc(sender)) => {
                sender.server_down_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "noproc",
                )));
                drop(message);
                return true;
            }
        }
        match self.publish_selected_off_vm_local_message(&from, &target, &message) {
            Ok(true) => drop(message),
            Ok(false) => {
                if let Some(sender) = self.state_mut().take_channel_alias(&alias) {
                    sender.server_down_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                        "noproc",
                    )));
                }
                drop(message);
            }
            Err(_) => {
                if let Some(sender) = self.state_mut().take_channel_alias(&alias) {
                    self.restore_pending_eval(alias.clone(), sender);
                    self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
                        alias,
                        from,
                        dest: PendingSelectedOffVmCallDestination::Call(SendDest::LocalPid(target)),
                        state: PendingSelectedOffVmCallState::Owned(message),
                    });
                } else {
                    // A sibling can close the monitored target and complete
                    // this exact alias while publication preparation refuses.
                    drop(message);
                }
            }
        }
        true
    }

    #[cfg(feature = "beam")]
    fn settle_selected_off_vm_remote_call(
        &mut self,
        alias: DreamRef,
        from: DreamPid,
        monitor_target: OffVmRemoteChannelTarget,
        send_target: DistSendTarget,
        message: OwnedTerm,
    ) -> bool {
        if self
            .state_mut()
            .prepare_off_vm_remote_channel_monitor()
            .is_err()
        {
            self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
                alias,
                from,
                dest: PendingSelectedOffVmCallDestination::Call(
                    off_vm_monitor_target_to_send_dest(&monitor_target),
                ),
                state: PendingSelectedOffVmCallState::Owned(message),
            });
            return true;
        }
        let admission = match self.state_mut().prepare_owned_dist_off_vm_call_send(
            send_target,
            from.clone(),
            alias.clone(),
        ) {
            Ok(admission) => admission,
            Err(()) => {
                self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
                    alias,
                    from,
                    dest: PendingSelectedOffVmCallDestination::Call(
                        off_vm_monitor_target_to_send_dest(&monitor_target),
                    ),
                    state: PendingSelectedOffVmCallState::Owned(message),
                });
                return true;
            }
        };
        let Some(sender) = self.take_pending_eval(&alias) else {
            drop((admission, message));
            return true;
        };
        match self
            .state_mut()
            .try_insert_channel_alias(alias.clone(), sender)
        {
            Ok(()) => self.state_mut().queue_off_vm_remote_channel_monitor(
                PendingOffVmRemoteChannelMonitor {
                    ref_: alias,
                    wire_watcher: from,
                    target: monitor_target,
                    action: OffVmRemoteAction::Call {
                        payload: ResidentOwnedSendPayload::from_owned_message(message),
                        admission,
                    },
                },
            ),
            Err(sender) => {
                self.restore_pending_eval(alias.clone(), sender);
                self.pending_selected_off_vm_call = Some(PendingSelectedOffVmCall {
                    alias,
                    from,
                    dest: PendingSelectedOffVmCallDestination::Call(
                        off_vm_monitor_target_to_send_dest(&monitor_target),
                    ),
                    state: PendingSelectedOffVmCallState::Owned(message),
                });
            }
        }
        true
    }

    fn fail_selected_off_vm_call(&mut self, alias: &DreamRef, reason: &'static str) {
        if let Some(sender) = self.take_pending_eval(alias) {
            let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                sender
                    .server_down_owned(OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)))
            }))
            .err();
            if let Some(incident) = incident {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }

    /// Drop a reply route cancelled before scheduler admission.
    #[cfg(feature = "beam")]
    pub(crate) fn cancel_pending_eval(&self, alias: &DreamRef) {
        self.eval_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(alias);
    }
}
