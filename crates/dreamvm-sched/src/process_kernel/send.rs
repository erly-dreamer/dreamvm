//! Selected send preparation, destination resolution and owner-local delivery.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
pub(crate) fn retire_selected_device_apply_attempt(
    owned: &mut Option<Vec<OwnedTerm>>,
    plan: &mut Option<PreparedTermBuildPlan>,
) -> bool {
    let mut first = owned.take().and_then(retire_selected_send_values);
    if let Some(later) = plan.take().and_then(retire_selected_send_values) {
        if first.is_none() {
            first = Some(later);
        } else {
            crate::host_attachment::retire_panic_contained(later);
        }
    }
    if let Some(incident) = first {
        crate::host_attachment::retire_panic_contained(incident);
        true
    } else {
        false
    }
}

/// Convert one already-retired Rust-host send failure into its owner exit.
///
/// A caught destructor or encoder panic is chronologically earlier than the
/// scheduler's typed send failure, so its bounded diagnostic wins. Destroying
/// that panic payload remains contained before the host terminal is selected.
#[cfg(feature = "beam")]
pub(crate) fn rust_host_selected_send_fatal_exit(
    failure: dreamvm_interp::SelectedSendFailure,
    retirement_incident: bool,
    incident: Option<crate::host_attachment::HostPanic>,
) -> dreamvm_rust_process::RustHostFatalExit {
    let diagnostic = incident
        .as_deref()
        .and_then(|payload| {
            payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        })
        .unwrap_or({
            if retirement_incident {
                "selected Rust-host send source retirement failed"
            } else {
                match failure {
                    dreamvm_interp::SelectedSendFailure::StaleRequest => {
                        "stale selected Rust-host send request"
                    }
                    dreamvm_interp::SelectedSendFailure::ProgramGeneration => {
                        "selected Rust-host send provider generation changed"
                    }
                    dreamvm_interp::SelectedSendFailure::UnsupportedPattern => {
                        "selected Rust-host send trace pattern is unsupported"
                    }
                    dreamvm_interp::SelectedSendFailure::Detach => {
                        "selected Rust-host send source detach failed"
                    }
                    dreamvm_interp::SelectedSendFailure::Publication => {
                        "selected Rust-host send publication failed"
                    }
                }
            }
        });
    let message = RustPanicMessage::new(diagnostic);
    if let Some(incident) = incident {
        crate::host_attachment::retire_panic_contained(incident);
    }
    dreamvm_rust_process::RustHostFatalExit::RustPanic(message)
}

/// Refused fitting-send owners, retained across the original running lease.
/// Active detach seats exist only inside the nonyielding fitting callback and
/// become cancellation custody before that callback returns.
#[cfg(feature = "beam")]
#[derive(Default)]
pub(crate) struct FittingSendRetirement {
    active: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    cancellation: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    cohort: Option<dreamvm_term::OwnedTermCohort>,
    observation: Option<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    roles: Vec<OwnedTerm>,
    payload: Option<dreamvm_process::ResidentOwnedSendPayload>,
    message: Option<dreamvm_process::ResidentStagedMessage>,
    recipe: Option<dreamvm_process::ResidentSignalPublicationRecipe>,
    delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
}

#[cfg(feature = "beam")]
impl FittingSendRetirement {
    fn is_empty(&self) -> bool {
        self.active.is_none()
            && self.cancellation.is_none()
            && self.cohort.is_none()
            && self.observation.is_none()
            && self.roles.is_empty()
            && self.payload.is_none()
            && self.message.is_none()
            && self.recipe.is_none()
            && self.delivery.is_none()
    }

    fn cancel_active(&mut self) {
        if let Some(active) = self.active.take() {
            assert!(self.cancellation.is_none());
            self.cancellation = Some(active.into_cancellation());
        }
    }

    fn retire_remaining(&mut self) -> std::thread::Result<()> {
        let mut incident = None;
        let mut record = |result: std::thread::Result<()>| {
            if let Err(payload) = result {
                if incident.is_none() {
                    incident = Some(payload);
                } else {
                    crate::host_attachment::retire_panic_contained(payload);
                }
            }
        };
        // Armed drop also covers unwinding before the callback's consuming tail.
        if let Some(active) = self.active.take() {
            record(active.into_cancellation().retire());
        }
        if let Some(cancellation) = self.cancellation.take() {
            record(cancellation.retire());
        }
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(self.cohort.take()),
        )));
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(self.observation.take()),
        )));
        for role in std::mem::take(&mut self.roles) {
            record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(role),
            )));
        }
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(self.payload.take()),
        )));
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(self.message.take()),
        )));
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(self.recipe.take()),
        )));
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(self.delivery.take()),
        )));
        incident.map_or(Ok(()), Err)
    }

    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        self.retire_remaining()
    }
}

#[cfg(feature = "beam")]
impl Drop for FittingSendRetirement {
    fn drop(&mut self) {
        if let Err(incident) = self.retire_remaining() {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

#[cfg(feature = "beam")]
type FittingSendRetirementSlot = std::cell::RefCell<Option<(DreamPid, FittingSendRetirement)>>;

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedSendDestination {
    pub(crate) destination: crate::task::PendingResidentSendDestination,
    pub(crate) trace_target: dreamvm_process::ResidentSendTraceTarget,
    pub(crate) additional_trace_target: Option<dreamvm_process::ResidentSendTraceTarget>,
    pub(crate) seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
    pub(crate) operation: dreamvm_process::ResidentSendTraceOperation,
}

#[cfg(feature = "beam")]
pub(crate) struct SelectedMailboxAwaitEnvelope {
    pub(crate) caller: DreamPid,
    pub(crate) reply_alias: DreamRef,
}

#[cfg(feature = "beam")]
pub(crate) fn selected_send_noconnect_short_circuit(
    state: &ProcessState,
    vm: &dreamvm_bif_erlang::VmRegistries,
    target: &dreamvm_interp::SelectedSendTarget,
    policy: dreamvm_interp::SelectedSendPolicy,
) -> bool {
    if !policy.noconnect {
        return false;
    }
    let remote_node = match target {
        dreamvm_interp::SelectedSendTarget::Pid(pid)
            if pid.local_parts(state.identity_domain()).is_none() =>
        {
            Some(pid.node_atom())
        }
        dreamvm_interp::SelectedSendTarget::Alias(alias)
            if alias.local_parts(state.identity_domain()).is_none() =>
        {
            Some(alias.node_atom())
        }
        dreamvm_interp::SelectedSendTarget::RemoteRegistered { node, .. } => Some(node.clone()),
        _ => None,
    };
    let Some(remote_node) = remote_node else {
        return false;
    };
    let connected = vm.connected_node_entry(&remote_node).is_some();
    !connected
        && !erly_symbols::NodeName::from_atom(remote_node)
            .is_ok_and(|name| vm.connect_state.is_pending(&name))
}

#[cfg(feature = "beam")]
impl dreamvm_nif::Encode for SelectedMailboxAwaitEnvelope {
    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let alias = context.atom(erly_symbols::Atom::known("alias"))?;
        let reference = context.reference(self.reply_alias.clone())?;
        let tag = context.cons(alias, reference)?;
        let caller = context.pid(self.caller.clone())?;
        let from = context.tuple(&[caller, tag])?;
        let system = context.atom(erly_symbols::Atom::known("system"))?;
        let get_state = context.atom(erly_symbols::Atom::known("get_state"))?;
        context.tuple(&[system, from, get_state])
    }
}

#[cfg(feature = "beam")]
pub(super) fn selected_local_copy_debit(words: usize) -> u32 {
    if words <= 64 {
        0
    } else {
        (words / 64).min(4000) as u32
    }
}

#[cfg(feature = "beam")]
pub(super) fn reserve_selected_signal_copy_envelope(
    incoming: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    alias: Option<&DreamRef>,
    priority: bool,
) -> Option<dreamvm_term::RegionSetIncomingMessageAllocation> {
    if alias.is_none() && !priority {
        return incoming;
    }
    let alias_words = alias.map_or(0, |reference| 1 + reference.beam_heap_words() as usize);
    let reserved = 5usize.saturating_add(alias_words);
    incoming.map(|allocation| allocation.with_reserved_copy_words(reserved))
}

#[cfg(feature = "beam")]
pub(super) fn selected_message_copy_debit(
    words: usize,
    alias: Option<&DreamRef>,
    priority: bool,
    off_heap: bool,
    fragment: bool,
) -> u32 {
    let alternate = alias.is_some() || priority;
    let overhead = if alternate {
        let alias_words = alias.map_or(0, |reference| 1 + reference.beam_heap_words() as usize);
        3usize
            .saturating_add(alias_words)
            .saturating_add(usize::from(fragment && !off_heap) * 2)
    } else {
        0
    };
    selected_local_copy_debit(words.saturating_add(overhead))
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_selected_send_destination_in(
    state: &mut ProcessState,
    sender: &DreamPid,
    target: crate::task::PendingResidentSendTarget,
    policy: dreamvm_interp::SelectedSendPolicy,
) -> Result<PreparedSelectedSendDestination, crate::task::PendingResidentSendTarget> {
    use crate::task::{PendingResidentSendDestination as Destination, PendingResidentSendTarget};
    use dreamvm_process::{DistSendTarget, ResidentSendTraceOperation as Operation};

    if matches!(target, PendingResidentSendTarget::InvalidTraceable { .. }) {
        return Err(target);
    }
    let trace_target = target.ordinary_trace_target();
    let additional_trace_target = match &target {
        PendingResidentSendTarget::Port {
            port,
            authored: dreamvm_process::ResidentSendTraceTarget::RegisteredAtNode { .. },
            ..
        } => Some(dreamvm_process::ResidentSendTraceTarget::Port(port.clone())),
        _ => None,
    };
    let seq_trace_receiver = target.seq_trace_receiver();
    let dead_direct_pid = matches!(&target, PendingResidentSendTarget::Pid(_));
    let destination = match &target {
        PendingResidentSendTarget::Pid(pid) => match state.prepare_direct_pid_delivery_route(pid) {
            Ok(dreamvm_process::PreparedDirectPidDeliveryRoute::Local(Some(route))) => {
                let mut roots = Vec::new();
                if roots.try_reserve_exact(2).is_err() {
                    return Err(target);
                }
                Destination::LocalPid {
                    route,
                    priority: policy.priority,
                    roots,
                }
            }
            Ok(dreamvm_process::PreparedDirectPidDeliveryRoute::Local(None)) => Destination::Dead,
            Err(()) => return Err(target),
            Ok(dreamvm_process::PreparedDirectPidDeliveryRoute::Foreign) => {
                let admission = match state.prepare_owned_dist_send(
                    DistSendTarget::Pid {
                        pid: pid.clone(),
                        priority: policy.priority,
                    },
                    sender.clone(),
                ) {
                    Ok(admission) => admission,
                    Err(()) => return Err(target),
                };
                Destination::Remote { admission }
            }
        },
        PendingResidentSendTarget::RemotePidGenCall {
            target: pid,
            reply_ref,
        } => {
            let admission = match state.prepare_owned_dist_gen_call_send(
                DistSendTarget::Pid {
                    pid: pid.clone(),
                    priority: false,
                },
                sender.clone(),
                reply_ref.clone(),
            ) {
                Ok(admission) => admission,
                Err(()) => return Err(target),
            };
            Destination::Remote { admission }
        }
        PendingResidentSendTarget::DisconnectedRemotePidGenCall { .. } => Destination::Dead,
        PendingResidentSendTarget::Alias(alias) => {
            if alias.local_parts(state.identity_domain()).is_none() {
                let admission = match state.prepare_owned_dist_send(
                    DistSendTarget::AliasRef {
                        alias: alias.clone(),
                        priority: policy.priority,
                    },
                    sender.clone(),
                ) {
                    Ok(admission) => admission,
                    Err(()) => return Err(target),
                };
                Destination::Remote { admission }
            } else if let Some(owner) = state
                .resolve_alias(alias)
                .or_else(|| state.identity_domain().process_alias_owner(alias))
            {
                match state.prepare_resident_delivery_route(&owner) {
                    Ok(Some(route)) => {
                        let mut roots = Vec::new();
                        if roots.try_reserve_exact(2).is_err() {
                            return Err(target);
                        }
                        Destination::LocalAlias {
                            alias: alias.clone(),
                            route,
                            priority: policy.priority && state.is_priority_alias(alias),
                            roots,
                        }
                    }
                    Ok(None) => Destination::Dead,
                    Err(()) => return Err(target),
                }
            } else {
                match state.prepare_selected_channel_reply(alias) {
                    Ok(Some(reservation)) => Destination::ChannelAlias { reservation },
                    Ok(None) => Destination::Dead,
                    Err(()) => return Err(target),
                }
            }
        }
        PendingResidentSendTarget::Registered {
            name: _,
            target: pid,
        } => match state.prepare_resident_delivery_route(pid) {
            Ok(Some(route)) => {
                let mut roots = Vec::new();
                if roots.try_reserve_exact(2).is_err() {
                    return Err(target);
                }
                Destination::LocalPid {
                    route,
                    priority: policy.priority,
                    roots,
                }
            }
            Ok(None) => Destination::Dead,
            Err(()) => return Err(target),
        },
        PendingResidentSendTarget::LocalRegistered {
            name: _,
            node: _,
            target: Some(pid),
        } => match state.prepare_resident_delivery_route(pid) {
            Ok(Some(route)) => {
                let mut roots = Vec::new();
                if roots.try_reserve_exact(2).is_err() {
                    return Err(target);
                }
                Destination::LocalPid {
                    route,
                    priority: policy.priority,
                    roots,
                }
            }
            Ok(None) => Destination::Dead,
            Err(()) => return Err(target),
        },
        PendingResidentSendTarget::LocalRegistered { target: None, .. }
        | PendingResidentSendTarget::MissingRegistered { .. } => Destination::Dead,
        PendingResidentSendTarget::RemoteRegistered { name, node } => {
            let wire_target = DistSendTarget::RegName {
                name: name.clone(),
                node: node.clone(),
                priority: policy.priority,
            };
            let admission = state.prepare_owned_dist_send(wire_target, sender.clone());
            match admission {
                Ok(admission) => Destination::Remote { admission },
                Err(()) => return Err(target),
            }
        }
        PendingResidentSendTarget::InvalidTraceable { .. } => {
            unreachable!("an invalid authored target has no rootless destination")
        }
        PendingResidentSendTarget::Port {
            port, operation, ..
        } => Destination::Port {
            port: port.clone(),
            home: None,
            operation: operation.clone(),
            policy,
        },
    };
    let seq_trace_effect = if matches!(destination, Destination::Dead) {
        dreamvm_process::ResidentSendSeqTraceEffect::SuppressBeforeDelivery
    } else {
        dreamvm_process::ResidentSendSeqTraceEffect::AdvanceAndEmit
    };
    let seq_trace_receiver = if matches!(
        seq_trace_effect,
        dreamvm_process::ResidentSendSeqTraceEffect::SuppressBeforeDelivery
    ) {
        None
    } else {
        seq_trace_receiver
    };
    let operation = if matches!(destination, Destination::Dead) && dead_direct_pid {
        Operation::SendToNonExistingProcess
    } else {
        Operation::Send
    };
    Ok(PreparedSelectedSendDestination {
        destination,
        trace_target,
        additional_trace_target,
        seq_trace_receiver,
        operation,
    })
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_send_postpublication_containment(
    context: &mut ResidentCallbackContext<'_, '_>,
    sender: &DreamPid,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
) -> Result<PreparedRunningProcessBifContainment, dreamvm_interp::ResidentStatelessBifFailure> {
    prepare_send_postpublication_containment_inner(context, sender, hosts, fibers, None)
}

#[cfg(feature = "beam")]
fn prepare_send_postpublication_containment_with_spare(
    context: &mut ResidentCallbackContext<'_, '_>,
    sender: &DreamPid,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    cleanup_spare: &mut Option<PreparedResidentTerminalCleanupOwner>,
) -> Result<PreparedRunningProcessBifContainment, dreamvm_interp::ResidentStatelessBifFailure> {
    prepare_send_postpublication_containment_inner(
        context,
        sender,
        hosts,
        fibers,
        Some(cleanup_spare),
    )
}

#[cfg(feature = "beam")]
fn prepare_send_postpublication_containment_inner(
    context: &mut ResidentCallbackContext<'_, '_>,
    sender: &DreamPid,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    cleanup_spare: Option<&mut Option<PreparedResidentTerminalCleanupOwner>>,
) -> Result<PreparedRunningProcessBifContainment, dreamvm_interp::ResidentStatelessBifFailure> {
    fn seat_failure(rejection: ResidentSeatError) -> dreamvm_interp::ResidentStatelessBifFailure {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        match rejection {
            ResidentSeatError::Allocation
            | ResidentSeatError::SlotCoordinateExhausted
            | ResidentSeatError::SlotGenerationExhausted
            | ResidentSeatError::ResidentGenerationExhausted
            | ResidentSeatError::LeaseGenerationExhausted
            | ResidentSeatError::AttachmentGenerationExhausted => Failure::HolderAllocation,
            _ => Failure::TerminalInstall,
        }
    }
    let retry = context
        .residents
        .prepare_pending_pid(sender, PendingResidentKind::OwnerExit)
        .map_err(seat_failure)?;
    let terminal = {
        let prepared = context
            .residents
            .with_current_scope(|resident| match cleanup_spare {
                Some(spare) => {
                    prepare_active_resident_terminal_with_spare(resident, hosts, fibers, spare)
                }
                None => prepare_active_resident_terminal(resident, hosts, fibers),
            })
            .ok_or(dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall)?;
        prepared.map_err(|rejection| match rejection {
            ResidentTerminalPrepareError::CleanupAllocation => {
                dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation
            }
            ResidentTerminalPrepareError::Resident(rejection) => seat_failure(rejection),
            _ => dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall,
        })?
    };
    Ok(PreparedRunningProcessBifContainment { retry, terminal })
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "Lend disjoint original scheduler owners without constructing another custody carrier"
)]
pub(crate) fn try_dispatcher_owner_local_send(
    context: &mut ResidentCallbackContext<'_, '_>,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    sender: &DreamPid,
    destination: dreamvm_process::FittingOwnerLocalSendTarget<'_>,
    message: dreamvm_term::ExecutionWord,
    priority: bool,
    copy_debit: &mut Option<u32>,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    cleanup_spare: &mut Option<PreparedResidentTerminalCleanupOwner>,
    retained: &mut Option<DispatcherEffectContainment>,
    retirement: &FittingSendRetirementSlot,
) -> dreamvm_process::FittingOwnerLocalEffectResult {
    use dreamvm_process::FittingOwnerLocalEffectResult as Outcome;
    if matches!(
        retained,
        Some(DispatcherEffectContainment::TerminalRequired(_))
    ) {
        return Outcome::Miss;
    }
    // The original Store and sender body remain exclusively borrowed. Shared
    // arrivals cannot install a sender Action or self-signal flag inside this
    // loan. Those queues retain ordinary bounded-slot service.
    if !qualify_current_for_fitting_effect(context) {
        return Outcome::Miss;
    }
    let alias_owner;
    let (target, alias, priority) = match destination {
        dreamvm_process::FittingOwnerLocalSendTarget::Pid(pid) => (pid, None, priority),
        dreamvm_process::FittingOwnerLocalSendTarget::Alias(alias) => {
            // Channel, dead and external aliases retain their original owning
            // destination consumer. Local alias identity and priority are
            // rechecked by the receiver's ordered AliasMsg signal fold.
            if alias.local_parts(context.state.identity_domain()).is_none() {
                return Outcome::Miss;
            }
            let Some(owner) = context.state.resolve_alias(alias) else {
                return Outcome::Miss;
            };
            alias_owner = owner;
            (
                &alias_owner,
                Some(alias),
                priority && context.state.is_priority_alias(alias),
            )
        }
    };
    if target == sender {
        if priority {
            return Outcome::Miss;
        }
        return if alias.is_none() {
            try_dispatcher_self_send(context, source, target, message, priority, vm, copy_debit)
        } else {
            Outcome::Miss
        };
    }
    let Ok(Some(route)) = context.state.prepare_resident_delivery_route(target) else {
        return Outcome::Miss;
    };
    // This Dispatcher retains the exact current body and lease. Its resident
    // callbacks cannot install host/fiber or startup attachments; native entry
    // and owning process-BIF settlement return to the slot driver first. A
    // successful distinct-peer send changes no current terminal attachment or
    // owner-exit membership. Reuse its prepared terminal only until dispatch
    // returns, where the slot driver retires clean preparation before settling
    // any outcome that can change those authorities.
    let Some(containment) = prepare_dispatcher_effect_containment(
        context,
        sender,
        hosts,
        fibers,
        cleanup_spare,
        retained,
    ) else {
        return Outcome::Miss;
    };
    let outcome = if let Some(alias) = alias {
        match commit_owner_local_alias_copy(
            context,
            containment,
            source,
            route,
            alias,
            priority,
            message,
            sender,
            copy_debit,
            vm,
        ) {
            Ok(route) => OwnerLocalSendCopyAttempt::Unavailable(route),
            Err(()) => OwnerLocalSendCopyAttempt::Consumed,
        }
    } else {
        commit_owner_local_send_copy(
            context,
            containment,
            source,
            route,
            priority,
            message,
            sender,
            vm,
            copy_debit,
        )
    };
    match outcome {
        OwnerLocalSendCopyAttempt::Unavailable(route) => {
            let consumed = try_dispatcher_routed_send(
                context,
                containment,
                source,
                route,
                sender,
                alias,
                priority,
                message,
                copy_debit,
                retirement,
            );
            if !consumed {
                return Outcome::Miss;
            }
            if containment.terminal.holder_drop_panic.is_some() {
                DispatcherEffectContainment::require_terminal(retained);
                return Outcome::PublishedStop;
            }
            #[cfg(feature = "test-observability")]
            {
                crate::effect_counters::record_fitting_send_publication();
                if alias.is_some() {
                    crate::effect_counters::record_fitting_alias_publication();
                }
            }
            Outcome::Published
        }
        OwnerLocalSendCopyAttempt::Declined(_) => Outcome::Miss,
        OwnerLocalSendCopyAttempt::Consumed if containment.terminal.holder_drop_panic.is_none() => {
            #[cfg(feature = "test-observability")]
            {
                crate::effect_counters::record_fitting_send_publication();
                if alias.is_some() {
                    crate::effect_counters::record_fitting_alias_publication();
                }
            }
            Outcome::Published
        }
        OwnerLocalSendCopyAttempt::Consumed => {
            DispatcherEffectContainment::require_terminal(retained);
            Outcome::PublishedStop
        }
    }
}

// A failed attempt owns only immutable cancellation/output custody when it
// leaves this callback. The source word and its original request stay unchanged.
#[cfg(feature = "beam")]
#[allow(clippy::too_many_arguments)]
fn try_dispatcher_routed_send(
    context: &mut ResidentCallbackContext<'_, '_>,
    containment: &mut PreparedRunningProcessBifContainment,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    route: dreamvm_process::PreparedResidentDeliveryRoute,
    sender: &DreamPid,
    alias: Option<&DreamRef>,
    priority: bool,
    message: dreamvm_term::ExecutionWord,
    copy_debit: &mut Option<u32>,
    retirement: &FittingSendRetirementSlot,
) -> bool {
    use dreamvm_term::DecodedExecutionWord;
    const COPY_WORD_LIMIT: usize = 128;
    // Ordinary call requests and alias replies need multiple detach passes.
    // Keep a finite work allowance separate from their semantic copy charge.
    const DETACH_WORK_LIMIT: usize = 512;
    assert!(retirement.borrow().is_none());
    let lease = context.state.term_domain_lease();
    if let Some(small) = source.try_detach_portable_small_message(lease, message) {
        let words = small.copy_words();
        let from = dreamvm_resources::SelectedMessageFrom::Process(sender.clone());
        let mut delivery = if let Some(alias) = alias {
            let recipe =
                dreamvm_process::ResidentSignalPublicationRecipe::from_portable_small_alias(
                    alias.clone(),
                    small,
                    from,
                    priority,
                );
            match route.prepare_signal_recipe_recover(recipe) {
                Ok(delivery) => delivery,
                Err((_route, recipe)) => {
                    let mut held = FittingSendRetirement::default();
                    held.recipe = Some(recipe);
                    *retirement.borrow_mut() = Some((sender.clone(), held));
                    return false;
                }
            }
        } else {
            let staged =
                dreamvm_process::ResidentStagedMessage::from_portable_small(small, priority, from);
            match route.prepare_user_message_recover(staged) {
                Ok(delivery) => delivery,
                Err((_route, message)) => {
                    let mut held = FittingSendRetirement::default();
                    held.message = Some(message);
                    *retirement.borrow_mut() = Some((sender.clone(), held));
                    return false;
                }
            }
        };
        let pending_monitor = match context.prepare_message_pending_monitor(&mut delivery) {
            Ok(reference) => reference,
            Err(()) => {
                let mut held = FittingSendRetirement::default();
                held.delivery = Some(delivery);
                *retirement.borrow_mut() = Some((sender.clone(), held));
                return false;
            }
        };
        let mut accepted = None;
        let committed = match context.commit_selected_message_with_pending_monitor(
            delivery,
            None,
            alias.is_some() || priority,
            || Some(()),
            &mut accepted,
        ) {
            Ok(Ok(_)) => {
                assert!(
                    accepted.is_some(),
                    "accepted fitting delivery records its captured mode"
                );
                true
            }
            Ok(Err(delivery)) => {
                let mut held = FittingSendRetirement::default();
                held.delivery = Some(delivery);
                *retirement.borrow_mut() = Some((sender.clone(), held));
                false
            }
            Err(incident) => {
                containment.terminal.holder_drop_panic = Some(incident);
                true
            }
        };
        if let Some(mode) = accepted {
            #[cfg(feature = "test-observability")]
            crate::effect_counters::record_routed_send_publication(true);
            *copy_debit = Some(selected_message_copy_debit(
                words,
                alias,
                priority,
                mode == dreamvm_process::InboxMessageDataMode::OffHeap,
                true,
            ));
            if let Some(reference) = pending_monitor {
                context.commit_pending_local_monitor_publication(&reference);
            }
        }
        return committed;
    }

    let mut seat = retirement.borrow_mut();
    *seat = Some((sender.clone(), FittingSendRetirement::default()));
    let (_, held) = seat
        .as_mut()
        .expect("the fitting attempt owns its retirement seat");
    let mut accepted = None;
    let mut words = None;
    let mut pending_monitor = None;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let lease = context.state.term_domain_lease();
        {
            if matches!(
                dreamvm_term::execution_word_proof().classify_public(message),
                Ok(DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::Nil
                    | DecodedExecutionWord::EmptyTuple)
            ) {
                if held.roles.try_reserve_exact(1).is_err() {
                    return false;
                }
                let detached = source.detach_owned_term(lease, message, &mut held.cancellation);
                let Ok(payload) = detached.result else {
                    return false;
                };
                held.payload =
                    Some(dreamvm_process::ResidentOwnedSendPayload::from_owned_message(payload));
                words = Some(0);
            } else {
                let mut roots = Vec::new();
                let mut purposes = Vec::new();
                if roots.try_reserve_exact(1).is_err() || purposes.try_reserve_exact(1).is_err() {
                    return false;
                }
                roots.push(message);
                purposes.push(dreamvm_term::SelectedSendCopyRole::PayloadLitopt);
                held.active = match source.start_selected_send_cohort_detach(lease, roots, purposes)
                {
                    Ok(active) => Some(active),
                    Err(_) => return false,
                };
                let active = held.active.as_mut().expect("one bounded detach is current");
                // Detach work includes discovery, validation and output passes;
                // it is distinct from the exact semantic copy-word limit below.
                let step = source.advance_owned_term_cohort_detach_with_budget(
                    lease,
                    active,
                    DETACH_WORK_LIMIT,
                );
                if !matches!(
                    step.result,
                    Ok(dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready)
                ) {
                    return false;
                }
                held.cohort = match source.finish_owned_term_cohort_detach(lease, active).result {
                    Ok(cohort) => Some(cohort),
                    Err(_) => return false,
                };
                held.observation = active.take_selected_send_copy_observation();
                // Successful finish moves every owned output out of the session.
                // Its exhausted iterators and placeholders are ordinary scratch.
                drop(held.active.take());
                let Some(observation) = held.observation.take() else {
                    return false;
                };
                let price = match observation.try_into_unretained_copy_words() {
                    Ok((price, None)) => price,
                    Ok(_) => unreachable!("one tokenless source has only its payload fee"),
                    Err(observation) => {
                        held.observation = Some(observation);
                        return false;
                    }
                };
                if price > COPY_WORD_LIMIT {
                    return false;
                }
                words = Some(price);
                assert_eq!(held.cohort.as_ref().unwrap().len(), 1);
                held.roles = held.cohort.take().unwrap().into_exact_terms();
                held.payload = Some(
                    dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
                        held.roles.pop().expect("one payload role is complete"),
                    ),
                );
            }
            let from = dreamvm_resources::SelectedMessageFrom::Process(sender.clone());
            let roles = std::mem::take(&mut held.roles);
            if let Some(alias) = alias {
                held.recipe = Some(held.payload.take().unwrap().into_alias_signal_with_storage(
                    alias.clone(),
                    from,
                    priority,
                    roles,
                ));
                held.delivery =
                    match route.prepare_signal_recipe_recover(held.recipe.take().unwrap()) {
                        Ok(delivery) => Some(delivery),
                        Err((_route, recipe)) => {
                            held.recipe = Some(recipe);
                            return false;
                        }
                    };
            } else {
                held.message = Some(
                    held.payload
                        .take()
                        .unwrap()
                        .into_local_message_with_storage(priority, from, roles),
                );
                held.delivery =
                    match route.prepare_user_message_recover(held.message.take().unwrap()) {
                        Ok(delivery) => Some(delivery),
                        Err((_route, message)) => {
                            held.message = Some(message);
                            return false;
                        }
                    };
            }
        }
        pending_monitor =
            match context.prepare_message_pending_monitor(held.delivery.as_mut().unwrap()) {
                Ok(reference) => reference,
                Err(()) => return false,
            };
        match context.commit_selected_message_with_pending_monitor(
            held.delivery.take().unwrap(),
            None,
            alias.is_some() || priority,
            || Some(()),
            &mut accepted,
        ) {
            Ok(Ok(_)) => {
                assert!(
                    accepted.is_some(),
                    "accepted fitting delivery records its captured mode"
                );
                true
            }
            Ok(Err(delivery)) => {
                held.delivery = Some(delivery);
                false
            }
            Err(incident) => {
                containment.terminal.holder_drop_panic = Some(incident);
                true
            }
        }
    }));
    held.cancel_active();
    let empty = held.is_empty();
    if empty {
        *seat = None;
    }
    drop(seat);
    if let Some(mode) = accepted {
        #[cfg(feature = "test-observability")]
        crate::effect_counters::record_routed_send_publication(false);
        *copy_debit = Some(selected_message_copy_debit(
            words.expect("publication follows exact source pricing"),
            alias,
            priority,
            mode == dreamvm_process::InboxMessageDataMode::OffHeap,
            true,
        ));
        if let Some(reference) = pending_monitor {
            context.commit_pending_local_monitor_publication(&reference);
        }
    }
    match outcome {
        Ok(consumed) => consumed,
        Err(incident) => {
            containment.terminal.holder_drop_panic = Some(incident);
            true
        }
    }
}

/// Retire only the current Action whose original arrival frontier is empty.
#[cfg(feature = "beam")]
#[inline]
fn qualify_current_for_fitting_effect(context: &mut ResidentCallbackContext<'_, '_>) -> bool {
    if context.residents.has_required_inbox_prefix() {
        return false;
    }
    context
        .residents
        .with_current_scope(|current| {
            if current.process().has_selected_seq_trace_token() {
                return false;
            }
            if !current.has_current_pending_action() {
                return true;
            }
            if current.has_required_inbox_prefix()
                || current.process().has_pending_signals()
                || current.process().has_pending_fatal_exit()
                || current.process().has_selected_receive_trace_holder()
                || current.process().resident_signal_fold_request().is_some()
            {
                return false;
            }
            let owner = current.process_mut().take_arrival_owner_claim();
            let retained = owner.and_then(|owner| {
                let mut drain =
                    dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
                drain
                    .claim_front()
                    .map(|front| front.restore_and_take_owner_claim())
            });
            if let Some(owner) = retained {
                current.process_mut().restore_arrival_owner_claim(owner);
                false
            } else {
                current.complete_current_pending_action();
                true
            }
        })
        .unwrap_or(false)
}

#[cfg(all(test, feature = "beam"))]
fn retire_empty_current_action(context: &mut ResidentCallbackContext<'_, '_>) {
    context.residents.with_current_scope(|current| {
        if !current.has_current_pending_action()
            || current.has_required_inbox_prefix()
            || current.process().has_pending_signals()
            || current.process().has_pending_fatal_exit()
            || current.process().has_selected_receive_trace_holder()
            || current.process().resident_signal_fold_request().is_some()
        {
            return;
        }
        let owner = current.process_mut().take_arrival_owner_claim();
        let retained = owner.and_then(|owner| {
            let mut drain = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
            drain
                .claim_front()
                .map(|front| front.restore_and_take_owner_claim())
        });
        if let Some(owner) = retained {
            current.process_mut().restore_arrival_owner_claim(owner);
        } else {
            current.complete_current_pending_action();
        }
    });
}

#[cfg(feature = "beam")]
fn prepare_dispatcher_effect_containment<'receipt>(
    context: &mut ResidentCallbackContext<'_, '_>,
    sender: &DreamPid,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    cleanup_spare: &mut Option<PreparedResidentTerminalCleanupOwner>,
    retained: &'receipt mut Option<DispatcherEffectContainment>,
) -> Option<&'receipt mut PreparedRunningProcessBifContainment> {
    if retained.is_none() {
        let receipt = prepare_send_postpublication_containment_with_spare(
            context,
            sender,
            hosts,
            fibers,
            cleanup_spare,
        )
        .ok()?;
        *retained = Some(DispatcherEffectContainment::Prepared(receipt));
        #[cfg(feature = "test-observability")]
        crate::effect_counters::record_fitting_effect_containment_preparation();
    }
    match retained.as_mut()? {
        DispatcherEffectContainment::Prepared(receipt) => Some(receipt),
        DispatcherEffectContainment::TerminalRequired(_) => None,
    }
}

#[cfg(feature = "beam")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_dispatcher_owner_local_effect(
    context: &mut ResidentCallbackContext<'_, '_>,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    sender: &DreamPid,
    effect: dreamvm_process::FittingOwnerLocalEffect<'_>,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    cleanup_spare: &mut Option<PreparedResidentTerminalCleanupOwner>,
    retained: &mut Option<DispatcherEffectContainment>,
    retirement: &FittingSendRetirementSlot,
) -> dreamvm_process::FittingOwnerLocalEffectResult {
    match effect {
        dreamvm_process::FittingOwnerLocalEffect::TimedReceiveRemoval { candidate, result } => {
            let state = &mut *context.state;
            let Some(removed) = context.residents.with_current_scope(|current| {
                current
                    .process_mut()
                    .try_remove_timed_tokenless_receive(candidate, |reference| {
                        state.cancel_selected_receive_timer_ref(reference, sender)
                    })
            }) else {
                return dreamvm_process::FittingOwnerLocalEffectResult::Miss;
            };
            *result = removed;
            if removed.is_removed() {
                dreamvm_process::FittingOwnerLocalEffectResult::Published
            } else {
                dreamvm_process::FittingOwnerLocalEffectResult::Miss
            }
        }
        dreamvm_process::FittingOwnerLocalEffect::Send {
            target,
            message,
            priority,
            copy_debit,
        } => try_dispatcher_owner_local_send(
            context,
            source,
            sender,
            target,
            message,
            priority,
            copy_debit,
            hosts,
            fibers,
            vm,
            cleanup_spare,
            retained,
            retirement,
        ),
        dreamvm_process::FittingOwnerLocalEffect::Timer {
            effect,
            message,
            install,
        } => try_dispatcher_timer(context, source, sender, effect, message, install),
        dreamvm_process::FittingOwnerLocalEffect::Relationship { effect, install } => {
            try_dispatcher_relationship(
                context,
                source,
                sender,
                effect,
                install,
                hosts,
                fibers,
                vm,
                cleanup_spare,
                retained,
            )
        }
    }
}

/// The fitting effect and quiet probe share one borrowed HostOp owner. The
/// read observes its actual retained operation after any synchronous effect.
#[cfg(feature = "beam")]
pub(crate) struct SelectedFittingEffects<'a> {
    hosts: &'a mut HostAttachmentStore,
    fibers: &'a mut NativeFiberRegistry,
    vm: Option<&'a dreamvm_bif_erlang::VmRegistries>,
    cleanup_spare: &'a mut Option<PreparedResidentTerminalCleanupOwner>,
    retained: &'a mut Option<DispatcherEffectContainment>,
    retirement: &'a FittingSendRetirementSlot,
    pending: Option<NativeSelectedPendingWork<'a>>,
}

/// Read the original scheduler-owned heads without taking or copying them.
#[cfg(feature = "beam")]
#[derive(Clone, Copy)]
pub(crate) struct NativeSelectedPendingWork<'a> {
    pub(crate) relationship: Option<&'a Option<PendingSelectedHostRelationship>>,
    pub(crate) off_vm_call: &'a Option<PendingSelectedOffVmCall>,
    pub(crate) off_vm_send: &'a Option<PendingSelectedOffVmSend>,
    pub(crate) off_vm_eval: &'a Option<PendingSelectedOffVmEval>,
    pub(crate) retained_spawn_child: &'a Option<crate::spawn_child::SpawnChildRequest>,
    pub(crate) online_transitions:
        Option<&'a crate::offline_evacuation::SchedulerOnlineTransitions>,
    pub(crate) migration_home: Option<&'a crate::offline_evacuation::MigrationHome>,
}

#[cfg(feature = "beam")]
impl NativeSelectedPendingWork<'_> {
    fn has_pending(&self) -> bool {
        self.relationship.is_some_and(Option::is_some)
            || self.off_vm_call.is_some()
            || self.off_vm_send.is_some()
            || self.off_vm_eval.is_some()
            || self.retained_spawn_child.is_some()
            || self
                .migration_home
                .is_some_and(crate::offline_evacuation::MigrationHome::has_pending_custody)
            || self.online_transitions.is_some_and(|transitions| {
                self.migration_home
                    .is_none_or(|home| transitions.home_request(home.home).is_some())
            })
    }
}

#[cfg(feature = "beam")]
impl<'a> SelectedFittingEffects<'a> {
    pub(crate) fn new(
        hosts: &'a mut HostAttachmentStore,
        fibers: &'a mut NativeFiberRegistry,
        vm: Option<&'a dreamvm_bif_erlang::VmRegistries>,
        cleanup_spare: &'a mut Option<PreparedResidentTerminalCleanupOwner>,
        retained: &'a mut Option<DispatcherEffectContainment>,
        retirement: &'a FittingSendRetirementSlot,
        pending: Option<NativeSelectedPendingWork<'a>>,
    ) -> Self {
        Self {
            hosts,
            fibers,
            vm,
            cleanup_spare,
            retained,
            retirement,
            pending,
        }
    }
}

#[cfg(feature = "beam")]
impl<'context, 'store>
    dreamvm_process::FittingOwnerLocalEffects<ResidentCallbackContext<'context, 'store>>
    for SelectedFittingEffects<'_>
{
    fn consume(
        &mut self,
        context: &mut ResidentCallbackContext<'context, 'store>,
        current: &mut dreamvm_process::Process,
        source: &mut dreamvm_gc::ProcessTermScope<'_>,
        sender: &DreamPid,
        effect: dreamvm_process::FittingOwnerLocalEffect<'_>,
    ) -> dreamvm_process::FittingOwnerLocalEffectResult {
        if self.retirement.borrow().is_some() {
            return dreamvm_process::FittingOwnerLocalEffectResult::Miss;
        }
        context.with_explicit_current(Some(current), |context| {
            try_dispatcher_owner_local_effect(
                context,
                source,
                sender,
                effect,
                self.hosts,
                self.fibers,
                self.vm,
                self.cleanup_spare,
                self.retained,
                self.retirement,
            )
        })
    }

    fn native_quiet_has_pending(&self) -> bool {
        self.retirement.borrow().is_some()
            || self.hosts.selected_operation_pending()
            || self
                .pending
                .as_ref()
                .is_none_or(NativeSelectedPendingWork::has_pending)
    }
}

/// A nonmoving timer transaction under the same current process and wheel.
/// All fallible preparation precedes result publication and wheel mutation.
#[cfg(feature = "beam")]
fn try_dispatcher_timer(
    context: &mut ResidentCallbackContext<'_, '_>,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    sender: &DreamPid,
    effect: &dreamvm_process::SelectedProcessBifEffect,
    message: Option<dreamvm_term::ExecutionWord>,
    install: &mut dreamvm_process::FittingTimerTerminal<'_>,
) -> dreamvm_process::FittingOwnerLocalEffectResult {
    use dreamvm_process::{
        FittingOwnerLocalEffectResult as Outcome, SelectedProcessBifEffect as Effect,
    };
    match effect {
        Effect::StartTimer(request) => {
            // Suspension, compound payloads and capacity misses retain owning settlement.
            if !matches!(&request.destination, dreamvm_timer::SelectedTimerDestination::Pid(pid) if pid == sender)
                || !source.has_young_cursor_capacity(3)
                || context
                    .residents
                    .with_current_read(|current| {
                        current.process().is_suspended()
                            || current.process().has_suspension_timer_custody()
                            || current.process().flags.max_heap_size.is_some()
                    })
                    .unwrap_or(true)
            {
                return Outcome::Miss;
            }
            if source
                .validate_guarded_resident_inbox_domain(context.state.term_domain_lease())
                .is_err()
            {
                return Outcome::Miss;
            }
            let payload = match message.and_then(|word| {
                dreamvm_term::execution_word_proof()
                    .classify_public(word)
                    .ok()
            }) {
                Some(dreamvm_term::DecodedExecutionWord::Nil) => OwnedTerm::portable_nil(),
                Some(dreamvm_term::DecodedExecutionWord::EmptyTuple) => {
                    OwnedTerm::portable_empty_tuple()
                }
                Some(dreamvm_term::DecodedExecutionWord::Small(value)) => {
                    let Ok(value) = OwnedTerm::portable_small(value) else {
                        return Outcome::Miss;
                    };
                    value
                }
                Some(dreamvm_term::DecodedExecutionWord::Atom(index)) => {
                    let Some(entry) = dreamvm_term::atom_registry::resolve(index) else {
                        return Outcome::Miss;
                    };
                    OwnedTerm::portable_atom(entry.atom_index().atom().clone())
                }
                _ => return Outcome::Miss,
            };
            let retirement = match context
                .residents
                .with_current_scope(|current| current.process_mut().prepare_recipient_bif_timer())
            {
                Some(Ok(retirement)) => retirement,
                _ => return Outcome::Miss,
            };
            if context.state.reserve_selected_timer_insertion().is_err() {
                return Outcome::Miss;
            }
            let reference = context.state.reserve_selected_timer_ref();
            let payload = match build_selected_timer_payload(
                context.state,
                &reference,
                payload,
                request.kind,
            ) {
                Ok(payload) => payload,
                Err(_) => return Outcome::Miss,
            };
            let Ok(Some(built)) =
                source.with_young_built_term(3, 0, |cursor| cursor.alloc_reference(&reference))
            else {
                return Outcome::Miss;
            };
            let mut word = source.nil();
            built.publish_into(&mut word);
            install(word);
            context
                .state
                .commit_selected_timer_message_with_recipient(
                    reference.clone(),
                    request.deadline,
                    request.destination.clone(),
                    payload,
                    request.kind,
                    Some(retirement),
                )
                .expect("an exclusive wheel retains its admitted insertion");
            let wheel = context.state.timers_mut().retirement_receipt();
            context
                .residents
                .with_current_scope(|current| {
                    current.process_mut().commit_recipient_bif_timer(
                        reference,
                        dreamvm_process::ResidentBifTimer::Active { wheel },
                    );
                })
                .expect("the original timer recipient remains selected");
            #[cfg(feature = "test-observability")]
            crate::effect_counters::record_fitting_timer(true);
            Outcome::Published
        }
        Effect::LocalTimerAccess {
            reference,
            cancel,
            info,
        } => {
            let now = dreamvm_timer::now_ms();
            let ok = if !info {
                match context
                    .state
                    .atom_table()
                    .intern("ok")
                    .ok()
                    .and_then(|atom| source.atom(&atom).ok())
                {
                    Some(word) => Some(word),
                    None => return Outcome::Miss,
                }
            } else {
                None
            };
            let maximum = if *info {
                dreamvm_term::fixnum::FIXNUM_MAX as u64
            } else {
                u64::MAX
            };
            let remaining = if *cancel {
                match context
                    .state
                    .timers_mut()
                    .cancel_up_to(reference, now, maximum)
                {
                    Ok(remaining) => remaining,
                    Err(_) => return Outcome::Miss,
                }
            } else {
                let remaining = context.state.timers().read(reference, now);
                if remaining.is_some_and(|ms| ms > maximum) {
                    return Outcome::Miss;
                }
                remaining
            };
            let word = if let Some(word) = ok {
                word
            } else if let Some(ms) = remaining {
                source
                    .small(ms as i64)
                    .expect("the bounded timer return fits Small")
            } else {
                // No live entry changed; atom admission can still use normal fallback.
                let Some(word) = context
                    .state
                    .atom_table()
                    .intern("false")
                    .ok()
                    .and_then(|atom| source.atom(&atom).ok())
                else {
                    return Outcome::Miss;
                };
                word
            };
            install(word);
            #[cfg(feature = "test-observability")]
            crate::effect_counters::record_fitting_timer(false);
            Outcome::Published
        }
        _ => Outcome::Miss,
    }
}

#[cfg(feature = "beam")]
#[allow(clippy::too_many_arguments)]
fn try_dispatcher_relationship(
    context: &mut ResidentCallbackContext<'_, '_>,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    sender: &DreamPid,
    effect: &dreamvm_process::SelectedProcessBifEffect,
    install: &mut dreamvm_process::FittingProcessBifTerminal<'_>,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    cleanup_spare: &mut Option<PreparedResidentTerminalCleanupOwner>,
    retained: &mut Option<DispatcherEffectContainment>,
) -> dreamvm_process::FittingOwnerLocalEffectResult {
    use dreamvm_process::{
        FittingOwnerLocalEffectResult as Outcome, SelectedProcessBifEffect as Effect,
    };
    if matches!(
        retained,
        Some(DispatcherEffectContainment::TerminalRequired(_))
    ) {
        return Outcome::Miss;
    }
    if !qualify_current_for_fitting_effect(context) {
        return Outcome::Miss;
    }
    let target = match effect {
        Effect::Monitor {
            target: dreamvm_process::process_bif::SelectedMonitorTarget::Pid(target),
            options,
            ..
        } if options.tag_option_index.is_none() => Some(target.clone()),
        Effect::Demonitor {
            reference,
            flush: false,
            ..
        } => {
            // A custom tag may retire arbitrary user-owned values. Leave that
            // retirement to owning settlement, after the source loan ends.
            if reference.as_ref().is_some_and(|reference| {
                context
                    .residents
                    .with_current_read(|scope| {
                        scope
                            .process()
                            .rare_opt()
                            .is_some_and(|rare| rare.selected_monitor_tags.contains_key(reference))
                    })
                    .unwrap_or(false)
            }) {
                return Outcome::Miss;
            }
            let target = context
                .residents
                .with_current_read(|scope| {
                    match reference.as_ref().and_then(|reference| {
                        scope
                            .process()
                            .rare_opt()
                            .and_then(|rare| rare.monitors_out.get(reference))
                    }) {
                        Some(OutgoingMonitorTarget::Pid(target)) => Ok(Some(target.clone())),
                        None => Ok(None),
                        _ => Err(()),
                    }
                })
                .unwrap_or(Ok(None));
            match target {
                Ok(target) => target,
                Err(()) => return Outcome::Miss,
            }
        }
        _ => return Outcome::Miss,
    };
    if let Some(target) = &target {
        if target == sender
            || target
                .local_parts(context.state.identity_domain())
                .is_none()
        {
            return Outcome::Miss;
        }
        // A new same-VM monitor with no older parked monitor publishes only
        // the caller's origin. The target half stays ordered with the later send.
        let origin_only = matches!(effect, Effect::Monitor { .. })
            && context
                .residents
                .with_current_read(|scope| {
                    scope
                        .process()
                        .rare_opt()
                        .is_none_or(|rare| rare.pending_local_monitor.is_none())
                })
                .unwrap_or(true);
        let local_home = dreamvm_process::ResidentOwner::home_is_local(context, target);
        // Sibling withdrawal publishes a preadmitted signal; it never lends
        // the peer body whose state the local quiet-copy gate protects.
        let sibling_demonitor = !local_home && matches!(effect, Effect::Demonitor { .. });
        if !local_home && !origin_only && !sibling_demonitor {
            return Outcome::Miss;
        }
        let quiet = origin_only
            || sibling_demonitor
            || context.write_process(target, |peer| {
                peer.is_some_and(|peer| {
                    !peer.has_pending_signals()
                        && !peer.flags.is_fiber
                        && !peer.trap_wants_mailbox
                        && matches!(
                            peer.status,
                            ProcessStatus::Created
                                | ProcessStatus::Waiting
                                | ProcessStatus::Runnable
                        )
                        && peer
                            .with_empty_owner_local_arrival_frontier(|_| Some(true))
                            .unwrap_or(false)
                })
            });
        if !quiet {
            return Outcome::Miss;
        }
    }
    let prepared = match effect {
        Effect::Monitor {
            reference, options, ..
        } => {
            let target = target.expect("a fitting monitor retains its local PID");
            let setup = match context.prepare_selected_process_monitor(
                reference,
                dreamvm_process::process_bif::SelectedMonitorTarget::Pid(target),
                vm,
            ) {
                Ok(setup @ PreparedSelectedProcessMonitor::Local { .. }) => setup,
                _ => return Outcome::Miss,
            };
            let options = match context
                .prepare_selected_process_monitor_options(reference, *options, None, false)
            {
                Ok(options) => options,
                Err(_) => return Outcome::Miss,
            };
            PreparedSelectedProcessBifRelationship::Monitor {
                reference: reference.clone(),
                setup,
                options,
            }
        }
        Effect::Demonitor { reference, .. } => {
            match context.prepare_selected_process_demonitor(reference.clone(), false) {
                Ok(
                    prepared @ PreparedSelectedProcessBifRelationship::Demonitor {
                        distribution: None,
                        ..
                    },
                ) => prepared,
                _ => return Outcome::Miss,
            }
        }
        _ => unreachable!("the fitting envelope selects a monitor relationship"),
    };
    let Some(containment) = prepare_dispatcher_effect_containment(
        context,
        sender,
        hosts,
        fibers,
        cleanup_spare,
        retained,
    ) else {
        return Outcome::Miss;
    };
    // The receipt contains no relationship snapshot: the exit cohort is empty
    // until the original close consumer reads the then-current process. Only
    // identity/attachment and OwnerExit index reservation are retained here.
    #[cfg(feature = "test-observability")]
    let monitor = matches!(
        &prepared,
        PreparedSelectedProcessBifRelationship::Monitor { .. }
    );
    let mut installed = false;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !install(source, context.state.term_domain_lease()) {
            return Ok(false);
        }
        installed = true;
        #[cfg(feature = "test-observability")]
        crate::effect_counters::record_fitting_relationship_terminal();
        #[cfg(feature = "test-observability")]
        match take_fitting_relationship_commit_fault() {
            FittingRelationshipCommitFault::None => {}
            FittingRelationshipCommitFault::Refuse => return Err(()),
            FittingRelationshipCommitFault::Panic => {
                panic!("injected post-terminal relationship panic")
            }
        }
        context.commit_selected_process_relationship(prepared, None)?;
        #[cfg(feature = "test-observability")]
        crate::effect_counters::record_fitting_relationship_commit(monitor);
        Ok(true)
    }));
    match outcome {
        Ok(Ok(false)) => Outcome::Miss,
        Ok(Ok(true)) => Outcome::Published,
        Ok(Err(())) => {
            assert!(
                installed,
                "typed relationship refusal follows result installation"
            );
            DispatcherEffectContainment::require_terminal(retained);
            Outcome::PublishedStop
        }
        Err(incident) => {
            containment.terminal.holder_drop_panic = Some(incident);
            DispatcherEffectContainment::require_terminal(retained);
            Outcome::PublishedStop
        }
    }
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
#[derive(Clone, Copy)]
enum FittingRelationshipCommitFault {
    None,
    Refuse,
    Panic,
}
#[cfg(all(feature = "beam", feature = "test-observability"))]
thread_local! { static FITTING_RELATIONSHIP_COMMIT_FAULT: std::cell::Cell<FittingRelationshipCommitFault> = const { std::cell::Cell::new(FittingRelationshipCommitFault::None) }; }
#[cfg(all(feature = "beam", feature = "test-observability"))]
pub(crate) fn refuse_next_fitting_relationship_commit() {
    FITTING_RELATIONSHIP_COMMIT_FAULT
        .with(|fault| fault.set(FittingRelationshipCommitFault::Refuse));
}
#[cfg(all(feature = "beam", feature = "test-observability"))]
pub(crate) fn panic_next_fitting_relationship_commit() {
    FITTING_RELATIONSHIP_COMMIT_FAULT
        .with(|fault| fault.set(FittingRelationshipCommitFault::Panic));
}
#[cfg(all(feature = "beam", feature = "test-observability"))]
fn take_fitting_relationship_commit_fault() -> FittingRelationshipCommitFault {
    FITTING_RELATIONSHIP_COMMIT_FAULT
        .with(|fault| fault.replace(FittingRelationshipCommitFault::None))
}

// Publish through the same guarded peer transaction for Dispatcher admission
// and owning settlement. A quiet ordinary alias can join direct Inbox delivery;
// reply-demonitor teardown and ordered signal work retain the signal Action.
#[cfg(feature = "beam")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_owner_local_alias_copy(
    context: &mut ResidentCallbackContext<'_, '_>,
    containment: &mut PreparedRunningProcessBifContainment,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    route: dreamvm_process::PreparedResidentDeliveryRoute,
    alias: &DreamRef,
    priority: bool,
    message: dreamvm_term::ExecutionWord,
    sender: &DreamPid,
    copy_debit: &mut Option<u32>,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
) -> Result<dreamvm_process::PreparedResidentDeliveryRoute, ()> {
    let mut published = false;
    let mut published_action = None;
    let mut direct_target = None;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        route.with_quiet_owner_local_message_copy(context, |context, target_pid, action| {
            if target_pid == *sender || context.pending_local_monitor_for(&target_pid).is_some() {
                // A matching MONITOR keeps the original queued cohort. The
                // receiver's signal fold still owns alias validation.
                return;
            }
            let alias_active = context.state.resolve_alias(alias).as_ref() == Some(&target_pid);
            let effective_priority = priority && context.state.is_priority_alias(alias);
            let lease = context.state.term_domain_lease();
            let result = context.residents.with_stopped_send_peer_terms(
                &target_pid,
                action,
                |charge| {
                    if let Some(vm) = vm {
                        vm.runtime_metrics.add_reductions(u64::from(charge));
                    }
                },
                |peer, mut target, stopped_stack_words, ready| {
                    // Fenced receivers retain raw codec coordinates. Keep both direct
                    // publication and the same-owner heap-copy fallback out of their
                    // heap; the original send route still owns detached delivery.
                    if target.is_encode_fenced() {
                        return (false, false);
                    }
                    let Some(stack_words) = stopped_stack_words else {
                        return (false, false);
                    };
                    let off_heap = peer.effective_message_queue_data_off_heap();
                    let incoming = reserve_selected_signal_copy_envelope(
                        target.incoming_message_allocation(!off_heap, stack_words),
                        Some(alias), priority,
                    );
                    let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                        off_heap,
                    );
                    if !ready {
                        return (false, false);
                    }
                    let placeholder = target.nil();
                    let direct = if alias_active
                        && peer.rare_opt().and_then(|rare| rare.alias_monitors_out.get(alias))
                            != Some(&dreamvm_process::AliasMonitorMode::ReplyDemonitor)
                        && peer.try_prepare_signal_count_units().is_ok()
                    {
                        // Retain the target before publication so containment can
                        // finish one-shot alias consumption after an incident.
                        direct_target = Some(target_pid.clone());
                        published_action = Some(action);
                        peer.with_empty_owner_local_arrival_frontier(|peer| {
                            match try_commit_owner_local_direct_message(
                                peer, &mut target, source, lease, message,
                                effective_priority, placeholder, incoming, ready,
                                sender, vm, None, Some(alias), &mut published, copy_debit,
                            ) {
                                OwnerLocalDirectMessageAttempt::Published(completed) => Some(completed),
                                OwnerLocalDirectMessageAttempt::Ineligible
                                | OwnerLocalDirectMessageAttempt::CopyDeclined => None,
                            }
                        })
                    } else { None };
                    if let Some(completed) = direct {
                        return (true, completed);
                    }
                    direct_target = None;
                    published_action = None;
                    let accepted = peer
                        .with_empty_owner_local_arrival_frontier(|peer| {
                            let pending_fragment_spans =
                                peer.pending_signal_fold_fragment_span_count();
                            let mut prepared = peer
                                .inbox
                                .prepare_owner_local_alias_signal(
                                    alias.clone(),
                                    dreamvm_resources::SelectedMessageFrom::Process(sender.clone()),
                                    priority,
                                    data_mode,
                                    pending_fragment_spans,
                                )
                                .ok()?;
                            target
                                .with_prepared_resident_message_copy(
                                    source,
                                    lease,
                                    &[message],
                                    incoming,
                                    |copy| {
                                        let copy = copy?;
                                        let words = copy.message_copy_words(0)?;
                                        let fragment = copy.requires_fragment_slot();
                                        let overhead = 4usize.saturating_add(alias.beam_heap_words() as usize)
                                            .saturating_add(usize::from(fragment && !off_heap) * 2);
                                        let debit = selected_local_copy_debit(words.saturating_add(overhead));
                                        let fragment_words = copy.fragment_words();
                                        let built = copy
                                            .commit_with_fragment_slot(|| {
                                                prepared
                                                    .try_reserve_fragment_slot(fragment_words)
                                                    .map_err(|_| {
                                                        dreamvm_term::RegionSetTermBuildRejection::Allocation
                                                    })
                                            })
                                            .ok()?;
                                        *copy_debit = Some(debit);
                                        published = true;
                                        published_action = Some(action);
                                        if prepared.publish(built).is_err() {
                                            unreachable!(
                                                "one qualified alias copy fills its original signal"
                                            );
                                        }
                                        Some(true)
                                    },
                                )
                                .ok()
                                .flatten()
                        })
                        .unwrap_or(false);
                    // The same Action still owns alias conversion and its wake.
                    (accepted, false)
                },
            );
            if published {
                if direct_target.is_some() {
                    context.state.consume_selected_reply_alias(alias, &target_pid);
                    direct_target = None;
                }
                if !matches!(&result, Ok(Some((true, true)))) {
                    context.residents.commit_pending(action);
                }
            }
            drop(result);
        });
    }));
    match outcome {
        Ok(()) if published => Err(()),
        Ok(()) => Ok(route),
        Err(incident) => {
            if published && let Some(target) = direct_target.take() {
                context.state.consume_selected_reply_alias(alias, &target);
            }
            if let Some(action) = published_action {
                context.residents.commit_pending(action);
            }
            containment.terminal.holder_drop_panic = Some(incident);
            Err(())
        }
    }
}

/// Publish an on-heap self-send into the current owner's final Inbox lane.
///
/// The source term view holds the same heap stable until publication. A miss
/// leaves the selected-send holder and its ordinary settlement untouched.
#[cfg(feature = "beam")]
pub(super) fn try_dispatcher_self_send(
    context: &mut ResidentCallbackContext<'_, '_>,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    target: &DreamPid,
    message: dreamvm_term::ExecutionWord,
    priority: bool,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    copy_debit: &mut Option<u32>,
) -> dreamvm_process::FittingOwnerLocalEffectResult {
    use dreamvm_process::FittingOwnerLocalEffectResult as Outcome;
    context
        .residents
        .with_current_scope(|resident| {
            // Wire equality with the caller also admits an External-origin PID carrying
            // the same node incarnation. Only the current resident's domain-qualified
            // target may use its private heap word and Inbox.
            if !resident.is_current_pid(target) || resident.generation_has_staged_arrival() {
                return Outcome::Miss;
            }
            let process = resident.process_mut();
            if process.effective_message_queue_data_off_heap()
                || process.has_selected_receive_trace_holder()
                || process.trap_wants_mailbox
                || process.has_staged_arrival()
            {
                return Outcome::Miss;
            }
            if priority && process.try_prepare_signal_count_units().is_err() {
                return Outcome::Miss;
            }
            let routes = match prepare_selected_receive_trace_routes(vm, process) {
                Ok(routes) => routes,
                Err(()) => return Outcome::Miss,
            };
            let has_receive_trace = !routes.is_empty();
            // The direct message appends after existing signals without folding them.
            // A receive trace must instead follow the receiver's ordered signal fold.
            if has_receive_trace && process.has_pending_signals() {
                return Outcome::Miss;
            }
            if has_receive_trace && resident.prepare_general_service(target).is_err() {
                return Outcome::Miss;
            }
            let process = resident.process_mut();
            let placeholder = source.nil();
            let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                process.effective_message_queue_data_off_heap(),
            );
            let accepted = if !priority {
                if source
                    .owner_lexical_class(message)
                    .is_ok_and(|class| class.is_ok())
                {
                    process
                        .inbox
                        .prepare_owner_local_direct_message(placeholder, false, data_mode)
                        .ok()
                        .and_then(|mut prepared| {
                            process.with_empty_owner_local_arrival_frontier(|process| {
                                prepared.install_existing_owner_word(message);
                                let (bookmark, marker_units) =
                                    process.inbox.publish_owner_local_direct_message(prepared);
                                *copy_debit = Some(0);
                                process.add_signal_count_units(marker_units);
                                if !routes.is_empty() {
                                    process.install_selected_receive_trace_holder(
                                        dreamvm_process::SelectedPendingReceiveTrace {
                                            bookmark,
                                            from: dreamvm_resources::SelectedMessageFrom::Process(
                                                target.clone(),
                                            ),
                                            routes,
                                            message_source: None,
                                            batch_prepared: false,
                                        },
                                    );
                                }
                                Some(())
                            })
                        })
                        .is_some()
                } else {
                    false
                }
            } else {
                source
                    .with_term_ref(message, |term| {
                        let mut prepared = process
                            .inbox
                            .prepare_owner_local_direct_message(placeholder, priority, data_mode)
                            .ok()?;
                        if term
                            .visit_internal_refs(|reference| {
                                prepared.observe_priority_marker_reference(reference);
                            })
                            .is_err()
                        {
                            return None;
                        }
                        process.with_empty_owner_local_arrival_frontier(|process| {
                            prepared.install_existing_owner_word(message);
                            let (bookmark, marker_units) =
                                process.inbox.publish_owner_local_direct_message(prepared);
                            *copy_debit = Some(0);
                            process.add_signal_count_units(marker_units);
                            if !routes.is_empty() {
                                process.install_selected_receive_trace_holder(
                                    dreamvm_process::SelectedPendingReceiveTrace {
                                        bookmark,
                                        from: dreamvm_resources::SelectedMessageFrom::Process(
                                            target.clone(),
                                        ),
                                        routes,
                                        message_source: None,
                                        batch_prepared: false,
                                    },
                                );
                            }
                            Some(())
                        })
                    })
                    .ok()
                    .flatten()
                    .is_some()
            };
            if accepted {
                #[cfg(feature = "test-observability")]
                crate::effect_counters::record_fitting_send_publication();
                if has_receive_trace {
                    Outcome::PublishedStop
                } else {
                    Outcome::Published
                }
            } else {
                Outcome::Miss
            }
        })
        .unwrap_or(Outcome::Miss)
}

#[cfg(feature = "beam")]
pub(crate) enum OwnerLocalSendCopyAttempt {
    /// No publication was committed; the original routed arrival may still try.
    Unavailable(dreamvm_process::PreparedResidentDeliveryRoute),
    /// The guarded receiver declined. Keep the original owning send fallback.
    Declined(dreamvm_process::PreparedResidentDeliveryRoute),
    /// Publication or its required containment consumes the original attempt.
    Consumed,
}

// Hold the quiet local producer through the original stopped-peer copy.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "lend the original disjoint owners of one send transaction"
)]
pub(crate) fn commit_owner_local_send_copy(
    context: &mut ResidentCallbackContext<'_, '_>,
    containment: &mut PreparedRunningProcessBifContainment,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    route: dreamvm_process::PreparedResidentDeliveryRoute,
    priority: bool,
    message: dreamvm_term::ExecutionWord,
    sender: &DreamPid,
    vm_registries: Option<&dreamvm_bif_erlang::VmRegistries>,
    copy_debit: &mut Option<u32>,
) -> OwnerLocalSendCopyAttempt {
    let mut attempted = false;
    let mut pending_monitor = None;
    let mut published_action = None;
    let mut published = false;
    let mut storage: Option<dreamvm_process::PreparedOwnerLocalArrivalStorage> = None;
    let routed = route.same_owner_arrival_pid().is_some();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        route.with_quiet_owner_local_message_copy(context, |context, target_pid, action| {
            attempted = true;
            let atoms = context.state.atom_table();
            let receive_vm = vm_registries;
            let lease = context.state.term_domain_lease();
            pending_monitor = context.pending_local_monitor_for(&target_pid);
            published_action = Some(action);
            let result = context.residents.with_stopped_send_peer_terms(
                &target_pid,
                action,
                |charge| {
                    if let Some(vm) = vm_registries {
                        vm.runtime_metrics.add_reductions(u64::from(charge));
                    }
                },
                |peer, mut target, stopped_stack_words, front_publication_ready| {
                    // Fenced receivers retain raw codec coordinates. Keep both direct
                    // publication and the same-owner heap-copy fallback out of their
                    // heap; the original send route still owns detached delivery.
                    if target.is_encode_fenced() {
                        return (false, false);
                    }
                    let Some(stack_words) = stopped_stack_words else {
                        return (false, false);
                    };
                    let off_heap = peer.effective_message_queue_data_off_heap();
                    let incoming = reserve_selected_signal_copy_envelope(
                        target.incoming_message_allocation(!off_heap, stack_words),
                        None, priority,
                    );
                    let placeholder = target.nil();
                    let direct = peer.with_empty_owner_local_arrival_frontier(|peer| {
                        match try_commit_owner_local_direct_message(
                            peer,
                            &mut target,
                            source,
                            lease,
                            message,
                            priority,
                            placeholder,
                            incoming,
                            front_publication_ready,
                            sender,
                            receive_vm,
                            pending_monitor.as_ref(),
                            None,
                            &mut published,
                            copy_debit,
                        ) {
                            OwnerLocalDirectMessageAttempt::Ineligible => None,
                            OwnerLocalDirectMessageAttempt::CopyDeclined => Some(false),
                            OwnerLocalDirectMessageAttempt::Published(completed) => Some(completed),
                        }
                    });
                    if let Some(completed) = direct {
                        return (true, completed);
                    }
                    if pending_monitor.is_some() {
                        // A miss retains both original sources. Only the owning
                        // queued cohort may stage this message with its MONITOR;
                        // an unprefixed copied arrival would reverse their order.
                        return (false, false);
                    }
                    if routed {
                        // The quiet producer remains the sole arrival authority.
                        // Release its lock before the existing routed copy or
                        // detach path publishes this original source. An
                        // independent local claim could survive this peer loan.
                        attempted = false;
                        return (false, false);
                    }
                    if storage.is_none() {
                        storage = dreamvm_process::PreparedOwnerLocalArrivalStorage::try_new().ok();
                    }
                    if storage.is_none() {
                        return (false, false);
                    }
                    let Some((locator, batch)) = peer.inbox.prepare_owner_local_same_owner_arrival(
                        target.nil(),
                        priority,
                        dreamvm_resources::SelectedMessageFrom::Process(sender.clone()),
                        dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                            off_heap,
                        ),
                    ) else {
                        return (false, false);
                    };
                    let pending_fragment_spans = peer.pending_signal_fold_fragment_span_count();
                    let accepted = target
                        .with_prepared_resident_message_copy(
                            source,
                            lease,
                            &[message],
                            incoming,
                            |copy| {
                                let Some(copy) = copy else {
                                    return false;
                                };
                                peer.commit_owner_local_arrival_prepared_with_inbox(
                                    batch,
                                    &mut storage,
                                    |inbox| {
                                        let Some(mut slot) = inbox
                                            .prepare_same_owner_arrival_install_with_pending_spans(
                                                &locator,
                                                pending_fragment_spans,
                                            )
                                        else {
                                            return false;
                                        };
                                        let Some(words) = copy.message_copy_words(0) else {
                                            return false;
                                        };
                                        let debit = selected_message_copy_debit(
                                            words, None, priority, off_heap, copy.requires_fragment_slot(),
                                        );
                                        let fragment_words = copy.fragment_words();
                                        let Ok(built) = copy.commit_with_fragment_slot(|| {
                                            slot.try_reserve_fragment_slot(fragment_words)
                                                .map_err(|_| {
                                                    dreamvm_term::RegionSetTermBuildRejection::Allocation
                                                })
                                        }) else {
                                            return false;
                                        };
                                        *copy_debit = Some(debit);
                                        if slot.install(built).is_err() {
                                            unreachable!(
                                                "one prequalified copy fills its original receiver row"
                                            );
                                        }
                                        true
                                    },
                                )
                                .is_ok()
                            },
                        )
                        .unwrap_or(false);
                    if !accepted {
                        peer.inbox.cancel_same_owner_arrival(&locator);
                    }
                    published = accepted;
                    let completed = if accepted && front_publication_ready {
                        publish_same_owner_message_front(
                            peer,
                            &mut target,
                            lease,
                            atoms,
                            receive_vm,
                            &locator,
                        )
                    } else {
                        false
                    };
                    (accepted, completed)
                },
            );
            if published {
                // The original receiver owns the arrival before restoration.
                // Never replay a send after that irreversible publication.
                if !matches!(&result, Ok(Some((true, true)))) {
                    context.residents.commit_pending(action);
                }
                // As in the routed lane, a reported post-publication seat
                // refusal does not withdraw the accepted original arrival.
                drop(result);
            }
        });
        published
    }));
    if published && let Some((reference, _, _)) = &pending_monitor {
        // Acceptance survives a peer-restoration incident. The same sender
        // must never replay either the installed monitor or copied message.
        context.commit_pending_local_monitor_publication(reference);
        #[cfg(feature = "test-observability")]
        crate::effect_counters::record_direct_monitor_send_publication();
    }
    match outcome {
        Ok(true) => OwnerLocalSendCopyAttempt::Consumed,
        Ok(false) if attempted => OwnerLocalSendCopyAttempt::Declined(route),
        Ok(false) => OwnerLocalSendCopyAttempt::Unavailable(route),
        Err(incident) => {
            if published {
                context.residents.commit_pending(
                    published_action.expect("accepted local publication retains its exact Action"),
                );
            }
            containment.terminal.holder_drop_panic = Some(incident);
            OwnerLocalSendCopyAttempt::Consumed
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) enum OwnerLocalDirectMessageAttempt {
    /// A readiness, Inbox admission, or trace admission gate declined before
    /// graph-copy work, so the existing staged owner-local path may try.
    Ineligible,
    /// Graph-copy preflight or commit declined without changing either owner.
    /// Let the ordinary selected-send fallback handle this source once.
    CopyDeclined,
    /// The direct Inbox publication accepted the message.
    Published(bool),
}

#[cfg(all(test, feature = "beam"))]
thread_local! {
    static PANIC_AFTER_DIRECT_SEND_PUBLICATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(test, feature = "beam"))]
pub(super) fn panic_after_next_direct_send_publication() {
    PANIC_AFTER_DIRECT_SEND_PUBLICATION.with(|armed| armed.set(true));
}

/// Preadmit the final Inbox operation, then publish one copied root directly
/// while the exact routes-disabled owner remains exclusively stopped.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the direct send lends the original disjoint owner and route inputs"
)]
pub(crate) fn try_commit_owner_local_direct_message(
    process: &mut dreamvm_process::Process,
    target: &mut dreamvm_gc::ProcessTermScope<'_>,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &dreamvm_term::SchedulerTermLease,
    message: dreamvm_term::ExecutionWord,
    priority: bool,
    placeholder: dreamvm_term::ExecutionWord,
    incoming: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
    front_publication_ready: bool,
    sender: &DreamPid,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    pending_monitor: Option<&(DreamRef, DreamPid, Option<AtomIndex>)>,
    alias: Option<&DreamRef>,
    published: &mut bool,
    copy_debit: &mut Option<u32>,
) -> OwnerLocalDirectMessageAttempt {
    if target.is_encode_fenced()
        || !front_publication_ready
        || process.has_selected_receive_trace_holder()
        || process.has_pending_signals()
        || process.flags.is_fiber
        || process.trap_wants_mailbox
        || !matches!(
            process.status,
            ProcessStatus::Waiting | ProcessStatus::Runnable
        )
    {
        return OwnerLocalDirectMessageAttempt::Ineligible;
    }
    if priority && process.try_prepare_signal_count_units().is_err() {
        return OwnerLocalDirectMessageAttempt::Ineligible;
    }
    let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
        process.effective_message_queue_data_off_heap(),
    );
    let mut prepared =
        match process
            .inbox
            .prepare_owner_local_direct_message(placeholder, priority, data_mode)
        {
            Ok(prepared) => prepared,
            Err(_) => return OwnerLocalDirectMessageAttempt::Ineligible,
        };
    if priority {
        let observed = source.with_term_ref(message, |term| {
            term.visit_internal_refs(|reference| {
                prepared.observe_priority_marker_reference(reference);
            })
        });
        if !matches!(observed, Ok(Ok(()))) {
            return OwnerLocalDirectMessageAttempt::CopyDeclined;
        }
    }
    if pending_monitor.is_some_and(|(_, _, name)| {
        process
            .try_reserve_selected_process_monitor_target(name.is_some())
            .is_err()
    }) {
        return OwnerLocalDirectMessageAttempt::Ineligible;
    }
    let bookmark = prepared.selected_message_bookmark();
    let routes = match prepare_selected_receive_trace_routes(vm, process) {
        Ok(routes) => routes,
        Err(()) => return OwnerLocalDirectMessageAttempt::Ineligible,
    };
    let receive_trace = if routes.is_empty() {
        None
    } else {
        Some(dreamvm_process::SelectedPendingReceiveTrace {
            bookmark,
            from: dreamvm_resources::SelectedMessageFrom::Process(sender.clone()),
            routes,
            message_source: None,
            batch_prepared: false,
        })
    };
    let completes_without_trace = receive_trace.is_none();
    match target.with_prepared_resident_message_copy(source, lease, &[message], incoming, |copy| {
        let copy = copy?;
        let debit = selected_message_copy_debit(
            copy.message_copy_words(0)?,
            alias,
            priority,
            process.effective_message_queue_data_off_heap(),
            copy.requires_fragment_slot(),
        );
        let Ok(built) = copy.commit_with_fragment_slot(|| {
            process
                .try_reserve_next_inbox_fragment_slot()
                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
        }) else {
            return None;
        };
        // The copied root is committed and the send is now accepted. If
        // an invariant fails in the sealed publication tail, contain it
        // without retrying the sender's accepted effect.
        *copy_debit = Some(debit);
        *published = true;
        if prepared.install(built).is_err() {
            unreachable!("one prequalified graph copy fills its direct Inbox root");
        }
        // All fallible reservation, trace, and copy work has completed.
        // Consume the original MONITOR before its message under the same
        // quiet receiver owner. This is the canonical target fold, using its
        // preadmitted maps; no later arrival or receiver opcode can interleave.
        if let Some((reference, observer, name)) = pending_monitor {
            process.record_incoming_monitor(reference.clone(), observer.clone(), name.clone());
        }
        // The following publication tail allocates no new storage.
        let (_, marker_units) = process.inbox.publish_owner_local_direct_message(prepared);
        process.add_signal_count_units(marker_units + if alias.is_some() { 2 } else { 0 });
        if let Some(receive_trace) = receive_trace {
            process.install_selected_receive_trace_holder(receive_trace);
        }
        process.status = ProcessStatus::Runnable;
        #[cfg(test)]
        PANIC_AFTER_DIRECT_SEND_PUBLICATION.with(|armed| {
            if armed.replace(false) {
                panic!("injected postpublication send incident");
            }
        });
        Some(completes_without_trace)
    }) {
        Ok(Some(completed)) => OwnerLocalDirectMessageAttempt::Published(completed),
        Ok(None) | Err(_) => OwnerLocalDirectMessageAttempt::CopyDeclined,
    }
}

#[cfg(all(test, feature = "beam", feature = "test-observability"))]
#[path = "send_tests.rs"]
mod fitting_tests;

#[cfg(all(test, feature = "beam"))]
mod portable_alias_tests {
    use super::*;

    #[derive(Clone, Copy, Debug)]
    enum Reply {
        AliasList,
        Map,
        OversizeMap,
    }

    #[test]
    fn routed_portable_alias_replies_preserve_delivery_drop_and_copy_debit() {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                for reply in [Reply::AliasList, Reply::Map, Reply::OversizeMap] {
                    for off_heap in [false, true] {
                        for deactivate in [false, true] {
                            exercise_alias_reply(reply, off_heap, deactivate);
                        }
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    fn exercise_alias_reply(reply: Reply, off_heap: bool, deactivate: bool) {
        let primary =
            crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                .unwrap();
        let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let lowered = dreamvm_ir::lower(
            &beam,
            schedulers[0].arc_environment().bifs.bif_table.as_ref(),
        )
        .unwrap();
        let module = schedulers[0]
            .activate_portable_module(Arc::new(lowered))
            .unwrap();
        let mut spawn = |home: usize| {
            let scheduler = &mut schedulers[home];
            let pid = scheduler.spawn_activated_module(
                Arc::clone(&module),
                crate::EntryPoint {
                    function: scheduler.atom_table().intern("receive_one").unwrap(),
                    args: Vec::new(),
                },
                SpawnOpts {
                    message_queue_data_off_heap: Some(home == 1 && off_heap),
                    ..SpawnOpts::default()
                },
            );
            let mut waiting = false;
            for _ in 0..32 {
                if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref owner) if owner == &pid)
                {
                    waiting = true;
                    break;
                }
            }
            assert!(waiting, "the real fixture parks before delivery");
            pid
        };
        let receiver = spawn(1);
        let sender = spawn(0);
        let kernel = &mut schedulers[0].kernel;
        assert_eq!(kernel.state.resolve_home(&receiver), Some(1));
        let alias = kernel.state.mint_ref();
        assert!(kernel.state.insert_alias(alias.clone(), receiver.clone()));
        let expected = match reply {
            Reply::AliasList => erly_etf::Term::Tuple(vec![
                erly_etf::Term::List {
                    elements: vec![erly_etf::Term::Atom(erly_symbols::Atom::known("alias"))],
                    tail: Box::new(erly_etf::Term::Reference(alias.to_erly())),
                },
                erly_etf::Term::Tuple(vec![erly_etf::Term::Float(1.5.try_into().unwrap()); 17]),
            ]),
            Reply::Map => erly_etf::Term::Tuple(vec![
                erly_etf::Term::Reference(alias.to_erly()),
                erly_etf::Term::Map(vec![(
                    erly_etf::Term::SmallInteger(7),
                    erly_etf::Term::SmallInteger(31),
                )]),
            ]),
            Reply::OversizeMap => erly_etf::Term::Tuple(vec![
                erly_etf::Term::Reference(alias.to_erly()),
                erly_etf::Term::Map(
                    (0..12)
                        .map(|idx| {
                            (
                                erly_etf::Term::SmallInteger(idx),
                                erly_etf::Term::SmallInteger(100 + idx),
                            )
                        })
                        .collect(),
                ),
            ]),
        };
        let retirement = std::cell::RefCell::new(None);
        let mut retained = None;
        let mut cleanup_spare = Some(PreparedResidentTerminalCleanupOwner::try_new().unwrap());
        let mut lease = kernel.residents.lease_pid(&sender).unwrap().unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, mut source, _, resident) = scope.into_parts();
                let mut context = ResidentCallbackContext {
                    state: &mut kernel.state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                    pending_selected_timer_delivery: None,
                };
                retire_empty_current_action(&mut context);
                let term_lease = context.state.term_domain_lease();
                assert_eq!(source.observation().young_len, 0);
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let reference = builder.reference(alias.clone())?;
                    let (tag, payload) = match reply {
                        Reply::AliasList => {
                            let atom = builder.atom(erly_symbols::Atom::known("alias"))?;
                            let tag = builder.cons(atom, reference)?;
                            let fields = (0..17)
                                .map(|_| builder.float(1.5))
                                .collect::<Result<Vec<_>, _>>()?;
                            (tag, builder.tuple(&fields)?)
                        }
                        Reply::Map => {
                            let key = builder.small(7)?;
                            let value = builder.small(31)?;
                            (reference, builder.singleton_map(key, value)?)
                        }
                        Reply::OversizeMap => {
                            let pairs = (0..12)
                                .map(|idx| Ok((builder.small(idx)?, builder.small(100 + idx)?)))
                                .collect::<Result<Vec<_>, _>>()?;
                            let budget = dreamvm_term::CanonicalMapBuildBudget::new(
                                16,
                                128,
                                100_000,
                                1 << 20,
                            );
                            (reference, builder.canonical_map(&pairs, budget)?)
                        }
                    };
                    let message = builder.tuple(&[tag, payload])?;
                    builder.select_result(message)
                })
                .unwrap();
                // The parked fresh fixture has only immediate execution roots.
                let (built, _, _, incident) = source
                    .prepare_term_build(
                        term_lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |atom: erly_symbols::Atom| context.state.atom_table().intern(atom.as_str()),
                        |_| {
                            Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(
                                0,
                            ))
                        },
                    )
                    .unwrap()
                    .build()
                    .unwrap()
                    .into_parts();
                assert!(!incident);
                let mut message = source.nil();
                built.publish_into(&mut message);
                let small = source.try_detach_portable_small_message(term_lease, message);
                assert_eq!(
                    small.is_some(),
                    matches!(reply, Reply::AliasList | Reply::Map)
                );
                // Price the original graph through the ordinary selected detach
                // authority, independently of the portable carrier's copy price.
                let mut detach = source
                    .start_selected_send_cohort_detach(
                        term_lease,
                        vec![message],
                        vec![dreamvm_term::SelectedSendCopyRole::PayloadLitopt],
                    )
                    .unwrap();
                let mut ready = false;
                for _ in 0..32 {
                    if matches!(
                        source
                            .advance_owned_term_cohort_detach_with_budget(
                                term_lease,
                                &mut detach,
                                512
                            )
                            .result
                            .unwrap(),
                        dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready
                    ) {
                        ready = true;
                        break;
                    }
                }
                assert!(ready, "the bounded ordinary copy control completes");
                let cohort = source
                    .finish_owned_term_cohort_detach(term_lease, &mut detach)
                    .result
                    .unwrap();
                let (words, token) = detach
                    .take_selected_send_copy_observation()
                    .unwrap()
                    .try_into_unretained_copy_words()
                    .unwrap();
                assert!(token.is_none());
                if let Some(small) = small {
                    assert_eq!(small.copy_words(), words);
                }
                drop((cohort, detach));
                let route = context
                    .state
                    .prepare_resident_delivery_route(&receiver)
                    .unwrap()
                    .unwrap();
                let containment = prepare_dispatcher_effect_containment(
                    &mut context,
                    &sender,
                    &mut kernel.host_attachments,
                    &mut kernel.fibers,
                    &mut cleanup_spare,
                    &mut retained,
                )
                .unwrap();
                let mut debit = None;
                assert!(try_dispatcher_routed_send(
                    &mut context,
                    containment,
                    &mut source,
                    route,
                    &sender,
                    Some(&alias),
                    false,
                    message,
                    &mut debit,
                    &retirement,
                ));
                if matches!(reply, Reply::AliasList) {
                    assert!(
                        debit.unwrap() > 0,
                        "the alias envelope crosses the copy-debit boundary"
                    );
                }
                assert_eq!(
                    debit,
                    Some(selected_message_copy_debit(
                        words,
                        Some(&alias),
                        false,
                        off_heap,
                        true
                    ))
                );
                assert!(retirement.borrow().is_none());
            })
            .unwrap();
        lease.finish_parked();
        drop(retained);
        if deactivate {
            assert_eq!(kernel.state.remove_alias(&alias), Some(receiver.clone()));
        }
        let mut delivered = None;
        for _ in 0..128 {
            match schedulers[1].run_one() {
                crate::RunResult::Exited(pid, _, value) if pid == receiver => {
                    delivered = Some(value);
                    break;
                }
                crate::RunResult::Exception(pid, error) if pid == receiver => {
                    panic!("alias receiver failed: {reply:?}, off_heap={off_heap}: {error:?}");
                }
                _ => {}
            }
        }
        if deactivate {
            assert!(
                delivered.is_none(),
                "deactivation before receiver fold drops the reply"
            );
            schedulers[1]
                .kernel
                .with_resident(&receiver, |process| {
                    assert_eq!(process.inbox.message_len(), 0);
                    assert!(!process.has_pending_signals());
                })
                .expect("the receiver remains parked after dropping the reply");
        } else {
            assert_eq!(
                dreamvm_etf::owned_to_etf(
                    delivered.expect("the original receive fixture returns the reply")
                )
                .unwrap(),
                expected,
            );
        }
    }
}
