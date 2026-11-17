//! Selected timer custody: pending deliveries, native timers and timer payloads.

use crate::process_kernel::*;

// Compound messages seal their wrapper before publication. Portable scalar
// messages retain the original public reference for recipient-side wrapping.
#[cfg(feature = "beam")]
pub(crate) fn build_selected_timer_payload(
    state: &dreamvm_process::ProcessState,
    timer_ref: &DreamRef,
    payload: dreamvm_term::OwnedTerm,
    kind: dreamvm_timer::DeliveryKind,
) -> Result<dreamvm_timer::SelectedTimerMessage, dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_interp::ResidentStatelessBifFailure;
    if kind == dreamvm_timer::DeliveryKind::Wrapped
        && (payload.is_portable_nil()
            || payload.is_portable_empty_tuple()
            || payload.as_portable_small().is_some()
            || payload.as_portable_atom().is_some())
    {
        // Admit the only new atom before publishing the timer. All message
        // identities are already qualified, and no compound encoding can fail.
        state
            .atom_table()
            .intern("timeout")
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        return Ok(dreamvm_timer::SelectedTimerMessage::DeferredTimeout {
            envelope_ref: timer_ref.clone(),
            message: payload,
        });
    }
    Ok(dreamvm_timer::SelectedTimerMessage::Term(
        if kind == dreamvm_timer::DeliveryKind::Wrapped {
            // OTP erl_hl_timer.c seals {timeout, Ref, Msg} before creating
            // the timer. The detached source retains the exact application
            // graph; this private same-VM build cannot move resident roots.
            let recipe = match dreamvm_nif::EncodeRecipe::try_from_owned((
                erly_symbols::Atom::known("timeout"),
                timer_ref,
                payload,
            )) {
                Ok(recipe) => recipe,
                Err(failure) => {
                    for role in failure.owned_roles {
                        if let Some(incident) = retire_selected_send_values(role) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    if let Some(incident) = retire_selected_send_values(failure.source.2) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                }
            };
            let (owned, plan) = recipe.into_parts();
            match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                state.term_domain_lease(),
                owned,
                plan,
                |atom: erly_symbols::Atom| state.atom_table().intern(atom.as_str()),
            ) {
                Ok((payload, retirement_incident)) => {
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "start-timer-envelope",
                    );
                    payload
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    // This synchronous BIF terminal consumes precommit
                    // refusal; no timer or return reference is published.
                    for role in owned {
                        if let Some(incident) = retire_selected_send_values(role) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    if let Some(incident) = retire_selected_send_values(plan) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                }) => {
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "start-timer-envelope",
                    );
                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                }
            }
        } else {
            payload
        },
    ))
}

/// One selected timer removed from the wheel but not yet fully settled.
///
/// The wrapper catches hostile owner retirement on scheduler teardown. The
/// inner state advances monotonically from the exact fired value to one common
/// prepared resident delivery, so a capacity refusal never overtakes the next
/// due timer or repeats fire-time registered-name lookup.
pub(crate) struct PendingSelectedTimerDelivery {
    state: Option<PendingSelectedTimerDeliveryState>,
}

pub(crate) enum PendingSelectedTimerDeliveryState {
    Due {
        destination: dreamvm_timer::SelectedTimerDestination,
        payload: Option<dreamvm_timer::SelectedTimerMessage>,
        timer_ref: DreamRef,
        kind: dreamvm_timer::DeliveryKind,
    },
    Resolved {
        target: DreamPid,
        payload: dreamvm_timer::SelectedTimerMessage,
    },
    Routed {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        message: dreamvm_process::ResidentStagedMessage,
    },
    Prepared(dreamvm_process::PreparedResidentSignalDelivery),
}

impl PendingSelectedTimerDelivery {
    fn new(fired: dreamvm_timer::FiredTimer) -> Self {
        let (destination, payload, timer_ref, kind) = fired.into_parts();
        Self {
            state: Some(PendingSelectedTimerDeliveryState::Due {
                destination,
                payload,
                timer_ref,
                kind,
            }),
        }
    }

    fn take(&mut self) -> PendingSelectedTimerDeliveryState {
        self.state
            .take()
            .expect("a selected fired timer retains one exact settlement state")
    }

    fn restore(&mut self, state: PendingSelectedTimerDeliveryState) {
        debug_assert!(self.state.is_none());
        self.state = Some(state);
    }
}

impl Drop for PendingSelectedTimerDelivery {
    fn drop(&mut self) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(self.state.take());
        })) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// One fully built native-host timer held off-wheel until its FIFO-ordered
/// commit operation arrives.
pub(crate) struct PreparedSelectedNativeTimer {
    owner: DreamPid,
    generation: DirectoryGeneration,
    timer_ref: DreamRef,
    deadline: u64,
    destination: dreamvm_timer::SelectedTimerDestination,
    payload: Option<OwnedTerm>,
    kind: dreamvm_timer::DeliveryKind,
}

/// Scalar ownership index for a selected native timer already published to
/// the scheduler wheel.
pub(crate) struct SelectedNativeTimerOwner {
    pub(crate) owner: DreamPid,
    pub(crate) generation: DirectoryGeneration,
    pub(crate) timer_ref: DreamRef,
}

impl PreparedSelectedNativeTimer {
    fn into_parts(
        mut self,
    ) -> (
        DreamPid,
        DirectoryGeneration,
        DreamRef,
        u64,
        dreamvm_timer::SelectedTimerDestination,
        OwnedTerm,
        dreamvm_timer::DeliveryKind,
    ) {
        let payload = self
            .payload
            .take()
            .expect("a prepared native timer owns one exact payload");
        (
            self.owner.clone(),
            self.generation,
            self.timer_ref.clone(),
            self.deadline,
            self.destination.clone(),
            payload,
            self.kind,
        )
    }
}

impl Drop for PreparedSelectedNativeTimer {
    fn drop(&mut self) {
        if let Some(payload) = self.payload.take()
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

impl ProcessKernel {
    /// Forward a substrate timer operation to the scheduler that owns its
    /// wheel. Returns `None` after a successful forward and the original value
    /// when this scheduler should apply it locally.
    pub(crate) fn route_substrate_timer_op(&self, op: HostOp) -> Option<HostOp> {
        let Some(router) = &self.host_op_router else {
            return Some(op);
        };
        let requested_home = match &op {
            HostOp::ArmSubstrateTimer { owner, .. } => Some((router.home_of)(owner)),
            HostOp::CancelSubstrateTimer { ref_, .. } => {
                Some(dreamvm_timer::arming_home_of_ref(ref_).unwrap_or(0))
            }
            _ => return Some(op),
        };
        let Some(home) = requested_home.filter(|home| *home != router.home) else {
            return Some(op);
        };
        let Some(sender) = router.senders.get(home) else {
            return Some(op);
        };

        if let Err(rejected) = sender.send_recovering(op) {
            return Some(rejected.into_op());
        }
        if let Some(notify) = router.notifies.get(home) {
            notify.notify_one();
        }
        None
    }

    /// Retain one generation-bound native timer source at the HostOp FIFO
    /// cutoff. The deadline and local destination are frozen before semantic
    /// preparation so retries cannot observe a later clock or name shape.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn accept_selected_native_timer_source(
        &mut self,
        owner: DreamPid,
        generation: DirectoryGeneration,
        timer_ref: DreamRef,
        destination: SelectedNativeTimerDestination,
        after_ms: u64,
        source: SelectedHostSendSource,
        wrapped: bool,
        deferred: bool,
        ack: Option<ProcessEffectAck>,
    ) {
        let destination = match destination {
            SelectedNativeTimerDestination::Pid(pid)
                if pid.local_parts(self.state().identity_domain()).is_some() =>
            {
                dreamvm_timer::SelectedTimerDestination::Pid(pid)
            }
            SelectedNativeTimerDestination::Name(name) => {
                dreamvm_timer::SelectedTimerDestination::Name(name)
            }
            SelectedNativeTimerDestination::Pid(_) => {
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::UnroutableDestination));
                }
                if let Some(incident) = source.retire_with_incident() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return;
            }
        };
        // The canonical live generation includes a moving or sibling owner.
        // This accepted source owns only detached payloads; its original wheel
        // remains the arming and cancellation authority after process movement.
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(&owner)
            != Some(generation)
            || timer_ref
                .local_parts(self.state().identity_domain())
                .is_none()
            || self.selected_host_op_cutoff_active()
        {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            if let Some(incident) = source.retire_with_incident() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        }
        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
            from: owner,
            purpose: PendingSelectedHostPublicationPurpose::NativeTimer {
                generation,
                timer_ref,
                destination,
                deadline: dreamvm_timer::now_ms().saturating_add(after_ms),
                kind: if wrapped {
                    dreamvm_timer::DeliveryKind::Wrapped
                } else {
                    dreamvm_timer::DeliveryKind::Bare
                },
                deferred,
                ack,
            },
            state: PendingSelectedOffVmSendState::Semantic(source),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_selected_native_timer(
        &mut self,
        owner: DreamPid,
        generation: DirectoryGeneration,
        timer_ref: DreamRef,
        destination: dreamvm_timer::SelectedTimerDestination,
        deadline: u64,
        kind: dreamvm_timer::DeliveryKind,
        deferred: bool,
        ack: Option<ProcessEffectAck>,
        payload: OwnedTerm,
    ) -> bool {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(&owner)
            != Some(generation)
        {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        }
        if deferred {
            if self.prepared_selected_native_timers.try_reserve(1).is_err() {
                self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
                    from: owner,
                    purpose: PendingSelectedHostPublicationPurpose::NativeTimer {
                        generation,
                        timer_ref,
                        destination,
                        deadline,
                        kind,
                        deferred,
                        ack,
                    },
                    state: PendingSelectedOffVmSendState::Owned(payload),
                });
                return true;
            }
            self.prepared_selected_native_timers
                .push(PreparedSelectedNativeTimer {
                    owner,
                    generation,
                    timer_ref,
                    deadline,
                    destination,
                    payload: Some(payload),
                    kind,
                });
            if let Some(ack) = ack {
                ack.complete(Ok(ProcessEffectOutcome::Done));
            }
            return true;
        }

        if self.selected_native_timer_owners.try_reserve(1).is_err()
            || self.state.reserve_selected_timer_insertion().is_err()
        {
            self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
                from: owner,
                purpose: PendingSelectedHostPublicationPurpose::NativeTimer {
                    generation,
                    timer_ref,
                    destination,
                    deadline,
                    kind,
                    deferred,
                    ack,
                },
                state: PendingSelectedOffVmSendState::Owned(payload),
            });
            return true;
        }
        match self.state.commit_selected_timer(
            timer_ref.clone(),
            deadline,
            destination,
            payload,
            kind,
        ) {
            Ok(()) => {
                self.selected_native_timer_owners
                    .push(SelectedNativeTimerOwner {
                        owner,
                        generation,
                        timer_ref,
                    });
                if let Some(ack) = ack {
                    ack.complete(Ok(ProcessEffectOutcome::Done));
                }
            }
            Err((_timer_ref, _destination, payload)) => {
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::EncodingUnavailable));
                }
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        true
    }

    /// Move one prepared timer back to the FIFO cutoff for allocation-free
    /// wheel publication.
    pub(crate) fn commit_selected_native_timer(
        &mut self,
        owner: DreamPid,
        generation: DirectoryGeneration,
        timer_ref: DreamRef,
    ) {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(&owner)
            != Some(generation)
        {
            return;
        }
        let Some(index) = self
            .prepared_selected_native_timers
            .iter()
            .position(|timer| {
                timer.owner == owner
                    && timer.generation == generation
                    && timer.timer_ref == timer_ref
            })
        else {
            return;
        };
        let prepared = self.prepared_selected_native_timers.remove(index);
        let (owner, generation, timer_ref, deadline, destination, payload, kind) =
            prepared.into_parts();
        debug_assert!(self.pending_selected_off_vm_send.is_none());
        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
            from: owner,
            purpose: PendingSelectedHostPublicationPurpose::NativeTimer {
                generation,
                timer_ref,
                destination,
                deadline,
                kind,
                deferred: false,
                ack: None,
            },
            state: PendingSelectedOffVmSendState::Owned(payload),
        });
    }

    /// Read or cancel one generation-bound native timer, including a payload
    /// which is prepared but not yet published to the wheel.
    pub(crate) fn access_selected_native_timer(
        &mut self,
        owner: DreamPid,
        generation: DirectoryGeneration,
        timer_ref: DreamRef,
        cancel: bool,
        ack: Option<ProcessEffectAck>,
    ) {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(&owner)
            != Some(generation)
        {
            if let Some(ack) = ack {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            return;
        }
        self.access_selected_native_timer_admitted(owner, generation, timer_ref, cancel, ack);
    }

    pub(crate) fn access_selected_native_timer_admitted(
        &mut self,
        owner: DreamPid,
        generation: DirectoryGeneration,
        timer_ref: DreamRef,
        cancel: bool,
        ack: Option<ProcessEffectAck>,
    ) {
        let prepared_index = self
            .prepared_selected_native_timers
            .iter()
            .position(|timer| {
                timer.owner == owner
                    && timer.generation == generation
                    && timer.timer_ref == timer_ref
            });
        let remaining = prepared_index.map_or_else(
            || self.state.access_native_timer(&timer_ref, cancel),
            |index| {
                let remaining = self.prepared_selected_native_timers[index]
                    .deadline
                    .saturating_sub(dreamvm_timer::now_ms());
                if cancel {
                    drop(self.prepared_selected_native_timers.remove(index));
                }
                Some(remaining)
            },
        );
        if cancel && remaining.is_some() {
            self.selected_native_timer_owners
                .retain(|timer| timer.timer_ref != timer_ref);
        }
        if let Some(ack) = ack {
            ack.complete(Ok(ProcessEffectOutcome::TimerAccess(remaining)));
        }
    }

    pub(crate) fn forget_selected_native_timer_owner(&mut self, timer_ref: &DreamRef) {
        self.selected_native_timer_owners
            .retain(|timer| timer.timer_ref != *timer_ref);
    }

    /// Retire every native timer state owned by one disappearing process
    /// generation. Published wheel payloads are cancelled under destructor
    /// containment; prepared and in-flight owners never escape their wrappers.
    pub(crate) fn retire_selected_native_timers_for(
        &mut self,
        owner: &DreamPid,
        generation: DirectoryGeneration,
    ) {
        if self
            .pending_selected_off_vm_send
            .as_ref()
            .is_some_and(|pending| {
                pending.from == *owner
                    && matches!(
                        &pending.purpose,
                        PendingSelectedHostPublicationPurpose::NativeTimer {
                            generation: pending_generation,
                            ..
                        } if *pending_generation == generation
                    )
            })
        {
            let pending = self
                .pending_selected_off_vm_send
                .take()
                .expect("a matched native timer retains its FIFO owner");
            if let PendingSelectedHostPublicationPurpose::NativeTimer { ack: Some(ack), .. } =
                pending.purpose
            {
                ack.complete(Err(ProcessEffectError::ProcessGone));
            }
            match pending.state {
                PendingSelectedOffVmSendState::Semantic(source) => {
                    if let Some(incident) = source.retire_with_incident() {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                PendingSelectedOffVmSendState::Build { owned, plan, .. } => {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop((owned, plan));
                        }))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                PendingSelectedOffVmSendState::Owned(payload)
                | PendingSelectedOffVmSendState::NativeTimerWrap(payload) => {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
        }
        self.prepared_selected_native_timers
            .retain(|timer| timer.owner != *owner || timer.generation != generation);
        let mut index = 0;
        while index < self.selected_native_timer_owners.len() {
            if self.selected_native_timer_owners[index].owner != *owner
                || self.selected_native_timer_owners[index].generation != generation
            {
                index += 1;
                continue;
            }
            let timer = self.selected_native_timer_owners.swap_remove(index);
            if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = self.state.access_native_timer(&timer.timer_ref, true);
            })) {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }

    /// Install one selected substrate timer from an already canonical payload.
    pub(crate) fn arm_selected_substrate_timer(
        &mut self,
        destination: DreamPid,
        delay_ms: u64,
        payload: dreamvm_term::OwnedTerm,
        wrapped: bool,
    ) -> Option<DreamRef> {
        let timer_ref = self.state.reserve_selected_timer_ref();
        if self.state.reserve_selected_timer_insertion().is_err() {
            drop(payload);
            return None;
        }
        let deadline = dreamvm_timer::now_ms().saturating_add(delay_ms);
        let payload = if wrapped {
            // OTP erl_hl_timer.c publishes {timeout, Ref, Msg}. Native
            // receive-timeout arbitration consumes this same envelope.
            let recipe = match dreamvm_nif::EncodeRecipe::try_from_owned((
                erly_symbols::Atom::known("timeout"),
                &timer_ref,
                payload,
            )) {
                Ok(recipe) => recipe,
                Err(failure) => {
                    for role in failure.owned_roles {
                        if let Some(incident) = retire_selected_send_values(role) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    if let Some(incident) = retire_selected_send_values(failure.source.2) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return None;
                }
            };
            let (owned, plan) = recipe.into_parts();
            match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                self.state.term_domain_lease(),
                owned,
                plan,
                |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
            ) {
                Ok((payload, retirement_incident)) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::substrate_timer",
                            "selected timer envelope retirement contained a panic"
                        );
                    }
                    payload
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }) => {
                    for role in owned {
                        if let Some(incident) = retire_selected_send_values(role) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    if let Some(incident) = retire_selected_send_values(plan) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return None;
                }
                Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                }) => {
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::substrate_timer",
                            "selected timer envelope publication contained a panic"
                        );
                    }
                    return None;
                }
            }
        } else {
            payload
        };
        let kind = if wrapped {
            dreamvm_timer::DeliveryKind::Wrapped
        } else {
            dreamvm_timer::DeliveryKind::Bare
        };
        match self.state.commit_selected_timer(
            timer_ref.clone(),
            deadline,
            dreamvm_timer::SelectedTimerDestination::Pid(destination),
            payload,
            kind,
        ) {
            Ok(()) => Some(timer_ref),
            Err((_timer_ref, _destination, payload)) => {
                drop(payload);
                None
            }
        }
    }

    // -----------------------------------------------------------------------
    // Timers
    //
    // These need no new store primitive. They are compositions whose ORDER is
    // load-bearing: the wheel is armed before the minted ref is retained on
    // the resident, so a resident that vanished in between leaves a lazy
    // tombstone rather than a retained ref for a timer that was never armed.
    // -----------------------------------------------------------------------

    /// Advance a bounded FIFO cohort through the common resident delivery.
    ///
    /// OTP-29.0.5 time.c gives wheel bumping 10000 work units and charges
    /// 100 per timeout. Keep the same timeout bound without retaining a batch
    /// of removed sources: each head commits before taking its successor.
    pub(crate) fn expire_timers(&mut self, now: u64) -> usize {
        let mut attempted = 0;
        for _ in 0..100 {
            let count = self.expire_next_timer(now);
            attempted += count;
            if count == 0 || self.pending_selected_timer_delivery.is_some() {
                break;
            }
        }
        attempted
    }

    /// Advance one selected fired timer through the common resident delivery.
    ///
    /// The wheel yields only its FIFO head. Once removed, that exact head stays
    /// here across every allocation refusal, which prevents a later equal-time
    /// timer from overtaking it. Registered names resolve once at the first
    /// fire-time pass. A prepared route and message then retain that result
    /// without a second registry read.
    fn expire_next_timer(&mut self, now: u64) -> usize {
        fn retire_contained<T>(source: T) {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }

        let mut pending = match self.pending_selected_timer_delivery.take() {
            Some(pending) => pending,
            None => {
                let Some(fired) = self.state_mut().take_next_expired_timer(now) else {
                    return 0;
                };
                PendingSelectedTimerDelivery::new(fired)
            }
        };

        loop {
            match pending.take() {
                PendingSelectedTimerDeliveryState::Due {
                    destination,
                    payload,
                    timer_ref,
                    kind,
                } => match kind {
                    dreamvm_timer::DeliveryKind::ReceiveTimeout => {
                        let dreamvm_timer::SelectedTimerDestination::Pid(target) = destination
                        else {
                            if let Some(payload) = payload {
                                retire_contained(payload);
                            }
                            return 1;
                        };
                        if !self.settle_selected_receive_timeout(&target, &timer_ref) {
                            pending.restore(PendingSelectedTimerDeliveryState::Due {
                                destination: dreamvm_timer::SelectedTimerDestination::Pid(target),
                                payload,
                                timer_ref,
                                kind,
                            });
                            self.pending_selected_timer_delivery = Some(pending);
                            return 1;
                        }
                        if let Some(payload) = payload {
                            retire_contained(payload);
                        }
                        return 1;
                    }
                    dreamvm_timer::DeliveryKind::FiberWake => {
                        let dreamvm_timer::SelectedTimerDestination::Pid(target) = destination
                        else {
                            if let Some(payload) = payload {
                                retire_contained(payload);
                            }
                            return 1;
                        };
                        if !self.settle_selected_fiber_wake(&target, &timer_ref) {
                            pending.restore(PendingSelectedTimerDeliveryState::Due {
                                destination: dreamvm_timer::SelectedTimerDestination::Pid(target),
                                payload,
                                timer_ref,
                                kind,
                            });
                            self.pending_selected_timer_delivery = Some(pending);
                            return 1;
                        }
                        if let Some(payload) = payload {
                            retire_contained(payload);
                        }
                        return 1;
                    }
                    dreamvm_timer::DeliveryKind::AwaitTimeout => {
                        let dreamvm_timer::SelectedTimerDestination::Pid(target) = destination
                        else {
                            if let Some(payload) = payload {
                                retire_contained(payload);
                            }
                            return 1;
                        };
                        if !self.settle_selected_mailbox_await_timeout(&target, &timer_ref) {
                            pending.restore(PendingSelectedTimerDeliveryState::Due {
                                destination: dreamvm_timer::SelectedTimerDestination::Pid(target),
                                payload,
                                timer_ref,
                                kind,
                            });
                            self.pending_selected_timer_delivery = Some(pending);
                            return 1;
                        }
                        if let Some(payload) = payload {
                            retire_contained(payload);
                        }
                        return 1;
                    }
                    dreamvm_timer::DeliveryKind::Wrapped | dreamvm_timer::DeliveryKind::Bare => {
                        self.forget_selected_native_timer_owner(&timer_ref);
                        let Some(payload) = payload else {
                            return 1;
                        };
                        let target = match destination {
                            dreamvm_timer::SelectedTimerDestination::Pid(target) => Some(target),
                            dreamvm_timer::SelectedTimerDestination::Name(name) => self
                                .services
                                .whereis_name(&AtomIndex::pack(name, 0, 0))
                                .and_then(|registered| match registered {
                                    RegName::Pid(target) => Some(target),
                                    RegName::Port(_) => None,
                                }),
                        };
                        let Some(target) = target else {
                            retire_contained(payload);
                            return 1;
                        };
                        pending.restore(PendingSelectedTimerDeliveryState::Resolved {
                            target,
                            payload,
                        });
                    }
                },
                PendingSelectedTimerDeliveryState::Resolved { target, payload } => {
                    let route = match self.state.prepare_resident_delivery_route(&target) {
                        Ok(Some(route)) => route,
                        Ok(None) => {
                            retire_contained(payload);
                            return 1;
                        }
                        Err(()) => {
                            pending.restore(PendingSelectedTimerDeliveryState::Resolved {
                                target,
                                payload,
                            });
                            self.pending_selected_timer_delivery = Some(pending);
                            return 1;
                        }
                    };
                    let message =
                        match dreamvm_process::ResidentStagedMessage::try_from_selected_timer_payload(
                            payload,
                        ) {
                            Ok(message) => message,
                            Err(payload) => {
                                pending.restore(PendingSelectedTimerDeliveryState::Resolved {
                                    target,
                                    payload,
                                });
                                self.pending_selected_timer_delivery = Some(pending);
                                return 1;
                            }
                        };
                    pending.restore(PendingSelectedTimerDeliveryState::Routed { route, message });
                }
                PendingSelectedTimerDeliveryState::Routed { route, message } => {
                    match route.prepare_user_message_recover(message) {
                        Ok(delivery) => {
                            pending.restore(PendingSelectedTimerDeliveryState::Prepared(delivery))
                        }
                        Err((route, message)) => {
                            pending.restore(PendingSelectedTimerDeliveryState::Routed {
                                route,
                                message,
                            });
                            self.pending_selected_timer_delivery = Some(pending);
                            return 1;
                        }
                    }
                }
                PendingSelectedTimerDeliveryState::Prepared(delivery) => {
                    if let Err(incident) = self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    }) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return 1;
                }
            }
        }
    }

    pub(crate) fn route_selected_resident_timer_expiry(
        &self,
        target: &DreamPid,
        control: impl FnOnce() -> dreamvm_resources::cross_sched::CrossSchedSignal,
    ) -> Option<bool> {
        match self.state.pid_directory_handle().resolve_route(target) {
            Ok(route) => match route.state() {
                dreamvm_process::ResolvedPidRouteState::Moving { .. } => return Some(false),
                dreamvm_process::ResolvedPidRouteState::PendingSpawn { home }
                | dreamvm_process::ResolvedPidRouteState::Active { home } => {
                    if self
                        .state
                        .cross_sched_home()
                        .is_some_and(|local| local != home)
                    {
                        return Some(
                            self.state
                                .route_control_to_home_recovering(home, control())
                                .is_ok(),
                        );
                    }
                }
            },
            Err(dreamvm_process::PidMigrationError::RoutesDisabled) => {}
            Err(
                dreamvm_process::PidMigrationError::NotLive
                | dreamvm_process::PidMigrationError::StaleGeneration
                | dreamvm_process::PidMigrationError::ForeignPid,
            ) => return Some(true),
            Err(_) => return Some(false),
        }
        None
    }

    pub(crate) fn settle_selected_receive_timeout(
        &mut self,
        target: &DreamPid,
        timer_ref: &DreamRef,
    ) -> bool {
        if let Some(settled) = self.route_selected_resident_timer_expiry(target, || {
            dreamvm_resources::cross_sched::CrossSchedSignal::SelectedReceiveTimeout {
                target: target.clone(),
                timer_ref: timer_ref.clone(),
            }
        }) {
            return settled;
        }
        let present = self.contains_resident(target);
        match self.with_rescheduled_resident_mut(target, |process| {
            if process.receive_timer.as_ref() != Some(timer_ref) {
                return;
            }
            process.receive_timer = None;
            process.receive_timed_out = process.receive_timeout_ip.take();
            if process.wake_eligible() {
                process.status = ProcessStatus::Runnable;
            }
        }) {
            Some(()) => true,
            None => !present,
        }
    }

    /// Whether one removed selected timer still owns the FIFO delivery head.
    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_selected_timer_delivery(&self) -> bool {
        self.pending_selected_timer_delivery.is_some()
    }

    /// Arm one resident's `receive ... after` timer and retain its resume IP.
    #[cfg(feature = "beam")]
    pub(crate) fn arm_receive_timer(&mut self, pid: &DreamPid, deadline: u64, resume_ip: usize) {
        self.with_resident_owner(|owner| owner.arm_receive_timer(pid, deadline, resume_ip));
    }

    /// Take the post-`receive` resume IP a fired receive timer left behind.
    ///
    /// A plain resident write: `Some(ip)` only when `expire_timers` recorded a
    /// timeout, and taking it makes a later wakeup drain idempotent.
    #[cfg(feature = "beam")]
    pub(crate) fn take_receive_timeout_resume_ip(&mut self, pid: &DreamPid) -> Option<usize> {
        self.with_resident_mut(pid, |process| process.receive_timed_out.take())
            .flatten()
    }

    /// Prepare due correction and publish its exact notification cohort before
    /// another scheduler can admit a later offset update.
    #[cfg(feature = "beam")]
    pub(crate) fn service_vm_clock_correction(&mut self) -> Result<(), ()> {
        let vm = self.vm_registries.as_ref().ok_or(())?;
        // Synthetic time advances only through its original test controls.
        // Host correction must not make a frozen VM poll or change its epoch.
        if vm.virtual_clock.is_enabled() {
            return Ok(());
        }
        let Some(update) = vm.clock.prepare_update().map_err(|_| ())? else {
            return Ok(());
        };
        let vm = Arc::clone(vm);
        self.with_resident_owner(|owner| {
            let prepared = prepare_clock_offset_notifications(owner, &vm, update.offset_change())?;
            let mut deferred = Vec::new();
            if deferred
                .try_reserve_exact(prepared.deliveries.len())
                .is_err()
            {
                if let Some(incident) = retire_selected_send_values(prepared) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(());
            }
            let cohort = vm.clock_monitors.lock();
            if cohort.generation() != prepared.generation {
                drop(cohort);
                if let Some(incident) = retire_selected_send_values(prepared) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(());
            }
            let clock = match vm.clock.admit(update) {
                Ok(clock) => clock,
                Err(_) => {
                    drop(cohort);
                    if let Some(incident) = retire_selected_send_values(prepared) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(());
                }
            };
            clock.commit();
            let mut remaining = prepared.deliveries.into_iter();
            let mut first_incident = None;
            for delivery in remaining.by_ref() {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    dreamvm_process::enqueue_prepared_time_offset_delivery(owner, delivery)
                })) {
                    Ok(delivery) => deferred.push(delivery),
                    Err(incident) => {
                        first_incident = Some(incident);
                        break;
                    }
                }
            }
            drop(cohort);
            for delivery in deferred {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    delivery.finish(owner)
                })) {
                    Ok(Ok(_)) => {}
                    Ok(Err(incident)) | Err(incident) => {
                        retain_first_panic(Err(incident), &mut first_incident);
                    }
                }
            }
            for delivery in remaining {
                if let Some(incident) = retire_selected_send_values(delivery) {
                    retain_first_panic(Err(incident), &mut first_incident);
                }
            }
            if let Some(incident) = first_incident {
                crate::host_attachment::retire_panic_contained(incident);
                tracing::error!(
                    "VM clock correction notification delivery incident contained: offset change error"
                );
                return Err(());
            }
            Ok(())
        })
    }
}

#[cfg(all(test, feature = "beam"))]
mod scalar_timer_tests {
    use super::*;

    #[test]
    fn due_timer_drain_is_a_bounded_fifo_cohort() {
        let mut scheduler =
            crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                .unwrap();
        let pid = scheduler.test_admit_resident(SpawnOpts::default());
        let mut refs = Vec::new();
        for index in 0..107 {
            let reference = scheduler.kernel.state.reserve_selected_timer_ref();
            scheduler
                .kernel
                .state
                .reserve_selected_timer_insertion()
                .unwrap();
            scheduler
                .kernel
                .state
                .commit_selected_timer(
                    reference.clone(),
                    100,
                    dreamvm_timer::SelectedTimerDestination::Pid(pid.clone()),
                    OwnedTerm::portable_small(index).unwrap(),
                    dreamvm_timer::DeliveryKind::Bare,
                )
                .unwrap();
            refs.push(reference);
        }
        assert_eq!(scheduler.test_expire_timers(100), 100);
        assert!(
            scheduler
                .kernel
                .state
                .timers()
                .read(&refs[100], 100)
                .is_some(),
            "the scheduler keeps a bounded expiry allowance"
        );
        assert_eq!(scheduler.test_expire_timers(100), 7);
        assert_eq!(scheduler.test_expire_timers(100), 0);
        for index in 0..107 {
            scheduler.test_drain_resident_signal_wakeups();
            let message = scheduler.test_take_mailbox_message(&pid).unwrap().unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(message).unwrap(),
                erly_etf::Term::SmallInteger(index)
            );
        }
    }

    #[test]
    fn scalar_timer_envelopes_build_in_recipient_and_keep_original_ref() {
        for kind in [
            dreamvm_timer::DeliveryKind::Wrapped,
            dreamvm_timer::DeliveryKind::Bare,
        ] {
            for (payload, expected) in [
                (OwnedTerm::portable_nil(), erly_etf::Term::Nil),
                (
                    OwnedTerm::portable_empty_tuple(),
                    erly_etf::Term::Tuple(vec![]),
                ),
                (
                    OwnedTerm::portable_small(42).unwrap(),
                    erly_etf::Term::SmallInteger(42),
                ),
                (
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("ok")),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("ok")),
                ),
            ] {
                let mut scheduler = crate::Scheduler::new(
                    AtomTable::default(),
                    dreamvm_bif_erlang::BifTable::new(),
                )
                .unwrap();
                let pid = scheduler.test_admit_resident(SpawnOpts::default());
                let reference = scheduler.kernel.state.reserve_selected_timer_ref();
                scheduler
                    .kernel
                    .state
                    .reserve_selected_timer_insertion()
                    .unwrap();
                let payload = build_selected_timer_payload(
                    &scheduler.kernel.state,
                    &reference,
                    payload,
                    kind,
                )
                .unwrap();
                assert_eq!(
                    matches!(
                        payload,
                        dreamvm_timer::SelectedTimerMessage::DeferredTimeout { .. }
                    ),
                    kind == dreamvm_timer::DeliveryKind::Wrapped
                );
                scheduler
                    .kernel
                    .state
                    .commit_selected_timer_message(
                        reference.clone(),
                        100,
                        dreamvm_timer::SelectedTimerDestination::Pid(pid.clone()),
                        payload,
                        kind,
                    )
                    .unwrap();
                let paused = scheduler
                    .kernel
                    .state
                    .timers_mut()
                    .take_selected_for_pause(&reference, &pid, 30)
                    .unwrap();
                scheduler
                    .kernel
                    .state
                    .reserve_selected_timer_insertion()
                    .unwrap();
                let replacement = scheduler
                    .kernel
                    .state
                    .timers_mut()
                    .commit_selected_rearm(paused, 1000)
                    .unwrap();
                assert_ne!(reference, replacement);
                assert_eq!(scheduler.test_expire_timers(1070), 1);
                let mut received = None;
                for _ in 0..64 {
                    scheduler.test_drain_resident_signal_wakeups();
                    match scheduler.test_take_mailbox_message(&pid) {
                        Ok(Some(message)) => {
                            received = Some(message);
                            break;
                        }
                        Ok(None) => {}
                        Err(
                            crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                            ),
                        ) => {}
                        Err(failure) => panic!("timer delivery failed: {failure:?}"),
                    }
                }
                let received =
                    dreamvm_etf::owned_to_etf(received.expect("one timer message")).unwrap();
                let expected = if kind == dreamvm_timer::DeliveryKind::Wrapped {
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(erly_symbols::Atom::known("timeout")),
                        erly_etf::Term::Reference(reference.to_erly()),
                        expected,
                    ])
                } else {
                    expected
                };
                assert_eq!(received, expected);
                assert!(scheduler.test_take_mailbox_message(&pid).unwrap().is_none());
            }
        }
    }
}
