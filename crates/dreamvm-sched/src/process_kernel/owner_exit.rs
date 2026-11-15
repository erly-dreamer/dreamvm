//! Owner exit: terminal custody, claims, close and their flight twins.

use crate::process_kernel::*;

/// External payload proven to match one exact resident terminal.
///
/// This enum is move-only because its host arm carries the store-minted proof
/// which authorizes one later detach. Production exit, halt, and owner-thread
/// shutdown all consume this proof through the common resident close tail.
pub(crate) enum PreparedTerminalAttachment {
    None,
    RustHost(PreparedHostTerminalAttachment),
    Fiber(FiberAttachmentKey),
}

/// Ordinary terminal metadata lives in its already admitted cleanup cohort.
pub(crate) struct PreparedResidentTerminal {
    pub(crate) cleanup: PreparedResidentTerminalCleanupOwner,
}

/// Exact prevalidation metadata, also carried inline by transient VM halt.
pub(crate) struct PreparedResidentTerminalRecord {
    pub(crate) pid: DreamPid,
    pub(crate) directory: dreamvm_process::DirectoryGeneration,
    pub(crate) attachment: PreparedTerminalAttachment,
    pub(crate) startup_selected: bool,
    #[cfg(feature = "beam")]
    pub(crate) birth_seq_trace_installed: bool,

    pub(crate) force_immediate: bool,
    pub(crate) host_exit_policy: crate::host_attachment::HostTerminalExitPolicy,

    pub(crate) absorb_holder_drop_panic: bool,
    #[cfg(feature = "beam")]
    pub(crate) port_signal_terminal: bool,
    #[cfg(feature = "beam")]
    pub(crate) exit_trace_snapshot_pending: bool,
    #[cfg(feature = "beam")]
    pub(crate) selected_prefix_drained: bool,
    #[cfg(feature = "beam")]
    schedule_exit_entry_published: bool,
    pub(crate) holder_drop_panic: Option<crate::host_attachment::HostPanic>,
}

/// One fallibly admitted cleanup cohort, moved unchanged through terminal retries.
pub(crate) struct PreparedResidentTerminalCleanupOwner {
    storage: allocator_api2::boxed::Box<
        [PreparedResidentTerminalCleanup; 1],
        dreamvm_alloc::OriginAllocator,
    >,
}

/// Preadmitted empty cleanup storage, before any terminal owns its fields.
///
/// This type exposes no field projection. A Task can retain this spare but
/// must consume it before terminal preparation populates the cleanup owner.
#[cfg(feature = "beam")]
pub(crate) struct TaskTerminalCleanupSpare {
    owner: PreparedResidentTerminalCleanupOwner,
}

#[cfg(feature = "beam")]
impl TaskTerminalCleanupSpare {
    pub(crate) fn try_new() -> Result<Self, ResidentTerminalPrepareError> {
        PreparedResidentTerminalCleanupOwner::try_new().map(|owner| Self { owner })
    }

    pub(crate) fn into_owner(self) -> PreparedResidentTerminalCleanupOwner {
        self.owner
    }
}

macro_rules! declare_terminal_cleanup {
    (
        common: {
            $(
                $(#[$c_meta:meta])*
                $c_vis:vis $c_field:ident: $c_ty:ty = $c_init:expr;
            )*
        }
        transferred: {
            $(#[$nif_meta:meta])*
            $nif_vis:vis $nif_init:ident: ($nif_res_ty:ty => $nif_flight_ty:ty);
            $(#[$ets_meta:meta])*
            $ets_vis:vis $ets_clear:ident: ($ets_res_ty:ty => $ets_flight_ty:ty);
            $(#[$trace_meta:meta])*
            $trace_vis:vis $trace_callback:ident: ($trace_res_ty:ty => $trace_flight_ty:ty);
            $(#[$active_meta:meta])*
            $active_vis:vis $active_completion:ident: ($active_res_ty:ty => $active_flight_ty:ty);
        }
    ) => {
        pub(crate) struct PreparedResidentTerminalCleanupCold {
            $(
                $(#[$c_meta])*
                $c_vis $c_field: $c_ty,
            )*
        }

        impl PreparedResidentTerminalCleanupCold {
            fn empty() -> Self {
                Self {
                    $(
                        $(#[$c_meta])*
                        $c_field: $c_init,
                    )*
                }
            }

            #[cfg(feature = "beam")]
            fn is_empty_except_record(&self) -> bool {
                self.classic_exit.is_empty()
                    && self.trace_lifecycle.is_none()
                    && self.record.is_some()
                    && self.halted_reason_retirement.is_none()
                    && self.close_state.is_none()
                    && self.owner_exit.is_none()
                    && self.live_panic_retirement.is_none()
                    && self.birth_plan_retirement.is_none()
                    && self.ets_fixation_exit.is_empty()
                    && self.native_apply_ack.is_none()
                    && self.native_apply_incident.is_none()
                    && self.active_reason_replacement.is_none()
                    && self.active_reason_retirement.is_none()
                    && self.active_status_replacement.is_none()
                    && self.exit_traces.is_empty()
            }
        }

        pub(crate) struct PreparedResidentTerminalCleanup {
            cold: Option<
                allocator_api2::boxed::Box<
                    [PreparedResidentTerminalCleanupCold; 1],
                    dreamvm_alloc::OriginAllocator,
                >,
            >,
            $(#[$nif_meta])*
            $nif_init: Option<
                allocator_api2::boxed::Box<
                    [$nif_res_ty; 1],
                    dreamvm_alloc::OriginAllocator,
                >,
            >,
            $(#[$ets_meta])*
            $ets_vis $ets_clear: $ets_res_ty,
            $(#[$trace_meta])*
            $trace_vis $trace_callback: $trace_res_ty,
            $(#[$active_meta])*
            $active_completion: Option<
                allocator_api2::boxed::Box<
                    [$active_res_ty; 1],
                    dreamvm_alloc::OriginAllocator,
                >,
            >,
        }

        #[cfg(feature = "beam")]
        pub(crate) struct PreparedTerminalCleanupFlight {
            cold: Option<
                allocator_api2::boxed::Box<
                    [PreparedResidentTerminalCleanupCold; 1],
                    dreamvm_alloc::OriginAllocator,
                >,
            >,
            $(#[$nif_meta])*
            $nif_init: Option<
                allocator_api2::boxed::Box<
                    [$nif_flight_ty; 1],
                    dreamvm_alloc::OriginAllocator,
                >,
            >,
            $(#[$ets_meta])*
            $ets_clear: $ets_flight_ty,
            $(#[$trace_meta])*
            $trace_callback: $trace_flight_ty,
            $(#[$active_meta])*
            $active_completion: Option<
                allocator_api2::boxed::Box<
                    [$active_flight_ty; 1],
                    dreamvm_alloc::OriginAllocator,
                >,
            >,
        }

        #[cfg(feature = "beam")]
        const _: () = assert!(
            std::mem::size_of::<PreparedResidentTerminalCleanup>() <= 384
                && std::mem::size_of::<PreparedTerminalCleanupFlight>() <= 384
        );

        impl PreparedResidentTerminalCleanup {
            fn empty() -> Self {
                Self {
                    cold: None,
                    $(#[$nif_meta])*
                    $nif_init: None,
                    $(#[$ets_meta])*
                    $ets_clear: None,
                    $(#[$trace_meta])*
                    $trace_callback: None,
                    $(#[$active_meta])*
                    $active_completion: None,
                }
            }

            fn try_new_owned() -> Result<Self, ResidentTerminalPrepareError> {
                let cold = allocator_api2::boxed::Box::try_new_in(
                    [PreparedResidentTerminalCleanupCold::empty()],
                    dreamvm_alloc::capture_allocator(),
                )
                .map_err(|_| ResidentTerminalPrepareError::CleanupAllocation)?;
                #[cfg(feature = "beam")]
                let $nif_init = allocator_api2::boxed::Box::try_new_in(
                    [None],
                    dreamvm_alloc::capture_allocator(),
                )
                .map_err(|_| ResidentTerminalPrepareError::CleanupAllocation)?;
                #[cfg(feature = "beam")]
                let $active_completion = allocator_api2::boxed::Box::try_new_in(
                    [None],
                    dreamvm_alloc::capture_allocator(),
                )
                .map_err(|_| ResidentTerminalPrepareError::CleanupAllocation)?;
                Ok(Self {
                    cold: Some(cold),
                    $(#[$nif_meta])*
                    $nif_init: Some($nif_init),
                    $(#[$ets_meta])*
                    $ets_clear: None,
                    $(#[$trace_meta])*
                    $trace_callback: None,
                    $(#[$active_meta])*
                    $active_completion: Some($active_completion),
                })
            }
        }

        impl std::ops::Deref for PreparedResidentTerminalCleanup {
            type Target = PreparedResidentTerminalCleanupCold;

            fn deref(&self) -> &Self::Target {
                let [cold] = self
                    .cold
                    .as_deref()
                    .expect("owned terminal cleanup retains cold storage");
                cold
            }
        }

        impl std::ops::DerefMut for PreparedResidentTerminalCleanup {
            fn deref_mut(&mut self) -> &mut Self::Target {
                let [cold] = self
                    .cold
                    .as_deref_mut()
                    .expect("owned terminal cleanup retains cold storage");
                cold
            }
        }

        #[cfg(feature = "beam")]
        impl PreparedResidentTerminalCleanup {
            fn into_terminal_owner_transfer(
                self,
                storage: PreparedTerminalStateForward,
                inverse: &mut PreparedTerminalStateInverse,
            ) -> PreparedTerminalCleanupFlight {
                let Self {
                    cold,
                    $(#[$nif_meta])*
                    $nif_init,
                    $(#[$ets_meta])*
                    $ets_clear,
                    $(#[$trace_meta])*
                    $trace_callback,
                    $(#[$active_meta])*
                    $active_completion,
                } = self;
                let PreparedTerminalStateForward {
                    code,
                    code_box,
                    ets,
                    materialization,
                    active_completion_box,
                } = storage;
                let $nif_init = match ($nif_init, code, code_box) {
                    (Some(mut owner_box), Some(storage), Some(mut flight_box)) => {
                        let owner = owner_box[0]
                            .take()
                            .expect("code retirement box retains its admitted owner");
                        inverse.code_box = Some(owner_box);
                        flight_box[0] = Some(owner.into_prepared_owner_transfer(storage));
                        Some(flight_box)
                    }
                    (Some(owner_box), None, None) => {
                        debug_assert!(owner_box[0].is_none());
                        inverse.code_box = Some(owner_box);
                        None
                    }
                    (None, None, None) => None,
                    _ => panic!("original code retirement and admitted forward must match"),
                };
                let $ets_clear = match ($ets_clear, ets) {
                    (Some(owner), Some(storage)) => {
                        Some(owner.into_prepared_owner_transfer(storage))
                    }
                    (None, None) => None,
                    _ => panic!("original ETS retirement and admitted forward must match"),
                };
                let $trace_callback = match ($trace_callback, materialization) {
                    (Some(owner), Some(storage)) => {
                        let (flight, original_inverse) =
                            owner.into_prepared_owner_transfer(storage);
                        inverse.materialization = Some(original_inverse);
                        Some(flight)
                    }
                    (None, None) => None,
                    _ => panic!("original materialization and admitted forward must match"),
                };
                let $active_completion = match ($active_completion, active_completion_box) {
                    (Some(mut completion_box), Some(mut flight_box)) => {
                        let completion = completion_box[0]
                            .take()
                            .expect("active completion box retains its completion");
                        inverse.active_completion_box = Some(completion_box);
                        flight_box[0] = Some(completion.into_owner_transfer());
                        Some(flight_box)
                    }
                    (Some(completion_box), None) => {
                        debug_assert!(completion_box[0].is_none());
                        inverse.active_completion_box = Some(completion_box);
                        None
                    }
                    (None, None) => None,
                    _ => panic!("original active completion and admitted forward must match"),
                };
                PreparedTerminalCleanupFlight {
                    cold,
                    $(#[$nif_meta])*
                    $nif_init,
                    $(#[$ets_meta])*
                    $ets_clear,
                    $(#[$trace_meta])*
                    $trace_callback,
                    $(#[$active_meta])*
                    $active_completion,
                }
            }
        }

        #[cfg(feature = "beam")]
        impl PreparedTerminalCleanupFlight {
            fn into_terminal_owner_restore(
                self,
                storage: PreparedTerminalStateInverse,
            ) -> PreparedResidentTerminalCleanup {
                let Self {
                    cold,
                    $(#[$nif_meta])*
                    $nif_init,
                    $(#[$ets_meta])*
                    $ets_clear,
                    $(#[$trace_meta])*
                    $trace_callback,
                    $(#[$active_meta])*
                    $active_completion,
                } = self;
                let PreparedTerminalStateInverse {
                    code,
                    code_box,
                    ets,
                    materialization,
                    active_completion_box,
                } = storage;
                let $nif_init = match ($nif_init, code, code_box) {
                    (Some(mut flight_box), Some(storage), Some(mut restore_box)) => {
                        let owner = flight_box[0]
                            .take()
                            .expect("transferred code retirement retains its payload");
                        restore_box[0] = Some(owner.into_prepared_owner_restore(storage));
                        Some(restore_box)
                    }
                    (None, None, restore_box) => restore_box,
                    _ => panic!("original code retirement and admitted inverse must match"),
                };
                let $ets_clear = match ($ets_clear, ets) {
                    (Some(owner), Some(storage)) => {
                        Some(owner.into_prepared_owner_restore(storage))
                    }
                    (None, None) => None,
                    _ => panic!("original ETS retirement and admitted inverse must match"),
                };
                let $trace_callback = match ($trace_callback, materialization) {
                    (Some(owner), Some(storage)) => {
                        Some(owner.into_prepared_owner_restore(storage))
                    }
                    (None, None) => None,
                    _ => panic!("original materialization and admitted inverse must match"),
                };
                let $active_completion = match ($active_completion, active_completion_box) {
                    (Some(mut flight_box), Some(mut restore_box)) => {
                        let completion = flight_box[0]
                            .take()
                            .expect("transferred active completion retains its payload");
                        restore_box[0] = Some(completion.restore());
                        Some(restore_box)
                    }
                    (None, restore_box) => restore_box,
                    _ => panic!("original active completion and admitted inverse must match"),
                };
                PreparedResidentTerminalCleanup {
                    cold,
                    $(#[$nif_meta])*
                    $nif_init,
                    $(#[$ets_meta])*
                    $ets_clear,
                    $(#[$trace_meta])*
                    $trace_callback,
                    $(#[$active_meta])*
                    $active_completion,
                }
            }
        }

        #[cfg(feature = "beam")]
        impl PreparedResidentTerminalCleanup {
            fn assert_detached_terminal_field_contract(&self) {
                let Self {
                    cold,
                    $(#[$nif_meta])*
                    $nif_init,
                    $(#[$ets_meta])*
                    $ets_clear,
                    $(#[$trace_meta])*
                    $trace_callback,
                    $(#[$active_meta])*
                    $active_completion,
                } = self;
                if let Some(cold_box) = cold {
                    let PreparedResidentTerminalCleanupCold {
                        $(
                            $(#[$c_meta])*
                            $c_field,
                        )*
                    } = &cold_box[0];
                    $(
                        $(#[$c_meta])*
                        let _: &$c_ty = $c_field;
                    )*
                }
                $(#[$nif_meta])*
                let _: &Option<allocator_api2::boxed::Box<[$nif_res_ty; 1], dreamvm_alloc::OriginAllocator>> = $nif_init;
                $(#[$ets_meta])*
                let _: &$ets_res_ty = $ets_clear;
                $(#[$trace_meta])*
                let _: &$trace_res_ty = $trace_callback;
                $(#[$active_meta])*
                let _: &Option<allocator_api2::boxed::Box<[$active_res_ty; 1], dreamvm_alloc::OriginAllocator>> = $active_completion;
                let _: fn(&PreparedResidentTerminalRecord) =
                    PreparedResidentTerminalRecord::assert_detached_terminal_field_contract;
                let _: fn(&PreparedSelectedResidentCloseState) =
                    PreparedSelectedResidentCloseState::assert_detached_terminal_field_contract;
                // The Process retains live owner-exit reasons in its ordinary root
                // inventory. These original cleanup fields own detached fanout values
                // or cancellation-only lower retirement custody, not resumable roots.
                // Code/ETS retirement owners expose no execution-word projection;
                // active completion and exit traces own detached canonical values.
            }
        }
    };
}

declare_terminal_cleanup!(
    common: {
        #[cfg(feature = "beam")]
        pub(crate) classic_exit: PreparedClassicPortExitProgress = PreparedClassicPortExitProgress::default();
        pub(crate) trace_lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit> = None;
        record: Option<PreparedResidentTerminalRecord> = None;
        halted_reason_retirement: Option<ExitReason> = None;
        pub(crate) close_state: Option<PreparedSelectedResidentCloseState> = None;
        owner_exit: Option<dreamvm_process::PreparedSelectedOwnerExit> = None;
        live_panic_retirement: Option<LivePanicOwnerExitPayload> = None;
        #[cfg(not(feature = "beam"))]
        // Only a completed coroutine with no retained request roots enters.
        native_fiber_retirement: Option<NativeFiber> = None;
        #[cfg(feature = "beam")]
        birth_plan_retirement: Option<crate::resident_store::ColdPendingPlan> = None;
        #[cfg(feature = "beam")]
        ets_fixation_exit: Vec<PreparedEtsFixationExit> = Vec::new();
        #[cfg(feature = "beam")]
        pub(crate) native_apply_ack: Option<dreamvm_node_substrate::ProcessApplyAck> = None;
        #[cfg(feature = "beam")]
        native_apply_incident: Option<crate::host_attachment::HostPanic> = None;
        #[cfg(feature = "beam")]
        pub(crate) active_reason_replacement: Option<OwnedTerm> = None;
        #[cfg(feature = "beam")]
        pub(crate) active_reason_retirement: Option<OwnedTerm> = None;
        #[cfg(feature = "beam")]
        pub(crate) active_status_replacement: Option<ExitStatusReason> = None;
        #[cfg(feature = "beam")]
        pub(crate) exit_traces: Vec<dreamvm_process::SelectedExitTraceRequest> = Vec::new();
    }
    transferred: {
        #[cfg(feature = "beam")]
        nif_init_retirement: (
            Option<dreamvm_interp::ResidentCodeMutationRetirement> =>
            Option<dreamvm_interp::ResidentCodeMutationRetirementTransfer>
        );
        #[cfg(feature = "beam")]
        ets_clear_retirement: (
            Option<dreamvm_interp::ResidentEtsClearRetirementOwner> =>
            Option<dreamvm_interp::ResidentEtsClearRetirementOwnerTransfer>
        );
        #[cfg(feature = "beam")]
        trace_callback_retirement: (
            Option<crate::task::ResidentMaterializationSeat> =>
            Option<crate::task::ResidentMaterializationSeatFlight>
        );
        #[cfg(feature = "beam")]
        pub(crate) active_completion: (
            Option<crate::run_loop::PendingActiveBeamCompletion> =>
            Option<crate::run_loop::PendingActiveBeamCompletionFlight>
        );
    }
);

#[cfg(all(test, feature = "beam"))]
pub(crate) fn reject_next_terminal_cleanup_allocation_for_test() {
    REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
}

impl PreparedResidentTerminalCleanupOwner {
    fn into_cleanup(self) -> PreparedResidentTerminalCleanup {
        let [cleanup] = allocator_api2::boxed::Box::into_inner(self.storage);
        cleanup
    }

    pub(crate) fn try_new() -> Result<Self, ResidentTerminalPrepareError> {
        #[cfg(all(test, feature = "beam"))]
        if REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.replace(false)) {
            return Err(ResidentTerminalPrepareError::CleanupAllocation);
        }
        let storage = allocator_api2::boxed::Box::try_new_in(
            [PreparedResidentTerminalCleanup::try_new_owned()?],
            dreamvm_alloc::capture_allocator(),
        )
        .map_err(|_| ResidentTerminalPrepareError::CleanupAllocation)?;
        Ok(Self { storage })
    }
}

impl std::ops::Deref for PreparedResidentTerminalCleanupOwner {
    type Target = PreparedResidentTerminalCleanup;

    fn deref(&self) -> &Self::Target {
        &self.storage[0]
    }
}

impl std::ops::DerefMut for PreparedResidentTerminalCleanupOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.storage[0]
    }
}

impl PreparedResidentTerminalCleanup {
    #[cfg(feature = "beam")]
    pub(crate) fn has_active_completion(&self) -> bool {
        self.active_completion
            .as_deref()
            .is_some_and(|[slot]| slot.is_some())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn active_completion(
        &self,
    ) -> Option<&crate::run_loop::PendingActiveBeamCompletion> {
        self.active_completion
            .as_deref()
            .and_then(|[slot]| slot.as_ref())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn set_active_completion(
        &mut self,
        completion: crate::run_loop::PendingActiveBeamCompletion,
    ) {
        let [slot] = self
            .active_completion
            .as_deref_mut()
            .expect("owned terminal cleanup preallocates active completion custody");
        assert!(slot.is_none(), "active completion is installed once");
        *slot = Some(completion);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn take_active_completion(
        &mut self,
    ) -> Option<crate::run_loop::PendingActiveBeamCompletion> {
        self.active_completion
            .as_deref_mut()
            .and_then(|[slot]| slot.take())
    }

    #[cfg(feature = "beam")]
    fn set_nif_init_retirement(
        &mut self,
        retirement: dreamvm_interp::ResidentCodeMutationRetirement,
    ) {
        let [slot] = self
            .nif_init_retirement
            .as_deref_mut()
            .expect("owned terminal cleanup preallocates nif init custody");
        assert!(slot.is_none());
        *slot = Some(retirement);
    }

    #[cfg(feature = "beam")]
    fn take_nif_init_retirement(
        &mut self,
    ) -> Option<dreamvm_interp::ResidentCodeMutationRetirement> {
        self.nif_init_retirement
            .as_deref_mut()
            .and_then(|[slot]| slot.take())
    }

    #[cfg(feature = "beam")]
    fn is_empty_except_record(&self) -> bool {
        self.cold
            .as_deref()
            .is_none_or(|[cold]| cold.is_empty_except_record())
            && self
                .nif_init_retirement
                .as_deref()
                .is_none_or(|[slot]| slot.is_none())
            && self.ets_clear_retirement.is_none()
            && self.trace_callback_retirement.is_none()
            && !self.has_active_completion()
    }

    pub(crate) fn owner_exit(&self) -> &dreamvm_process::PreparedSelectedOwnerExit {
        self.owner_exit
            .as_ref()
            .expect("prepared close retains its admitted owner exit")
    }

    pub(crate) fn owner_exit_mut(&mut self) -> &mut dreamvm_process::PreparedSelectedOwnerExit {
        self.owner_exit
            .as_mut()
            .expect("prepared close retains its admitted owner exit")
    }

    pub(crate) fn install_owner_exit(&mut self, owner: dreamvm_process::PreparedSelectedOwnerExit) {
        assert!(
            self.owner_exit.is_none(),
            "owner exit enters its admitted cohort once"
        );
        self.owner_exit = Some(owner);
    }

    pub(crate) fn take_owner_exit(&mut self) -> dreamvm_process::PreparedSelectedOwnerExit {
        self.owner_exit
            .take()
            .expect("prepared close consumes its admitted owner exit once")
    }
}

pub(crate) enum ResidentExitMode<'ticket> {
    Ordinary,
    StartupClose {
        generation: dreamvm_process::DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        ticket: &'ticket Arc<crate::spawn_child::StartupCloseTicket>,
    },

    ClaimedStartupClose {
        generation: dreamvm_process::DirectoryGeneration,
        ticket: &'ticket Arc<crate::spawn_child::StartupCloseTicket>,
    },
}

/// Heap-independent reason selected by one active BEAM terminal.
#[cfg(feature = "beam")]
pub(crate) enum ActiveSelectedExitReason {
    Normal,
    Kill(OwnedTerm),
    Abnormal(OwnedTerm),
}

#[cfg(feature = "beam")]
impl ActiveSelectedExitReason {
    pub(crate) fn from_owned(reason: OwnedTerm) -> Self {
        if reason
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "normal")
        {
            Self::Normal
        } else {
            Self::Abnormal(reason)
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) fn snapshot_selected_exit_trace(
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    process: &dreamvm_process::Process,
) -> Result<
    (
        Vec<dreamvm_process::SelectedExitTraceRequest>,
        Option<crate::host_attachment::HostPanic>,
    ),
    (),
> {
    let effective_flags = process.flags.effective_trace_flags();
    if effective_flags & dreamvm_trace::flags::TRACE_PROCS == 0 {
        return Ok((Vec::new(), None));
    }
    let Some(vm) = vm else {
        return Ok((
            Vec::new(),
            Some(Box::new(
                "selected exit trace lacks its explicit VM registry authority",
            )),
        ));
    };
    let routes = match dreamvm_bif_erlang::trace::snapshot_selected_proc_routes(vm, &process.pid) {
        Ok(routes) => routes,
        Err(_) => return Err(()),
    };
    let mut requests = Vec::new();
    if requests.try_reserve_exact(routes.len()).is_err() {
        return Err(());
    }
    let mut incident = None;
    for route in routes {
        let timestamp =
            dreamvm_trace::message::snapshot_timestamp(dreamvm_trace::flags::ts_type(route.flags));
        match route.destination {
            dreamvm_trace::registry::SelectedTraceDestination::Process(tracer) => {
                requests.push(dreamvm_process::SelectedExitTraceRequest::new(
                    tracer, timestamp,
                ));
            }
            dreamvm_trace::registry::SelectedTraceDestination::Port(port) => {
                requests.push(dreamvm_process::SelectedExitTraceRequest::port(
                    port, timestamp,
                ));
            }
            dreamvm_trace::registry::SelectedTraceDestination::Module { module, state } => {
                if module.as_str() != "erl_tracer" {
                    requests.push(dreamvm_process::SelectedExitTraceRequest::module(
                        module,
                        state,
                        route.flags,
                        timestamp,
                    ));
                    continue;
                }
                match state.trace_state_endpoint() {
                    Ok((Some(tracer), None)) if tracer != process.pid => {
                        requests.push(dreamvm_process::SelectedExitTraceRequest::new(
                            tracer, timestamp,
                        ));
                    }
                    Ok((None, Some(port))) => {
                        requests.push(dreamvm_process::SelectedExitTraceRequest::port(
                            port, timestamp,
                        ));
                    }
                    Ok((None, None)) | Ok((Some(_), None)) => {}
                    Ok((Some(_), Some(_))) | Err(_) => {
                        if incident.is_none() {
                            incident = Some(Box::new("selected exit tracer state is malformed")
                                as crate::host_attachment::HostPanic);
                        }
                    }
                }
            }
        }
    }
    Ok((requests, incident))
}

impl ResidentExitMode<'_> {
    pub(crate) fn force_immediate(&self) -> bool {
        match self {
            Self::Ordinary => false,
            Self::StartupClose { .. } => true,

            Self::ClaimedStartupClose { .. } => true,
        }
    }
}

/// Typed reason a composite terminal cannot start while the lease is armed.
#[derive(Debug)]
pub(crate) enum ResidentTerminalPrepareError {
    CleanupAllocation,
    Resident(#[allow(dead_code)] ResidentSeatError),
    StartupCleanupMismatch,
    MissingHostAttachment,
    MissingFiberAttachment,
    UnexpectedHostAttachment,
    UnexpectedFiberAttachment,
    HostTerminalNotDeferred,
    HostTerminalNotRustHost,
    HostTerminalChanged,
    StartupTerminalChanged,

    StartupOwnedReasonRequired,
}

/// Result of the callback and startup-selection half of a terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResidentTerminalSelection {
    Continue,
    Deferred,
}

/// Rootless selected watcher classification before any deferred claim moves.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SelectedSupervisedHostStop {
    /// A live callback owner stopped by panicking.
    LivePanicked { message: RustPanicMessage },
    /// A live callback owner disappeared without a panic payload.
    LiveCancelled,
    /// An auxiliary task cannot displace the retained terminal producer.
    AuxiliaryDeferred,
    /// The retained producer completed without changing its prepared reason.
    CompleteRetained,
    /// The retained producer panic must replace every mutable prepared owner.
    ReplaceDeferred { message: RustPanicMessage },
}

/// Result of selecting one off-slot resident terminal before external cleanup.
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentTerminalStart {
    Missing,
    Deferred,
    Ready(SelectedResidentTerminal),

    Prepared(PreparedSelectedResidentTerminal),
}

/// Exact selected terminal retained across the scheduler's ordered cleanup.
///
/// The token exposes no resident, directory, or attachment capability. It can
/// only be consumed back into this kernel's common relationship walk and
/// contained close tail.
pub(crate) struct SelectedResidentTerminal {
    pub(crate) prepared: PreparedResidentTerminal,
    pub(crate) reason: ExitReason,
    pub(crate) halted: bool,

    pub(crate) retry: Option<PreparedPendingResident>,
}

/// Rootless source retained until its exact resident heap can build the
/// canonical pending-work overflow reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingWorkOverflowReason {
    pub(crate) kind: dreamvm_process::PendingWorkKind,
    pub(crate) limit: dreamvm_process::PendingWorkLimit,
}

pub(crate) fn pending_work_overflow_plan(
    source: PendingWorkOverflowReason,
) -> Result<PreparedTermBuildPlan, ()> {
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        debug_assert!(roots.is_empty());
        let name = match source.kind {
            dreamvm_process::PendingWorkKind::PendingSignals => "signal_queue_overflow",
            dreamvm_process::PendingWorkKind::PendingMessages => "message_queue_overflow",
        };
        let name = builder.atom(erly_symbols::Atom::known(name))?;
        let limit = builder.small(i64::from(source.limit))?;
        let reason = builder.tuple(&[name, limit])?;
        builder.select_result(reason)
    })
    .map_err(|_| ())
}

#[cfg(feature = "beam")]
pub(crate) fn build_pending_work_overflow_reason<'roots>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &SchedulerTermLease,
    atom_table: &AtomTable,
    root_map: dreamvm_term::TermBuildRootMap,
    source: PendingWorkOverflowReason,
    admit: impl FnOnce(
        &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
    ) -> Result<
        RootInventory<'roots>,
        crate::root_inventory::RootInventoryAdmissionError,
    >,
) -> Result<(ExitReason, bool), ()> {
    use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

    let plan = pending_work_overflow_plan(source)?;
    let mut retained_zero_roots = None;
    let prepared = heap_scope.prepare_term_build(
        term_lease,
        plan,
        root_map,
        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        |admission| {
            let inventory = admit(admission).map_err(|_| ())?;
            let (roots, zero_roots) = inventory.into_process_region_install_parts();
            retained_zero_roots = Some(zero_roots);
            Ok::<_, ()>(roots)
        },
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(
            PreparationFailure::TermDomain(_)
            | PreparationFailure::Plan(_)
            | PreparationFailure::Pins(_)
            | PreparationFailure::Inventory(_)
            | PreparationFailure::RootScratchAllocationFailure
            | PreparationFailure::EncodeFenced,
        ) => return Err(()),
    };
    let retained_zero_roots = retained_zero_roots.ok_or(())?;
    let commit = prepared.build().map_err(|_| ())?;
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    let (reason, literal_area_admissions) =
        ExitReason::from_selected_process_build(heap_scope, built);
    drop(retained_zero_roots);
    let outcome = (reason, retirement_incident);
    drop(literal_area_admissions);
    Ok(outcome)
}

/// Purpose-complete attachment half of one selected owner-exit retry.
///
/// Preparation retains its exact resident-root reason in `Process`. A
/// deferred terminal override instead retains the fully prepared close and a
/// rootless watcher DTO here, so it adds no process root and cannot alias the
/// ordinary preparation holder.
#[cfg(feature = "beam")]
pub(crate) struct RestoredRustApplyTerminal {
    pub(crate) cleanup: PreparedResidentTerminalCleanupOwner,
    pub(crate) reason: Option<OwnedTerm>,
    pub(crate) force_immediate: bool,
    pub(crate) incident: Option<crate::host_attachment::HostPanic>,
}

/// Finish a terminal apply after its original exit notification and lease.
#[cfg(feature = "beam")]
pub(crate) struct TerminalApplyAckRetirement(
    pub(crate) Option<dreamvm_node_substrate::ProcessApplyAck>,
);

#[cfg(feature = "beam")]
impl Drop for TerminalApplyAckRetirement {
    fn drop(&mut self) {
        if let Some(ack) = self.0.take() {
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Closed));
        }
    }
}

/// Inputs retained before fallible cleanup admission. Resident reasons remain
/// in the existing Process root slot. Active execution preadmits its cohort
/// before any instruction can produce a terminal completion.
pub(crate) struct TerminalCleanupAdmission {
    #[cfg(feature = "beam")]
    pub(crate) cold: Option<TerminalCleanupAdmissionCold>,
    pub(crate) directory: dreamvm_process::DirectoryGeneration,
    #[cfg(not(feature = "beam"))]
    pub(crate) incident: Option<crate::host_attachment::HostPanic>,
    pub(crate) force_immediate: bool,
    pub(crate) containment: bool,
    pub(crate) pending_work_overflow: Option<PendingWorkOverflowReason>,
    #[cfg(feature = "beam")]
    pub(crate) port_signal_terminal: bool,
    #[cfg(feature = "beam")]
    pub(crate) schedule_exit_entry_published: bool,
    pub(crate) attempt: u8,
    pub(crate) retry_not_before_ms: u64,
}

#[cfg(feature = "beam")]
pub(crate) enum TerminalCleanupAdmissionCold {
    Incident(crate::host_attachment::HostPanic),
    ApplyAck {
        ack: dreamvm_node_substrate::ProcessApplyAck,
        incident: Option<crate::host_attachment::HostPanic>,
    },
    Cleanup(
        PreparedResidentTerminalCleanupOwner,
        crate::host_attachment::HostTerminalExitPolicy,
    ),
}

impl TerminalCleanupAdmission {
    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        #[cfg(feature = "beam")]
        let incident = self.take_incident();
        #[cfg(feature = "beam")]
        let _ack = TerminalApplyAckRetirement(self.take_apply_ack());
        #[cfg(not(feature = "beam"))]
        let incident = self.incident.take();
        incident.map_or(Ok(()), Err)
    }

    #[cfg(feature = "beam")]
    fn take_incident(&mut self) -> Option<crate::host_attachment::HostPanic> {
        match self.cold.as_mut() {
            Some(TerminalCleanupAdmissionCold::Cleanup(cleanup, _)) => {
                cleanup.native_apply_incident.take()
            }
            Some(TerminalCleanupAdmissionCold::ApplyAck { incident, .. }) => incident.take(),
            Some(TerminalCleanupAdmissionCold::Incident(_)) => {
                let Some(TerminalCleanupAdmissionCold::Incident(incident)) = self.cold.take()
                else {
                    unreachable!()
                };
                Some(incident)
            }
            None => None,
        }
    }

    #[cfg(feature = "beam")]
    fn take_apply_ack(&mut self) -> Option<dreamvm_node_substrate::ProcessApplyAck> {
        if matches!(
            self.cold,
            Some(TerminalCleanupAdmissionCold::ApplyAck { .. })
        ) {
            let Some(TerminalCleanupAdmissionCold::ApplyAck { ack, incident }) = self.cold.take()
            else {
                unreachable!()
            };
            self.cold = incident.map(TerminalCleanupAdmissionCold::Incident);
            Some(ack)
        } else {
            None
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_apply_ack(&mut self, ack: dreamvm_node_substrate::ProcessApplyAck) {
        if let Some(TerminalCleanupAdmissionCold::Cleanup(cleanup, _)) = self.cold.as_mut() {
            assert!(
                cleanup.native_apply_ack.is_none(),
                "one apply completion producer"
            );
            cleanup.native_apply_ack = Some(ack);
        } else {
            assert!(
                !matches!(
                    self.cold,
                    Some(TerminalCleanupAdmissionCold::ApplyAck { .. })
                ),
                "one apply completion producer"
            );
            let incident = self.take_incident();
            self.cold = Some(TerminalCleanupAdmissionCold::ApplyAck { ack, incident });
        }
    }

    #[cfg(feature = "beam")]
    fn take_cleanup(
        &mut self,
    ) -> Option<(
        PreparedResidentTerminalCleanupOwner,
        crate::host_attachment::HostTerminalExitPolicy,
    )> {
        if matches!(self.cold, Some(TerminalCleanupAdmissionCold::Cleanup(..))) {
            let Some(TerminalCleanupAdmissionCold::Cleanup(cleanup, policy)) = self.cold.take()
            else {
                unreachable!()
            };
            Some((cleanup, policy))
        } else {
            None
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_cleanup(
        &mut self,
        mut cleanup: PreparedResidentTerminalCleanupOwner,
        incident: Option<crate::host_attachment::HostPanic>,
        policy: crate::host_attachment::HostTerminalExitPolicy,
    ) {
        let mut first = self.take_incident();
        if let Some(incident) = incident {
            retain_first_panic(Err(incident), &mut first);
        }
        if let Some(ack) = self.take_apply_ack() {
            assert!(
                cleanup.native_apply_ack.is_none(),
                "one apply completion producer"
            );
            cleanup.native_apply_ack = Some(ack);
        }
        assert!(
            self.cold.is_none(),
            "one terminal restores its cleanup once"
        );
        cleanup.native_apply_incident = first;
        self.cold = Some(TerminalCleanupAdmissionCold::Cleanup(cleanup, policy));
    }
}

pub(crate) enum PendingSelectedResidentTerminal {
    Admission(TerminalCleanupAdmission),
    Prepare {
        prepared: PreparedResidentTerminal,
        halted: bool,
        containment: bool,
        pending_work_overflow: Option<PendingWorkOverflowReason>,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    DeferredOverride {
        prepared: PreparedSelectedResidentTerminal,
        payload: DeferredOwnerExitOverride,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    LivePanic {
        prepared: PreparedResidentTerminal,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    /// A prepared close retained across external cleanup retry or containment.
    PreparedContainment {
        prepared: PreparedSelectedResidentTerminal,
        retry_not_before_ms: u64,
    },
}

impl PendingSelectedResidentTerminal {
    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_trace_prefix(&self) -> bool {
        let prepared = match self {
            Self::Admission(_) => return false,
            Self::Prepare { prepared, .. } | Self::LivePanic { prepared, .. } => prepared,
            Self::DeferredOverride { prepared, .. }
            | Self::PreparedContainment { prepared, .. } => &prepared.prepared,
        };
        prepared
            .cleanup
            .trace_callback_retirement
            .as_ref()
            .and_then(crate::task::ResidentMaterializationSeat::as_ref)
            .is_some_and(
                crate::task::PendingResidentMaterialization::has_pending_process_trace_prefix,
            )
    }

    /// Move root-free original birth sources without retiring them in a Store
    /// loan. Installed closing claims are separately qualified by that Store.
    #[cfg(feature = "beam")]
    pub(crate) fn take_classic_port_retirement(
        &mut self,
    ) -> Option<crate::task::PendingResidentMaterialization> {
        let prepared = match self {
            Self::Admission(_) => return None,
            Self::Prepare { prepared, .. } | Self::LivePanic { prepared, .. } => prepared,
            Self::DeferredOverride { prepared, .. }
            | Self::PreparedContainment { prepared, .. } => &mut prepared.prepared,
        };
        take_classic_port_retirement(&mut prepared.cleanup.trace_callback_retirement)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn schedule_exit_state(&self) -> (dreamvm_process::DirectoryGeneration, bool, bool) {
        let (prepared, cleanup_complete) = match self {
            Self::Admission(admission) => {
                return (
                    admission.directory,
                    admission.schedule_exit_entry_published,
                    false,
                );
            }
            Self::Prepare { prepared, .. } | Self::LivePanic { prepared, .. } => (prepared, false),
            Self::DeferredOverride { prepared, .. }
            | Self::PreparedContainment { prepared, .. } => {
                (&prepared.prepared, prepared.scheduler_cleanup_complete)
            }
        };
        (
            prepared.directory,
            prepared.schedule_exit_entry_published,
            cleanup_complete,
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn set_schedule_exit_entry(&mut self, published: bool) {
        let prepared = match self {
            Self::Admission(admission) => {
                admission.schedule_exit_entry_published = published;
                return;
            }
            Self::Prepare { prepared, .. } | Self::LivePanic { prepared, .. } => prepared,
            Self::DeferredOverride { prepared, .. }
            | Self::PreparedContainment { prepared, .. } => &mut prepared.prepared,
        };
        prepared.schedule_exit_entry_published = published;
    }

    pub(crate) fn prepared_closing(&self) -> Option<&PreparedSelectedResidentTerminal> {
        match self {
            Self::DeferredOverride { prepared, .. }
            | Self::PreparedContainment { prepared, .. } => Some(prepared),
            Self::Admission(_) | Self::Prepare { .. } | Self::LivePanic { .. } => None,
        }
    }
}

pub(crate) enum LivePanicOwnerExitPayload {
    Rootless {
        message: RustPanicMessage,
        containment: bool,
    },
    Owned {
        reason: Option<OwnedTerm>,
        containment: bool,
    },
}

impl LivePanicOwnerExitPayload {
    pub(crate) fn containment(&self) -> bool {
        match self {
            Self::Rootless { containment, .. } | Self::Owned { containment, .. } => *containment,
        }
    }

    pub(crate) fn require_containment(&mut self) {
        match self {
            Self::Rootless { containment, .. } | Self::Owned { containment, .. } => {
                *containment = true;
            }
        }
    }
}

/// Exact owner of one deferred terminal-producer panic replacement.
///
/// Each variant identifies the only surviving source at that retry boundary.
/// The bounded rootless DTO is cloneable without allocation, so the direct
/// scheduler-term builder can retain it in place until the immutable owner is
/// ready. `Owned` adds no process root and retains that immutable source until
/// fanout replacement succeeds.
pub(crate) enum DeferredOwnerExitOverride {
    Rootless { message: RustPanicMessage },
    Owned { reason: Option<OwnedTerm> },
}

/// One bounded result from the shared pending owner-exit FIFO.
pub(crate) enum PendingSelectedOwnerExitDrive {
    Prepared(PreparedSelectedResidentTerminal),
    /// A structurally invalid prepared transaction must still retire its exact
    /// relationship peers, resident, and directory claim once.
    Contained(PreparedSelectedResidentTerminal),
    /// A live host accepted the exact panic terminal asynchronously.
    Deferred,
    Reparked,
}

pub(crate) enum PendingWorkOverflowReasonBuild {
    Absent,
    Ready { retirement_incident: bool },
    Retry,
}

pub(crate) enum DeferredOwnerExitOverrideFailure {
    Retry,
    Invariant,
}

pub(crate) fn build_live_panic_reason(
    term_lease: &SchedulerTermLease,
    message: RustPanicMessage,
) -> Result<
    OwnedTerm,
    (
        LivePanicOwnerExitPayload,
        SelectedOwnerExitPrepareDisposition,
    ),
> {
    use dreamvm_term::{
        FragmentBuildRejection, OwnedTermPublicationRejection, RustPanicReasonBuildRejection,
        SharedRootPublicationRejection,
    };

    let bytes = match message.try_snapshot_bytes() {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err((
                LivePanicOwnerExitPayload::Rootless {
                    message,
                    containment: false,
                },
                SelectedOwnerExitPrepareDisposition::Retry,
            ));
        }
    };
    match term_lease.build_rust_panic_reason(OwnedBinaryBytes::from_vec(bytes)) {
        Ok(reason) => Ok(reason),
        Err(error) => {
            let disposition = match error {
                RustPanicReasonBuildRejection::Allocation
                | RustPanicReasonBuildRejection::Fragment(
                    FragmentBuildRejection::ManifestStorage,
                )
                | RustPanicReasonBuildRejection::Publication(
                    OwnedTermPublicationRejection::Roots(SharedRootPublicationRejection::Storage),
                ) => SelectedOwnerExitPrepareDisposition::Retry,
                RustPanicReasonBuildRejection::Capacity
                | RustPanicReasonBuildRejection::Word(_)
                | RustPanicReasonBuildRejection::Structural(_)
                | RustPanicReasonBuildRejection::Fragment(_)
                | RustPanicReasonBuildRejection::RootResolution
                | RustPanicReasonBuildRejection::Publication(_) => {
                    SelectedOwnerExitPrepareDisposition::Invariant
                }
            };
            Err((
                LivePanicOwnerExitPayload::Rootless {
                    message,
                    containment: false,
                },
                disposition,
            ))
        }
    }
}

pub(crate) fn selected_owner_exit_retry_delay_ms(attempt: u8) -> u64 {
    1u64 << u32::from(attempt.min(10))
}

impl PendingSelectedResidentTerminal {
    pub(crate) const fn retry_not_before_ms(&self) -> u64 {
        match self {
            Self::Admission(admission) => admission.retry_not_before_ms,
            Self::Prepare {
                retry_not_before_ms,
                ..
            }
            | Self::DeferredOverride {
                retry_not_before_ms,
                ..
            }
            | Self::LivePanic {
                retry_not_before_ms,
                ..
            }
            | Self::PreparedContainment {
                retry_not_before_ms,
                ..
            } => *retry_not_before_ms,
        }
    }

    pub(crate) fn set_retry_not_before_ms(&mut self, deadline: u64) {
        match self {
            Self::Admission(admission) => admission.retry_not_before_ms = deadline,
            Self::Prepare {
                retry_not_before_ms,
                ..
            }
            | Self::DeferredOverride {
                retry_not_before_ms,
                ..
            }
            | Self::LivePanic {
                retry_not_before_ms,
                ..
            }
            | Self::PreparedContainment {
                retry_not_before_ms,
                ..
            } => *retry_not_before_ms = deadline,
        }
    }
}

/// Armed lexical claim on one parked selected owner-exit retry.
///
/// Drop restores the exact reason, attachment, and reserved index entry before
/// returning the resident to parked membership. No move-only terminal half can
/// disappear if a retry driver unwinds between withdrawal and reconstruction.
#[must_use = "a pending owner-exit claim must commit or restore on drop"]
pub(crate) struct PendingSelectedOwnerExitClaim<'store> {
    pub(crate) lease: Option<crate::resident_store::RunLease<'store>>,
    pub(crate) pending: Option<PendingSelectedResidentTerminal>,
    pub(crate) reason: Option<ExitReason>,
    pub(crate) work: Option<ClaimedSelectedOwnerExitWork>,
    pub(crate) retry: Option<PreparedPendingResident>,
    pub(crate) post_close: Option<SelectedOwnerExitPostClose>,
    pub(crate) post_prepared: Option<PreparedSelectedResidentTerminal>,
    pub(crate) detach_retirement: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    #[cfg(feature = "beam")]
    pub(crate) native_apply_ack: Option<dreamvm_node_substrate::ProcessApplyAck>,
}

pub(crate) struct SelectedOwnerExitPostClose {
    pub(crate) owner_exit: dreamvm_process::PreparedSelectedOwnerExit,
    pub(crate) closing: PreparedClosingResident,
    pub(crate) was_application_controller: bool,
}

pub(crate) enum ClaimedSelectedOwnerExitWork {
    Prepare {
        selected: Option<SelectedResidentTerminal>,
        containment: bool,
        pending_work_overflow: Option<PendingWorkOverflowReason>,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    DeferredOverride {
        prepared: PreparedSelectedResidentTerminal,
        payload: DeferredOwnerExitOverride,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    LivePanic {
        selected: Option<SelectedResidentTerminal>,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    PreparedContainment {
        prepared: Option<PreparedSelectedResidentTerminal>,
        retry_not_before_ms: u64,
    },
}

/// Armed claim on one fully prepared owner exit parked by a deferred host.
///
/// The prepared close already owns the exact directory claim and every
/// detached reason cohort. Drop restores it to the same resident before the
/// withdrawn lease returns to parked membership, so a completion-path unwind
/// cannot discard a frozen terminal transaction.
#[must_use = "a deferred owner-exit claim must commit or restore on drop"]
pub(crate) struct DeferredSelectedOwnerExitClaim<'store> {
    pub(crate) lease: Option<crate::resident_store::RunLease<'store>>,
    pub(crate) prepared: Option<PreparedSelectedResidentTerminal>,
}

/// One send scope, retaining the current close when the sender is terminating.
#[cfg(feature = "beam")]
// The exact store lease and deferred close claim transfer without allocating
// while resident authority is withdrawn.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RustHostSendLease<'store> {
    Live(RunLease<'store>),
    Callback(DeferredSelectedOwnerExitClaim<'store>),
}

#[cfg(feature = "beam")]
impl RustHostSendLease<'_> {
    pub(crate) fn with_gc_scope<R>(
        &mut self,
        key: HostAttachmentKey,
        run: impl for<'scope> FnOnce(
            &'scope mut dreamvm_process::Process,
            dreamvm_gc::ProcessTermScope<'scope>,
            crate::resident_store::RustHostResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, crate::resident_store::ResidentRootAuthorityBlock> {
        match self {
            Self::Live(lease) => lease.with_rust_host_gc_scope(key, run),
            Self::Callback(claim) => {
                let prepared = claim.prepared.as_ref().expect("callback retains its close");
                let lease = claim.lease.as_mut().expect("callback retains its resident");
                lease.with_closing_rust_host_gc_scope(
                    key,
                    &prepared.closing,
                    prepared.prepared.cleanup.owner_exit(),
                    run,
                )
            }
        }
    }

    pub(crate) fn finish(self) {
        match self {
            Self::Live(lease) => lease.finish_parked(),
            Self::Callback(claim) => drop(claim),
        }
    }
}

impl<'store> DeferredSelectedOwnerExitClaim<'store> {
    pub(crate) fn into_parts(
        mut self,
    ) -> (
        crate::resident_store::RunLease<'store>,
        PreparedSelectedResidentTerminal,
    ) {
        let lease = self
            .lease
            .take()
            .expect("an armed deferred owner-exit claim retains its lease");
        let prepared = self
            .prepared
            .take()
            .expect("an armed deferred owner-exit claim retains its transaction");
        (lease, prepared)
    }

    /// Move a terminal-producer panic into the shared owner-exit retry FIFO.
    ///
    /// The index entry is pre-reserved before the deferred claim begins. After
    /// both halves are available, installing the rootless DTO and committing
    /// the index are infallible; unwind before this call leaves Drop armed to
    /// restore the original deferred transaction.
    pub(crate) fn park_override(
        mut self,
        retry: PreparedPendingResident,
        message: RustPanicMessage,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> DreamPid {
        assert!(
            self.lease
                .as_ref()
                .expect("an armed deferred override retains its lease")
                .body()
                .pending_owner_exit
                .is_none(),
            "one resident parks at most one owner-exit retry purpose"
        );
        assert!(
            !self
                .lease
                .as_ref()
                .expect("an armed deferred override retains its lease")
                .body()
                .process
                .has_pending_owner_exit_reason(),
            "a deferred override retains no process-rooted reason"
        );
        let mut lease = self
            .lease
            .take()
            .expect("an armed deferred override retains its lease");
        let prepared = self
            .prepared
            .take()
            .expect("an armed deferred override retains its prepared close");
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        let pid = prepared.pid().clone();
        lease.body_mut().pending_owner_exit =
            Some(PendingSelectedResidentTerminal::DeferredOverride {
                prepared,
                payload: DeferredOwnerExitOverride::Rootless { message },
                attempt,
                retry_not_before_ms,
            });
        lease.commit_pending(retry);
        lease.finish_parked_closing(closing);
        pid
    }
}

impl Drop for DeferredSelectedOwnerExitClaim<'_> {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.as_ref() {
            assert!(
                lease.body().deferred_owner_exit.is_none(),
                "one resident parks at most one deferred owner exit"
            );
        }
        let Some(mut lease) = self.lease.take() else {
            return;
        };
        let prepared = self
            .prepared
            .as_ref()
            .expect("an armed deferred claim retains its prepared close");
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        if let Some(prepared) = self.prepared.take() {
            lease.clear_pending_service();
            lease.body_mut().deferred_owner_exit = Some(prepared);
        }
        lease.finish_parked_closing(closing);
    }
}

pub(crate) fn claim_deferred_selected_owner_exit<'store>(
    residents: &'store mut ResidentStore,
    pid: &DreamPid,
) -> Result<Option<DeferredSelectedOwnerExitClaim<'store>>, ResidentTerminalPrepareError> {
    residents
        .claim_current_thread()
        .map_err(ResidentTerminalPrepareError::Resident)?;
    let Some(mut lease) = residents
        .lease_deferred_selected_closing(pid)
        .map_err(ResidentTerminalPrepareError::Resident)?
    else {
        return Ok(None);
    };
    let Some(prepared) = lease.body_mut().deferred_owner_exit.take() else {
        lease.finish_parked();
        return Err(ResidentTerminalPrepareError::HostTerminalNotDeferred);
    };
    Ok(Some(DeferredSelectedOwnerExitClaim {
        lease: Some(lease),
        prepared: Some(prepared),
    }))
}

/// Park one fully prepared close after its live host selected deferral.
#[cfg(not(feature = "beam"))]
pub(crate) fn park_deferred_selected_owner_exit_on_lease(
    mut lease: RunLease<'_>,
    prepared: PreparedSelectedResidentTerminal,
) {
    assert!(
        lease.body().deferred_owner_exit.is_none(),
        "one resident parks at most one deferred owner exit"
    );
    let closing = lease
        .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
    lease.clear_pending_service();
    lease.body_mut().deferred_owner_exit = Some(prepared);
    lease.finish_parked_closing(closing);
}

/// Retain pre-effect cleanup admission in the ordinary owner-exit FIFO.
pub(crate) fn park_terminal_cleanup_admission_on_lease(
    mut lease: RunLease<'_>,
    admission: TerminalCleanupAdmission,
    retry: PreparedPendingResident,
) {
    assert!(lease.body().pending_owner_exit.is_none());
    assert_eq!(lease.address().directory_generation(), admission.directory);
    lease.body_mut().pending_owner_exit =
        Some(PendingSelectedResidentTerminal::Admission(admission));
    lease.commit_pending(retry);
    lease.finish_parked();
}

/// Park one already-selected active terminal while its outer run lease is
/// still withdrawn.
pub(crate) fn park_selected_owner_exit_on_lease(
    mut lease: RunLease<'_>,
    selected: SelectedResidentTerminal,
    containment: bool,
    pending_work_overflow: Option<PendingWorkOverflowReason>,
    attempt: u8,
    retry_not_before_ms: u64,
) {
    assert!(
        lease.body().pending_owner_exit.is_none(),
        "one resident parks at most one owner-exit attachment"
    );
    assert!(
        !lease.body().process.has_pending_owner_exit_reason(),
        "one resident parks at most one selected owner-exit reason"
    );
    assert_eq!(
        lease.address().directory_generation(),
        selected.prepared.directory,
        "the outer active lease retains the selected directory generation"
    );
    assert!(
        !selected.halted,
        "the halt terminal never enters owner-exit retry"
    );
    assert!(
        selected.retry.is_some(),
        "an active selected exit pre-reserves its retry index"
    );
    let SelectedResidentTerminal {
        prepared,
        reason,
        halted,
        retry,
    } = selected;
    let retry = retry.expect("the prevalidated active exit retains its retry index");
    lease
        .body_mut()
        .process
        .restore_claimed_owner_exit_reason(reason);
    lease.body_mut().pending_owner_exit = Some(PendingSelectedResidentTerminal::Prepare {
        prepared,
        halted,
        containment,
        pending_work_overflow,
        attempt,
        retry_not_before_ms,
    });
    lease.commit_pending(retry);
    lease.finish_parked();
}

/// Prepare selected owner-exit fanout while the caller's exact lease remains
/// withdrawn. The active BEAM path has already sealed and folded its stable
/// prefix under the running task inventory before entering this function.
#[allow(
    clippy::too_many_arguments,
    reason = "the exact resident lease joins independent directory, reason, supplemental-root and post-close authorities"
)]
pub(crate) fn prepare_selected_owner_exit_close_on_lease(
    state: &mut ProcessState,
    lease: &mut RunLease<'_>,
    pid: &DreamPid,
    directory: dreamvm_process::DirectoryGeneration,
    halted: bool,
    reason: &ExitReason,
    supplemental: dreamvm_process::SelectedOwnerExitSupplementalRoles,
    exit_traces: &mut Vec<dreamvm_process::SelectedExitTraceRequest>,
    preselection_replacement: &mut Option<OwnedTerm>,
    preselection_status: Option<ExitStatusReason>,
    trace_lifecycle: &mut Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    post_close: &mut Option<SelectedOwnerExitPostClose>,
    detach_retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) -> Result<(), ArmedSelectedResidentTerminalPrepareFailure> {
    assert!(!halted, "owner-exit preparation does not replace halt");
    #[cfg(feature = "beam")]
    if lease.execution_kind() == ResidentExecutionKind::Beam {
        let cancelled = lease.with_active_beam(|scope| {
            let (task, mut heap, _roots, _resident) = scope.into_parts();
            task.interp
                .cancel_resident_yielding_body(&mut heap, state.term_domain_lease())
        });
        if !matches!(cancelled, Ok(Ok(()))) {
            return Err(ArmedSelectedResidentTerminalPrepareFailure {
                lower: None,
                forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Invariant),
            });
        }
    }
    if trace_lifecycle.is_none() {
        *trace_lifecycle = lease
            .body()
            .startup_cleanup
            .as_ref()
            .and_then(crate::spawn_child::ExactChildCleanup::take_lifecycle);
    }
    let was_application_controller = state
        .registered_name(pid)
        .is_some_and(|name| name.as_str() == "application_controller");
    assert_eq!(
        lease.address().directory_generation(),
        directory,
        "a selected active terminal retains its directory generation"
    );
    assert!(
        post_close.is_none(),
        "one selected preparation arms one process close"
    );
    let mut closing = Some(lease.prepare_closing_resident());
    let owner_exit = lease.with_exact_resident(|resident, mut heap_scope| {
        let mut context = ResidentCallbackContext {
            state,
            residents: ResidentAccess::Current(resident),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        dreamvm_process::prepare_selected_owner_exit(
            &mut context,
            pid,
            reason,
            directory,
            supplemental,
            trace_lifecycle,
            exit_traces,
            preselection_replacement,
            preselection_status,
            |term_lease, request| {
                let (roots, destination_arities, system_task_roots) = request.into_parts();
                let reason_fanout = if destination_arities.is_empty() {
                    None
                } else {
                    Some(heap_scope.detach_owned_term_fanout(
                        term_lease,
                        &roots,
                        &destination_arities,
                        detach_retirement,
                    )?)
                };
                let system_task_ids = if system_task_roots.is_empty() {
                    None
                } else {
                    Some(
                        heap_scope
                            .detach_owned_term_cohort(
                                term_lease,
                                &system_task_roots,
                                detach_retirement,
                            )
                            .result
                            .map_err(dreamvm_gc::ProcessOwnedTermFanoutDetachFailure::Detach)?,
                    )
                };
                Ok(dreamvm_process::SelectedOwnerExitDetachedTerms::new(
                    reason_fanout,
                    system_task_ids,
                ))
            },
            |owner_exit| {
                *post_close = Some(SelectedOwnerExitPostClose {
                    owner_exit,
                    closing: closing
                        .take()
                        .expect("one selected close consumes its prepared Store address"),
                    was_application_controller,
                });
            },
        )
    });
    match owner_exit {
        Ok(true) => Ok(()),
        Ok(false) => unreachable!("an exact selected terminal remains resident"),
        Err(error) => {
            if matches!(
                error,
                dreamvm_process::SelectedOwnerExitPrepareError::Lifecycle(_)
            ) {
                return Err(ArmedSelectedResidentTerminalPrepareFailure {
                    lower: None,
                    forced_disposition: Some(SelectedOwnerExitPrepareDisposition::Retry),
                });
            }

            let replacement_retryable = error.replacement_retryable();
            let lower = error.into_parts();
            Err(ArmedSelectedResidentTerminalPrepareFailure {
                lower,
                forced_disposition: replacement_retryable.map(|retryable| {
                    if retryable {
                        SelectedOwnerExitPrepareDisposition::Retry
                    } else {
                        SelectedOwnerExitPrepareDisposition::Invariant
                    }
                }),
            })
        }
    }
}

pub(crate) fn assemble_selected_owner_exit_post_close(
    selected: &mut Option<SelectedResidentTerminal>,
    post_close: &mut Option<SelectedOwnerExitPostClose>,
    post_prepared: &mut Option<PreparedSelectedResidentTerminal>,
    retry_attempt: u8,
) {
    assert!(
        post_prepared.is_none(),
        "one close arms one scheduler terminal"
    );
    assert!(
        selected.is_some(),
        "a close retains its selected source half"
    );
    assert!(
        post_close.is_some(),
        "a selected source retains its process close half"
    );
    let SelectedResidentTerminal {
        prepared,
        reason,
        halted: _,
        retry,
    } = selected
        .take()
        .expect("the selected source was prevalidated");
    let SelectedOwnerExitPostClose {
        owner_exit,
        closing,
        was_application_controller,
    } = post_close
        .take()
        .expect("the process close was prevalidated");
    // Native-only shutdown has no application-controller policy.
    #[cfg(not(feature = "beam"))]
    let _ = was_application_controller;
    let mut prepared = prepared;
    prepared.cleanup.install_owner_exit(owner_exit);
    *post_prepared = Some(PreparedSelectedResidentTerminal::new(
        prepared,
        PreparedSelectedResidentCloseState {
            closing,
            #[cfg(feature = "beam")]
            was_application_controller,
            containment: false,
            retry: None,
            retry_attempt,
            #[cfg(feature = "beam")]
            exit_routes: None,
            #[cfg(feature = "beam")]
            exit_prepare_cursor: 0,
            #[cfg(feature = "beam")]
            exit_publish_cursor: 0,
            #[cfg(feature = "beam")]
            exit_port_batch: None,
            #[cfg(feature = "beam")]
            scheduler_cleanup_complete: false,
            #[cfg(feature = "beam")]
            schedule_close_handed_off: false,
        },
    ));
    let _ = reason;
    let _ = retry;
}

impl PendingSelectedOwnerExitClaim<'_> {
    pub(crate) fn repark_selected(&mut self, attempt: u8, retry_not_before_ms: u64) {
        let work = self
            .work
            .as_mut()
            .expect("an armed selected retry retains its pending purpose");
        match work {
            ClaimedSelectedOwnerExitWork::Prepare {
                attempt: pending_attempt,
                retry_not_before_ms: pending_deadline,
                ..
            }
            | ClaimedSelectedOwnerExitWork::LivePanic {
                attempt: pending_attempt,
                retry_not_before_ms: pending_deadline,
                ..
            } => {
                *pending_attempt = attempt;
                *pending_deadline = retry_not_before_ms;
            }
            ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
            | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                unreachable!("only selected preparation uses selected retry parking")
            }
        }
    }

    pub(crate) fn commit_prepared(mut self) -> PreparedSelectedResidentTerminal {
        assert!(matches!(
            self.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::PreparedContainment {
                prepared: Some(_),
                ..
            })
        ));
        assert!(self.retry.is_some());
        assert!(self.lease.is_some());
        let work = self
            .work
            .take()
            .expect("an armed prepared retry retains its close transaction");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = work else {
            unreachable!("only prepared work commits a prepared close")
        };
        let mut prepared = prepared.expect("prepared work retains its close transaction");
        let retry = self
            .retry
            .take()
            .expect("prepared work retains its reserved retry index");
        let lease = self
            .lease
            .take()
            .expect("prepared work retains its withdrawn resident");
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        prepared.retain_retry(retry, prepared.retry_attempt());
        lease.finish_parked_closing(closing);
        retire_owner_exit_detach(self.detach_retirement.take());
        prepared
    }

    pub(crate) fn commit_deferred(mut self) {
        assert!(matches!(
            self.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::PreparedContainment {
                prepared: Some(_),
                ..
            })
        ));
        assert!(self.retry.is_some());
        assert!(
            self.lease
                .as_ref()
                .expect("deferred work retains its withdrawn resident")
                .body()
                .deferred_owner_exit
                .is_none(),
            "one resident parks at most one deferred owner exit"
        );
        let work = self
            .work
            .take()
            .expect("an armed deferred selection retains its close transaction");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = work else {
            unreachable!("only prepared work can select host deferral")
        };
        let prepared = prepared.expect("deferred work retains its close transaction");
        let mut lease = self
            .lease
            .take()
            .expect("deferred work retains its withdrawn resident");
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        lease.clear_pending_service();
        lease.body_mut().deferred_owner_exit = Some(prepared);
        let _ = self
            .retry
            .take()
            .expect("deferred work retains its reserved retry index");
        lease.finish_parked_closing(closing);
        retire_owner_exit_detach(self.detach_retirement.take());
    }

    pub(crate) fn repark_override(mut self, attempt: u8, retry_not_before_ms: u64) {
        let work = self
            .work
            .as_mut()
            .expect("an armed override retry retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            attempt: pending_attempt,
            retry_not_before_ms: pending_deadline,
            ..
        } = work
        else {
            unreachable!("only a deferred override uses override retry parking")
        };
        *pending_attempt = attempt;
        *pending_deadline = retry_not_before_ms;
    }

    pub(crate) fn commit_override(mut self) -> (PreparedSelectedResidentTerminal, u8) {
        assert!(matches!(
            self.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::DeferredOverride {
                payload: DeferredOwnerExitOverride::Owned { reason: None },
                ..
            })
        ));
        assert!(self.retry.is_some());
        assert!(self.lease.is_some());
        let work = self
            .work
            .take()
            .expect("an armed override retry retains its prepared transaction");
        let retry = self
            .retry
            .take()
            .expect("an armed override retry retains index capacity");
        let lease = self
            .lease
            .take()
            .expect("an armed override retry retains its withdrawn resident");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            mut prepared,
            payload,
            attempt,
            retry_not_before_ms: _,
        } = work
        else {
            unreachable!("only a deferred override commits a prepared transaction")
        };
        debug_assert!(matches!(
            payload,
            DeferredOwnerExitOverride::Owned { reason: None }
        ));
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        prepared.retain_retry(retry, attempt);
        lease.finish_parked_closing(closing);
        retire_owner_exit_detach(self.detach_retirement.take());
        (prepared, attempt)
    }

    pub(crate) fn commit_override_containment(mut self) -> PreparedSelectedResidentTerminal {
        assert!(matches!(
            self.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::DeferredOverride { .. })
        ));
        assert!(self.retry.is_some());
        assert!(self.lease.is_some());
        let work = self
            .work
            .take()
            .expect("an armed override containment retains its transaction");
        let retry = self
            .retry
            .take()
            .expect("an armed override containment retains index capacity");
        let lease = self
            .lease
            .take()
            .expect("an armed override containment retains its resident");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            mut prepared,
            attempt,
            ..
        } = work
        else {
            unreachable!("only a deferred override reaches this containment")
        };
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        prepared.retain_retry(retry, attempt);
        lease.finish_parked_closing(closing);
        retire_owner_exit_detach(self.detach_retirement.take());
        prepared
    }
}

impl Drop for PendingSelectedOwnerExitClaim<'_> {
    fn drop(&mut self) {
        #[cfg(feature = "beam")]
        let _terminal_ack = TerminalApplyAckRetirement(self.native_apply_ack.take());
        let Some(mut lease) = self.lease.take() else {
            retire_owner_exit_detach(self.detach_retirement.take());
            return;
        };
        if self.post_prepared.is_none()
            && let Some(SelectedOwnerExitPostClose {
                owner_exit,
                closing,
                was_application_controller,
            }) = self.post_close.take()
        {
            let selected = match self.work.as_mut() {
                Some(ClaimedSelectedOwnerExitWork::Prepare { selected, .. })
                | Some(ClaimedSelectedOwnerExitWork::LivePanic { selected, .. }) => selected.take(),
                Some(
                    ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
                    | ClaimedSelectedOwnerExitWork::PreparedContainment { .. },
                )
                | None => None,
            }
            .expect("a handed-off process close retains its selected scheduler half");
            let SelectedResidentTerminal {
                prepared,
                reason,
                halted: _,
                retry: selected_retry,
            } = selected;
            debug_assert!(selected_retry.is_none());
            // Native-only shutdown has no application-controller policy.
            #[cfg(not(feature = "beam"))]
            let _ = was_application_controller;
            let mut prepared = prepared;
            prepared.cleanup.install_owner_exit(owner_exit);
            let mut prepared = PreparedSelectedResidentTerminal::new(
                prepared,
                PreparedSelectedResidentCloseState {
                    closing,
                    #[cfg(feature = "beam")]
                    was_application_controller,
                    containment: true,
                    retry: None,
                    retry_attempt: 0,
                    #[cfg(feature = "beam")]
                    exit_routes: None,
                    #[cfg(feature = "beam")]
                    exit_prepare_cursor: 0,
                    #[cfg(feature = "beam")]
                    exit_publish_cursor: 0,
                    #[cfg(feature = "beam")]
                    exit_port_batch: None,
                    #[cfg(feature = "beam")]
                    scheduler_cleanup_complete: false,
                    #[cfg(feature = "beam")]
                    schedule_close_handed_off: false,
                },
            );
            prepared.mark_contained_after_claim();
            let closing = lease.prepare_closing_disposition(
                &prepared.closing,
                prepared.prepared.cleanup.owner_exit(),
            );
            lease.body_mut().pending_owner_exit =
                Some(PendingSelectedResidentTerminal::PreparedContainment {
                    prepared,
                    retry_not_before_ms: 0,
                });
            if let Some(retry) = self.retry.take() {
                lease.commit_pending(retry);
            }
            drop(self.work.take());
            let _ = reason;
            let _ = selected_retry;
            drop(self.pending.take());
            let _ = self.reason.take();
            lease.finish_parked_closing(closing);
            retire_owner_exit_detach(self.detach_retirement.take());
            return;
        }
        if let Some(mut prepared) = self.post_prepared.take() {
            prepared.mark_contained_after_claim();
            let closing = lease.prepare_closing_disposition(
                &prepared.closing,
                prepared.prepared.cleanup.owner_exit(),
            );
            lease.body_mut().pending_owner_exit =
                Some(PendingSelectedResidentTerminal::PreparedContainment {
                    prepared,
                    retry_not_before_ms: 0,
                });
            if let Some(retry) = self.retry.take() {
                lease.commit_pending(retry);
            }
            drop(self.work.take());
            drop(self.pending.take());
            let _ = self.reason.take();
            lease.finish_parked_closing(closing);
            retire_owner_exit_detach(self.detach_retirement.take());
            return;
        }
        let (restored, closing) = if let Some(work) = self.work.take() {
            let closing = match &work {
                ClaimedSelectedOwnerExitWork::DeferredOverride { prepared, .. } => {
                    Some(lease.prepare_closing_disposition(
                        &prepared.closing,
                        prepared.prepared.cleanup.owner_exit(),
                    ))
                }
                ClaimedSelectedOwnerExitWork::PreparedContainment {
                    prepared: Some(prepared),
                    ..
                } => Some(lease.prepare_closing_disposition(
                    &prepared.closing,
                    prepared.prepared.cleanup.owner_exit(),
                )),
                ClaimedSelectedOwnerExitWork::Prepare { .. }
                | ClaimedSelectedOwnerExitWork::LivePanic { .. }
                | ClaimedSelectedOwnerExitWork::PreparedContainment { prepared: None, .. } => None,
            };
            (
                Some(match work {
                    ClaimedSelectedOwnerExitWork::Prepare {
                        selected,
                        containment,
                        pending_work_overflow,
                        attempt,
                        retry_not_before_ms,
                    } => {
                        let SelectedResidentTerminal {
                            prepared,
                            reason,
                            halted,
                            retry: selected_retry,
                        } = selected.expect("an armed prepare retry retains its selected terminal");
                        debug_assert!(selected_retry.is_none());
                        self.reason = Some(reason);
                        PendingSelectedResidentTerminal::Prepare {
                            prepared,
                            halted,
                            containment,
                            pending_work_overflow,
                            attempt,
                            retry_not_before_ms,
                        }
                    }
                    ClaimedSelectedOwnerExitWork::DeferredOverride {
                        prepared,
                        payload,
                        attempt,
                        retry_not_before_ms,
                    } => PendingSelectedResidentTerminal::DeferredOverride {
                        prepared,
                        payload,
                        attempt,
                        retry_not_before_ms,
                    },
                    ClaimedSelectedOwnerExitWork::LivePanic {
                        selected,
                        payload,
                        attempt,
                        retry_not_before_ms,
                    } => {
                        let SelectedResidentTerminal {
                            prepared,
                            reason,
                            halted,
                            retry: selected_retry,
                        } = selected.expect("an armed live panic retains its selected terminal");
                        assert!(!halted, "a live watcher panic is not a halt terminal");
                        debug_assert!(selected_retry.is_none());
                        self.reason = Some(reason);
                        PendingSelectedResidentTerminal::LivePanic {
                            prepared,
                            payload,
                            attempt,
                            retry_not_before_ms,
                        }
                    }
                    ClaimedSelectedOwnerExitWork::PreparedContainment {
                        prepared,
                        retry_not_before_ms,
                    } => PendingSelectedResidentTerminal::PreparedContainment {
                        prepared: prepared
                            .expect("an unwind containment retains its prepared close"),
                        retry_not_before_ms,
                    },
                }),
                closing,
            )
        } else {
            let pending = self.pending.take();
            let closing = pending.as_ref().and_then(|pending| {
                pending.prepared_closing().map(|prepared| {
                    lease.prepare_closing_disposition(
                        &prepared.closing,
                        prepared.prepared.cleanup.owner_exit(),
                    )
                })
            });
            (pending, closing)
        };
        if let Some(reason) = self.reason.take() {
            lease
                .body_mut()
                .process
                .restore_claimed_owner_exit_reason(reason);
        }
        if let Some(pending) = restored {
            lease.body_mut().pending_owner_exit = Some(pending);
        }
        if let Some(retry) = self.retry.take() {
            lease.commit_pending(retry);
        }
        if let Some(closing) = closing {
            lease.finish_parked_closing(closing);
        } else {
            lease.finish_parked();
        }
        retire_owner_exit_detach(self.detach_retirement.take());
    }
}

pub(crate) fn claim_due_pending_owner_exit_from_store(
    residents: &mut ResidentStore,
    now_ms: u64,
) -> Option<PendingSelectedOwnerExitClaim<'_>> {
    residents
        .claim_current_thread()
        .expect("owner-exit retries are claimed on their Store home");
    let candidates = residents.pending_len(PendingResidentKind::OwnerExit);
    for _ in 0..candidates {
        let deadline = residents
            .pending_owner_exit_front()
            .expect("a counted owner-exit retry retains its indexed front")
            .1;
        if deadline > now_ms {
            residents.rotate_pending_owner_exit_front();
            continue;
        }
        let (lease, retry) = residents
            .claim_pending_owner_exit_front()
            .expect("a validated owner-exit front remains claimable")
            .expect("a counted owner-exit retry retains its resident");
        return Some(arm_pending_owner_exit_claim(lease, retry));
    }
    None
}

pub(crate) fn arm_pending_owner_exit_claim(
    lease: RunLease<'_>,
    retry: PreparedPendingResident,
) -> PendingSelectedOwnerExitClaim<'_> {
    let mut claim = PendingSelectedOwnerExitClaim {
        lease: Some(lease),
        pending: None,
        reason: None,
        work: None,
        retry: Some(retry),
        post_close: None,
        post_prepared: None,
        detach_retirement: None,
        #[cfg(feature = "beam")]
        native_apply_ack: None,
    };
    let needs_reason = matches!(
        claim
            .lease
            .as_ref()
            .expect("an armed retry retains its resident")
            .body()
            .pending_owner_exit
            .as_ref(),
        Some(
            PendingSelectedResidentTerminal::Admission(_)
                | PendingSelectedResidentTerminal::Prepare { .. }
                | PendingSelectedResidentTerminal::LivePanic { .. }
        )
    );
    assert_eq!(
        claim
            .lease
            .as_ref()
            .expect("an armed retry retains its resident")
            .body()
            .process
            .has_pending_owner_exit_reason(),
        needs_reason,
        "one indexed owner-exit purpose retains the exact process root contract"
    );
    assert!(
        claim
            .lease
            .as_ref()
            .expect("an armed retry retains its resident")
            .body()
            .pending_owner_exit
            .is_some(),
        "an indexed owner-exit retry retains its attachment"
    );
    claim.pending = claim
        .lease
        .as_mut()
        .expect("an armed retry retains its resident")
        .body_mut()
        .pending_owner_exit
        .take();
    if needs_reason {
        claim.reason = Some(
            claim
                .lease
                .as_mut()
                .expect("an armed retry retains its resident")
                .body_mut()
                .process
                .take_pending_owner_exit_reason(),
        );
    }
    if matches!(
        claim.pending,
        Some(PendingSelectedResidentTerminal::Admission(_))
    ) {
        return claim;
    }
    let transition = match (claim.pending.take(), claim.reason.take()) {
        (
            Some(PendingSelectedResidentTerminal::Prepare {
                prepared,
                halted,
                containment,
                pending_work_overflow,
                attempt,
                retry_not_before_ms,
            }),
            Some(reason),
        ) => Ok(ClaimedSelectedOwnerExitWork::Prepare {
            selected: Some(SelectedResidentTerminal {
                prepared,
                reason,
                halted,
                retry: None,
            }),
            containment,
            pending_work_overflow,
            attempt,
            retry_not_before_ms,
        }),
        (
            Some(PendingSelectedResidentTerminal::DeferredOverride {
                prepared,
                payload,
                attempt,
                retry_not_before_ms,
            }),
            None,
        ) => Ok(ClaimedSelectedOwnerExitWork::DeferredOverride {
            prepared,
            payload,
            attempt,
            retry_not_before_ms,
        }),
        (
            Some(PendingSelectedResidentTerminal::LivePanic {
                prepared,
                payload,
                attempt,
                retry_not_before_ms,
            }),
            Some(reason),
        ) => Ok(ClaimedSelectedOwnerExitWork::LivePanic {
            selected: Some(SelectedResidentTerminal {
                prepared,
                reason,
                halted: false,
                retry: None,
            }),
            payload,
            attempt,
            retry_not_before_ms,
        }),
        (
            Some(PendingSelectedResidentTerminal::PreparedContainment {
                prepared,
                retry_not_before_ms,
            }),
            None,
        ) => Ok(ClaimedSelectedOwnerExitWork::PreparedContainment {
            prepared: Some(prepared),
            retry_not_before_ms,
        }),
        (pending, reason) => Err((pending, reason)),
    };
    match transition {
        Ok(work) => claim.work = Some(work),
        Err((pending, reason)) => {
            claim.pending = pending;
            claim.reason = reason;
            panic!("an indexed owner-exit retry changed purpose during withdrawal");
        }
    }
    claim
}

pub(crate) fn retire_owner_exit_detach(
    cancellation: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) {
    if let Some(cancellation) = cancellation
        && let Err(payload) = cancellation.retire()
    {
        crate::host_attachment::retire_panic_contained(payload);
    }
}

#[cfg(feature = "beam")]
pub(crate) fn claim_selected_pending_owner_exit_from_store<'store>(
    residents: &'store mut ResidentStore,
    now_ms: u64,
    exact: Option<(&DreamPid, dreamvm_process::DirectoryGeneration)>,
) -> Option<PendingSelectedOwnerExitClaim<'store>> {
    match exact {
        None => claim_due_pending_owner_exit_from_store(residents, now_ms),
        Some((pid, generation)) => {
            let (lease, retry) = residents
                .claim_pending_owner_exit_pid(pid, generation, now_ms)
                .expect("an immediate terminal retains its exact pending owner-exit authority")?;
            Some(arm_pending_owner_exit_claim(lease, retry))
        }
    }
}

pub(crate) fn due_pending_owner_exit_pid(
    residents: &mut ResidentStore,
    now_ms: u64,
) -> Option<DreamPid> {
    let candidates = residents.pending_len(PendingResidentKind::OwnerExit);
    for _ in 0..candidates {
        let (pid, deadline) = residents
            .pending_owner_exit_front()
            .expect("a counted owner-exit retry retains its indexed front");
        if deadline <= now_ms {
            return Some(pid.clone());
        }
        residents.rotate_pending_owner_exit_front();
    }
    None
}

pub(crate) enum ClaimedSelectedOwnerExitAdvance {
    Prepared,
    Deferred,
    Rejected(SelectedOwnerExitPrepareDisposition),
    Contained,
}

/// Mark a rejected selected terminal for containment and report whether its
/// current claim can safely make the immediate retry. A failed detach keeps
/// its cancellation on the claim until the RunLease is released, so that case
/// must repark and retry from a fresh claim.
pub(crate) fn arm_claimed_owner_exit_containment_retry(
    claim: &mut PendingSelectedOwnerExitClaim<'_>,
    disposition: SelectedOwnerExitPrepareDisposition,
) -> bool {
    if !matches!(
        disposition,
        SelectedOwnerExitPrepareDisposition::Capacity
            | SelectedOwnerExitPrepareDisposition::Invariant
    ) {
        return false;
    }
    match claim
        .work
        .as_mut()
        .expect("a rejected selected claim retains its pending purpose")
    {
        ClaimedSelectedOwnerExitWork::Prepare {
            selected,
            containment,
            ..
        } => {
            *containment = true;
            selected
                .as_mut()
                .expect("containment retains its selected terminal")
                .replace_reason(ExitReason::SystemLimit);
        }
        ClaimedSelectedOwnerExitWork::LivePanic {
            selected, payload, ..
        } => {
            payload.require_containment();
            selected
                .as_mut()
                .expect("containment retains its selected terminal")
                .replace_reason(ExitReason::SystemLimit);
        }
        _ => unreachable!("only selected preparation can enter containment"),
    }
    claim.detach_retirement.is_none()
}

/// Advance cold-storage admission without withdrawing a terminal input first.
/// The armed canonical claim restores its original phase and root on refusal.
pub(crate) fn admit_pending_terminal_cleanup(
    hosts: &mut HostAttachmentStore,
    fibers: &NativeFiberRegistry,
    #[cfg(feature = "beam")] registries: Option<&dreamvm_bif_erlang::vm_registries::VmRegistries>,
    claim: &mut PendingSelectedOwnerExitClaim<'_>,
    now_ms: u64,
) {
    let lease = claim
        .lease
        .as_mut()
        .expect("admission retains its resident lease");
    let Some(PendingSelectedResidentTerminal::Admission(admission)) = claim.pending.as_mut() else {
        unreachable!("the admission driver retains its original purpose")
    };
    assert_eq!(lease.address().directory_generation(), admission.directory);
    #[cfg(feature = "beam")]
    let (preparation, native_policy) = match admission.take_cleanup() {
        Some((cleanup, policy)) => (
            prepare_resident_terminal_with_cleanup(lease, hosts, fibers, cleanup),
            Some(policy),
        ),
        None => (prepare_resident_terminal(lease, hosts, fibers), None),
    };
    #[cfg(not(feature = "beam"))]
    let preparation = prepare_resident_terminal(lease, hosts, fibers);
    let mut prepared = match preparation {
        Ok(prepared) => prepared,
        Err(ResidentTerminalPrepareError::CleanupAllocation) => {
            admission.attempt = admission.attempt.saturating_add(1);
            admission.retry_not_before_ms =
                now_ms.saturating_add(selected_owner_exit_retry_delay_ms(admission.attempt));
            return;
        }
        Err(error) => panic!("qualified terminal admission changed its invariant: {error:?}"),
    };
    // The cold owner exists before the move-only inputs leave the claim.
    let Some(PendingSelectedResidentTerminal::Admission(mut admission)) = claim.pending.take()
    else {
        unreachable!("accepted admission consumes one retained purpose")
    };
    prepared.force_immediate = admission.force_immediate;
    #[cfg(feature = "beam")]
    if let Some(ack) = admission.take_apply_ack() {
        assert!(
            prepared.cleanup.native_apply_ack.is_none(),
            "one apply completion producer"
        );
        prepared.cleanup.native_apply_ack = Some(ack);
    }
    prepared.absorb_holder_drop_panic = admission.containment;
    #[cfg(feature = "beam")]
    {
        prepared.holder_drop_panic = prepared
            .cleanup
            .native_apply_incident
            .take()
            .or_else(|| admission.take_incident());
    }
    #[cfg(not(feature = "beam"))]
    {
        prepared.holder_drop_panic = admission.incident.take();
    }
    #[cfg(feature = "beam")]
    {
        prepared.port_signal_terminal = admission.port_signal_terminal;
        prepared.schedule_exit_entry_published = admission.schedule_exit_entry_published;
        match snapshot_selected_exit_trace(registries, lease.process()) {
            Ok((routes, incident)) => {
                prepared.cleanup.exit_traces = routes;
                retain_first_panic(
                    incident.map_or(Ok(()), Err),
                    &mut prepared.holder_drop_panic,
                );
            }
            Err(()) => prepared.exit_trace_snapshot_pending = true,
        }
    }
    let reason = {
        let reason = claim
            .reason
            .take()
            .expect("resident admission retains its original reason root");
        prepared.host_exit_policy = if reason.is_kill() {
            crate::host_attachment::HostTerminalExitPolicy::UntrappableKill
        } else {
            #[cfg(feature = "beam")]
            if let Some(policy) = native_policy {
                policy
            } else {
                crate::host_attachment::HostTerminalExitPolicy::Orderly
            }
            #[cfg(not(feature = "beam"))]
            {
                crate::host_attachment::HostTerminalExitPolicy::Orderly
            }
        };
        if matches!(
            &prepared.attachment,
            PreparedTerminalAttachment::RustHost(_)
        ) {
            let pid = lease.process().pid.clone();
            if hosts.receive_trace_pending(&pid) {
                assert!(hosts.arm_exit_behind_receive_trace(
                    &pid,
                    admission.directory,
                    match lease.terminal_attachment() {
                        ResidentTerminalAttachment::RustHost(key) => key,
                        _ => unreachable!("a prepared host retains its attachment"),
                    }
                ));
            }
        }
        reason
    };
    claim.work = Some(ClaimedSelectedOwnerExitWork::Prepare {
        selected: Some(SelectedResidentTerminal {
            prepared,
            reason,
            halted: false,
            retry: None,
        }),
        containment: admission.containment,
        pending_work_overflow: admission.pending_work_overflow,
        attempt: admission.attempt,
        retry_not_before_ms: now_ms,
    });
}

/// Import a published birth's final token before a pre-entry exit fanout.
/// The same pending plan protects every detached source until physical close.
#[cfg(feature = "beam")]
pub(crate) fn install_pending_birth_terminal_token(
    state: &ProcessState,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
    lease: &mut RunLease<'_>,
) -> bool {
    let Ok(mut pending) = lease.claim_selected_birth_terminal_intent() else {
        return true;
    };
    let Some(token) = pending.seq_trace() else {
        return true;
    };
    let label = token.label.clone();
    let metadata = token.metadata.clone();
    let mut owned = Vec::new();
    if owned.try_reserve_exact(1).is_err() {
        return false;
    }
    owned.push(label);
    let mut owned = Some(owned);
    let Ok(plan) = PreparedTermBuildPlan::build(1, |builder, roots| {
        let label = builder.existing(
            roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        builder.select_result(label)
    }) else {
        return false;
    };
    let mut plan = Some(plan);
    let term_lease = state.term_domain_lease();
    let atoms = state.arc_atom_table();
    let state_roots = state.gc_root_authorities();
    pending.with_heap_scope(|process, mut heap_scope, store| {
        if hosts.contains(&process.pid) || fibers.contains(&process.pid) {
            return false;
        }
        if process.prepare_selected_seq_trace_default().is_err() {
            return false;
        }
        let root_plan = RootCountPlan::taskless(process);
        let inventory = RunningRootInventory::new(
            RootScope::split_taskless(
                process,
                TasklessResidentRootAuthorities {
                    state: state_roots,
                    store,
                },
                TasklessNativeOwnerAuthority {
                    absence: NativeOwnerAbsence {
                        host_attachments: hosts,
                        fibers,
                    },
                },
            ),
            root_plan,
        );
        let mut zero = None;
        let installer = match heap_scope.prepare_guarded_owned_term_term_build(
            term_lease,
            &mut owned,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            |admission| {
                let inventory = inventory.admit(admission)?;
                let (roots, zero_roots) = inventory.into_process_region_install_parts();
                zero = Some(zero_roots);
                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
            },
        ) {
            Ok(installer) => installer,
            Err(_) => return false,
        };
        let Ok(commit) = installer.install_recoverable() else {
            return false;
        };
        let (built, _, _, incident) = commit.into_parts();
        drop(zero);
        process.commit_selected_spawn_seq_trace(built, metadata, heap_scope.nil());
        report_running_resident_stateless_build_retirement(
            incident,
            "spawn-request-terminal-token",
        );
        true
    })
}

/// Advance selected fanout while the pending claim remains armed.
///
/// The claim owns the move-only source until fanout succeeds. It then changes
/// purpose to prepared containment before invoking startup or host selection,
/// so unwind on either side of the directory close claim leaves one restorable
/// persistent state rather than an empty retry index.
pub(crate) fn advance_claimed_selected_owner_exit(
    state: &mut ProcessState,
    host_attachments: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    claim: &mut PendingSelectedOwnerExitClaim<'_>,
    containment: bool,
) -> ClaimedSelectedOwnerExitAdvance {
    #[cfg(feature = "beam")]
    if claim
        .lease
        .as_ref()
        .is_some_and(RunLease::beam_birth_reply_pending)
        && matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::Prepare { .. })
        )
    {
        // Keep the same selected terminal and retry seat before any fanout.
        // Exact StartupClose has already claimed its existing ticket, so
        // cancellation proceeds without opening first-opcode eligibility.
        return ClaimedSelectedOwnerExitAdvance::Rejected(
            SelectedOwnerExitPrepareDisposition::Retry,
        );
    }
    #[cfg(feature = "beam")]
    if let (
        Some(lease),
        Some(ClaimedSelectedOwnerExitWork::Prepare {
            selected: Some(selected),
            ..
        }),
    ) = (claim.lease.as_mut(), claim.work.as_mut())
        && !selected.prepared.birth_seq_trace_installed
    {
        if !install_pending_birth_terminal_token(state, host_attachments, fibers, lease) {
            return ClaimedSelectedOwnerExitAdvance::Rejected(
                SelectedOwnerExitPrepareDisposition::Retry,
            );
        }
        selected.prepared.birth_seq_trace_installed = true;
        if lease.execution_kind() == ResidentExecutionKind::PendingSpawn
            && selected
                .prepared
                .reproject_selected_holder(
                    lease,
                    state.term_domain_lease(),
                    host_attachments,
                    fibers,
                )
                .is_err()
        {
            return ClaimedSelectedOwnerExitAdvance::Rejected(
                SelectedOwnerExitPrepareDisposition::Invariant,
            );
        }
    }
    let containment = containment
        || matches!(
            claim.work.as_ref(),
            Some(ClaimedSelectedOwnerExitWork::Prepare {
                containment: true,
                ..
            })
        );
    {
        let (lease, work, post_close, detach_retirement) = (
            &mut claim.lease,
            &mut claim.work,
            &mut claim.post_close,
            &mut claim.detach_retirement,
        );
        let lease = lease
            .as_mut()
            .expect("an armed selected claim retains its withdrawn resident");
        let work = work
            .as_mut()
            .expect("an armed selected claim retains its pending purpose");
        let prepared = match work {
            ClaimedSelectedOwnerExitWork::Prepare { selected, .. } => {
                let SelectedResidentTerminal {
                    prepared,
                    reason,
                    halted,
                    retry: _,
                } = selected
                    .as_mut()
                    .expect("active preparation retains its selected terminal");
                let pid = prepared.pid.clone();
                let directory = prepared.directory;
                #[cfg(feature = "beam")]
                let status = prepared.cleanup.active_status_replacement.clone();
                #[cfg(not(feature = "beam"))]
                let status = None;
                #[cfg(not(feature = "beam"))]
                let mut native_exit_trace = Vec::new();
                #[cfg(not(feature = "beam"))]
                let mut native_replacement = None;
                let callback_owned = matches!(
                    &prepared.attachment,
                    PreparedTerminalAttachment::RustHost(host)
                        if host_attachments.callback_exit_waiting(host)
                );
                let supplemental = dreamvm_process::SelectedOwnerExitSupplementalRoles::new(
                    lease.body().startup_cleanup.is_some() && !prepared.startup_selected,
                    matches!(
                        &prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ) && !callback_owned,
                    matches!(
                        &prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                );
                let cleanup = &mut **prepared.cleanup;
                prepare_selected_owner_exit_close_on_lease(
                    state,
                    lease,
                    &pid,
                    directory,
                    *halted,
                    reason,
                    supplemental,
                    {
                        #[cfg(feature = "beam")]
                        {
                            &mut cleanup.exit_traces
                        }
                        #[cfg(not(feature = "beam"))]
                        {
                            &mut native_exit_trace
                        }
                    },
                    {
                        #[cfg(feature = "beam")]
                        {
                            &mut cleanup.active_reason_replacement
                        }
                        #[cfg(not(feature = "beam"))]
                        {
                            &mut native_replacement
                        }
                    },
                    status,
                    &mut cleanup.trace_lifecycle,
                    post_close,
                    detach_retirement,
                )
            }
            ClaimedSelectedOwnerExitWork::LivePanic { selected, .. } if containment => {
                let selected = selected
                    .as_mut()
                    .expect("live panic containment retains its selected seed");
                selected.prepared.force_immediate = true;
                let mut no_replacement = None;
                #[cfg(not(feature = "beam"))]
                let mut native_exit_trace = Vec::new();
                let callback_owned = matches!(
                    &selected.prepared.attachment,
                    PreparedTerminalAttachment::RustHost(host)
                        if host_attachments.callback_exit_waiting(host)
                );
                let supplemental = dreamvm_process::SelectedOwnerExitSupplementalRoles::new(
                    lease.body().startup_cleanup.is_some() && !selected.prepared.startup_selected,
                    matches!(
                        &selected.prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ) && !callback_owned,
                    matches!(
                        &selected.prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                );
                let pid = selected.prepared.pid.clone();
                let directory = selected.prepared.directory;
                let cleanup = &mut **selected.prepared.cleanup;
                prepare_selected_owner_exit_close_on_lease(
                    state,
                    lease,
                    &pid,
                    directory,
                    selected.halted,
                    &selected.reason,
                    supplemental,
                    {
                        #[cfg(feature = "beam")]
                        {
                            &mut cleanup.exit_traces
                        }
                        #[cfg(not(feature = "beam"))]
                        {
                            &mut native_exit_trace
                        }
                    },
                    &mut no_replacement,
                    None,
                    &mut cleanup.trace_lifecycle,
                    post_close,
                    detach_retirement,
                )
            }
            ClaimedSelectedOwnerExitWork::LivePanic {
                selected,
                payload: LivePanicOwnerExitPayload::Owned { reason, .. },
                ..
            } => {
                let selected = selected
                    .as_mut()
                    .expect("live panic fanout retains its selected seed");
                #[cfg(not(feature = "beam"))]
                let mut native_exit_trace = Vec::new();
                let callback_owned = matches!(
                    &selected.prepared.attachment,
                    PreparedTerminalAttachment::RustHost(host)
                        if host_attachments.callback_exit_waiting(host)
                );
                let supplemental = dreamvm_process::SelectedOwnerExitSupplementalRoles::new(
                    lease.body().startup_cleanup.is_some() && !selected.prepared.startup_selected,
                    matches!(
                        &selected.prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ) && !callback_owned,
                    matches!(
                        &selected.prepared.attachment,
                        PreparedTerminalAttachment::RustHost(host) if host.is_live()
                    ),
                );
                let pid = selected.prepared.pid.clone();
                let directory = selected.prepared.directory;
                let cleanup = &mut **selected.prepared.cleanup;
                prepare_selected_owner_exit_close_on_lease(
                    state,
                    lease,
                    &pid,
                    directory,
                    selected.halted,
                    &selected.reason,
                    supplemental,
                    {
                        #[cfg(feature = "beam")]
                        {
                            &mut cleanup.exit_traces
                        }
                        #[cfg(not(feature = "beam"))]
                        {
                            &mut native_exit_trace
                        }
                    },
                    reason,
                    Some(ExitStatusReason {
                        is_normal: reason.as_ref().is_some_and(|reason| {
                            reason
                                .as_portable_atom()
                                .is_some_and(|atom| atom.as_str() == "normal")
                        }),
                    }),
                    &mut cleanup.trace_lifecycle,
                    post_close,
                    detach_retirement,
                )
            }
            ClaimedSelectedOwnerExitWork::LivePanic {
                payload: LivePanicOwnerExitPayload::Rootless { .. },
                ..
            } => unreachable!("live panic fanout follows direct owned reason build"),
            ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
            | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                unreachable!("selected fanout receives its exact pending purpose")
            }
        };
        match prepared {
            Ok(()) => {}
            Err(failure) => {
                return ClaimedSelectedOwnerExitAdvance::Rejected(failure.disposition());
            }
        }
    }
    {
        let work = claim
            .work
            .as_mut()
            .expect("a close-claimed retry retains its selected source");
        let (selected, retry_attempt) = match work {
            ClaimedSelectedOwnerExitWork::Prepare {
                selected, attempt, ..
            }
            | ClaimedSelectedOwnerExitWork::LivePanic {
                selected, attempt, ..
            } => (selected, *attempt),
            ClaimedSelectedOwnerExitWork::DeferredOverride { .. }
            | ClaimedSelectedOwnerExitWork::PreparedContainment { .. } => {
                unreachable!("only a selected source reaches close assembly")
            }
        };
        assemble_selected_owner_exit_post_close(
            selected,
            &mut claim.post_close,
            &mut claim.post_prepared,
            retry_attempt,
        );
    }
    let prior = claim
        .work
        .replace(ClaimedSelectedOwnerExitWork::PreparedContainment {
            prepared: claim.post_prepared.take(),
            retry_not_before_ms: 0,
        });
    drop(prior);

    {
        let lease = claim
            .lease
            .as_mut()
            .expect("lifecycle commit retains its withdrawn resident");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = claim
            .work
            .as_mut()
            .expect("lifecycle commit retains prepared containment")
        else {
            unreachable!("close assembly installs prepared containment")
        };
        let prepared = prepared
            .as_mut()
            .expect("prepared containment retains its process close");
        let closing = lease
            .prepare_closing_disposition(&prepared.closing, prepared.prepared.cleanup.owner_exit());
        let source_retirement = lease.with_prepared_closing_resident(&closing, |resident, _| {
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            dreamvm_process::commit_prepared_selected_owner_exit_lifecycle(
                &mut context,
                prepared.prepared.cleanup.owner_exit_mut(),
            )
        });
        prepared.retain_preclose_panic(source_retirement);
    }

    let selection = {
        let lease = claim
            .lease
            .as_mut()
            .expect("prepared claim retains its withdrawn resident");
        let work = claim
            .work
            .as_mut()
            .expect("prepared claim retains its containment state");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = work else {
            unreachable!("prepared fanout installs its containment state")
        };
        prepared
            .as_mut()
            .expect("prepared containment retains its transaction")
            .select_supplemental_roles(lease, host_attachments)
    };
    #[cfg(feature = "beam")]
    {
        let Some(ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. }) =
            claim.work.as_mut()
        else {
            unreachable!("a selected original hook retains its prepared owner")
        };
        claim.native_apply_ack = prepared
            .as_mut()
            .expect("selected close")
            .prepared
            .cleanup
            .native_apply_ack
            .take();
    }
    let selection = match selection {
        Ok(selection) => selection,
        Err(_) => {
            let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = claim
                .work
                .as_mut()
                .expect("failed supplemental selection retains prepared containment")
            else {
                unreachable!("supplemental selection retains prepared work")
            };
            prepared
                .as_mut()
                .expect("failed supplemental selection retains its close")
                .mark_contained_after_claim();
            return ClaimedSelectedOwnerExitAdvance::Contained;
        }
    };
    if selection == ResidentTerminalSelection::Deferred {
        return ClaimedSelectedOwnerExitAdvance::Deferred;
    }

    let holder_result = {
        let lease = claim
            .lease
            .as_mut()
            .expect("prepared claim retains its withdrawn resident");
        let work = claim
            .work
            .as_mut()
            .expect("prepared claim retains its containment state");
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = work else {
            unreachable!("holder settlement follows prepared fanout")
        };
        let prepared = prepared
            .as_mut()
            .expect("holder settlement retains its prepared close");
        #[cfg(feature = "beam")]
        let preserve_beam = lease.execution_kind() == ResidentExecutionKind::Beam
            && matches!(
                prepared.prepared.attachment,
                PreparedTerminalAttachment::None
            );
        #[cfg(not(feature = "beam"))]
        let preserve_beam = false;
        if preserve_beam {
            #[cfg(feature = "beam")]
            if prepared.prepared.port_signal_terminal
                && !prepared.prepared.cleanup.has_active_completion()
            {
                let completion = crate::run_loop::PendingActiveBeamCompletion::port_signal_exit(
                    prepared.pid().clone(),
                    prepared.reason().clone(),
                );
                prepared.prepared.cleanup.set_active_completion(completion);
            }
            // A BEAM terminal keeps its Task and roots until physical close.
            // Only external execution attachments need taskless reprojection.
            Ok(())
        } else {
            prepared
                .prepared
                .reproject_selected_holder(
                    lease,
                    state.term_domain_lease(),
                    host_attachments,
                    fibers,
                )
                .map_err(|_| ())
        }
    };
    if holder_result.is_err() {
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = claim
            .work
            .as_mut()
            .expect("failed holder settlement retains prepared containment")
        else {
            unreachable!("holder settlement retains prepared work")
        };
        prepared
            .as_mut()
            .expect("failed holder settlement retains its close")
            .mark_contained_after_claim();
        return ClaimedSelectedOwnerExitAdvance::Contained;
    }
    if containment {
        let ClaimedSelectedOwnerExitWork::PreparedContainment { prepared, .. } = claim
            .work
            .as_mut()
            .expect("containment retains prepared work")
        else {
            unreachable!("containment follows prepared fanout")
        };
        prepared
            .as_mut()
            .expect("containment retains its prepared close")
            .mark_contained();
        ClaimedSelectedOwnerExitAdvance::Contained
    } else {
        ClaimedSelectedOwnerExitAdvance::Prepared
    }
}

/// Advance one deferred terminal-producer panic without surrendering its
/// armed retry carrier.
///
/// The payload moves through rootless, resident-rooted, and immutable-owned
/// stages. Every fallible boundary precedes the next ownership transition, so
/// dropping `claim` always restores one complete retry state.
pub(crate) fn advance_deferred_owner_exit_override(
    state: &ProcessState,
    host_attachments: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    claim: &mut PendingSelectedOwnerExitClaim<'_>,
) -> Result<(), DeferredOwnerExitOverrideFailure> {
    let pid = {
        let work = claim
            .work
            .as_ref()
            .expect("an armed deferred override retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride { prepared, .. } = work else {
            unreachable!("the deferred override driver receives its exact purpose")
        };
        prepared.pid().clone()
    };

    // The callback already settled before this retry was parked. Refresh and
    // destroy its exact tombstone first, then rewrite the still-withdrawn body
    // to Taskless. Later retries observe `None` and repeat no callback or drop.
    {
        let (lease, work) = (&mut claim.lease, &mut claim.work);
        let lease = lease
            .as_mut()
            .expect("an armed deferred override retains its withdrawn resident");
        let work = work
            .as_mut()
            .expect("an armed deferred override retains its prepared close");
        let ClaimedSelectedOwnerExitWork::DeferredOverride { prepared, .. } = work else {
            unreachable!("the deferred override driver receives its exact purpose")
        };
        prepared
            .prepared
            .reproject_selected_holder(lease, state.term_domain_lease(), host_attachments, fibers)
            .map_err(|_| DeferredOwnerExitOverrideFailure::Invariant)?;
    }
    debug_assert!(!host_attachments.contains(&pid));
    debug_assert!(!fibers.contains(&pid));

    let is_rootless = matches!(
        claim.work.as_ref(),
        Some(ClaimedSelectedOwnerExitWork::DeferredOverride {
            payload: DeferredOwnerExitOverride::Rootless { .. },
            ..
        })
    );
    if is_rootless {
        let message = {
            let work = claim
                .work
                .as_ref()
                .expect("an armed deferred override retains its DTO");
            let ClaimedSelectedOwnerExitWork::DeferredOverride {
                payload: DeferredOwnerExitOverride::Rootless { message },
                ..
            } = work
            else {
                unreachable!("the rootless stage retains its bounded DTO")
            };
            message.clone()
        };
        let reason = match build_live_panic_reason(state.term_domain_lease(), message) {
            Ok(reason) => reason,
            Err((_payload, SelectedOwnerExitPrepareDisposition::Retry)) => {
                return Err(DeferredOwnerExitOverrideFailure::Retry);
            }
            Err((_payload, _)) => {
                return Err(DeferredOwnerExitOverrideFailure::Invariant);
            }
        };
        let work = claim
            .work
            .as_mut()
            .expect("the built override retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride { payload, .. } = work else {
            unreachable!("the deferred override driver retains its exact purpose")
        };
        *payload = DeferredOwnerExitOverride::Owned {
            reason: Some(reason),
        };
    }

    let replacement = {
        let work = claim
            .work
            .as_mut()
            .expect("the owned override retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            prepared,
            payload: DeferredOwnerExitOverride::Owned { reason },
            ..
        } = work
        else {
            unreachable!("the replacement stage retains one owned reason")
        };
        let replacement = reason
            .take()
            .expect("an uncommitted replacement retains its owned reason");
        prepared
            .prepared
            .cleanup
            .owner_exit_mut()
            .replace_deferred_reason(replacement)
    };
    if let Err(failure) = replacement {
        let retryable = failure.is_retryable_storage();
        let replacement = failure.into_replacement();
        let work = claim
            .work
            .as_mut()
            .expect("a rejected replacement retains its pending purpose");
        let ClaimedSelectedOwnerExitWork::DeferredOverride {
            payload: DeferredOwnerExitOverride::Owned { reason },
            ..
        } = work
        else {
            unreachable!("a rejected replacement restores its owned stage")
        };
        *reason = Some(replacement);
        return Err(if retryable {
            DeferredOwnerExitOverrideFailure::Retry
        } else {
            DeferredOwnerExitOverrideFailure::Invariant
        });
    }
    claim
        .lease
        .as_mut()
        .expect("the replaced deferred reason retains its resident")
        .process_mut()
        .transition_to_exiting(ExitStatusReason { is_normal: false });
    Ok(())
}

/// Selected owner-exit carriers prepared before external cleanup.
#[cfg(feature = "beam")]
// Keep complete relationship actions by value. Their retained trace storage
// is admitted before producer effects.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedScheduledExitTrace {
    Module(crate::selected_tracer_event::SelectedTracerEvent),
    Process(dreamvm_process::PreparedResidentSignalDelivery),
    Port(crate::task::PendingSelectedPortTrace),
    RoutedPort(crate::task::PendingRoutedPortTrace),
    Dropped,
}

/// Selected owner-exit carriers prepared before external cleanup.
pub(crate) struct PreparedSelectedResidentTerminal {
    pub(crate) prepared: PreparedResidentTerminal,
}

/// Original canonical link cohort and one refused ingress source, retained in
/// the already admitted terminal cleanup across retries. Accepted requests are
/// withdrawn once; target homes own their original reason until retirement.
#[cfg(feature = "beam")]
#[derive(Default)]
pub(crate) struct PreparedClassicPortExitProgress {
    pub(crate) ports: Option<Vec<PreparedPortExitEndpoint>>,
    next: usize,
    links_complete: bool,
    monitor_next: usize,
    pending_monitor: bool,
    awaiting: Option<dreamvm_port::PortOwnerExitReceipt>,
    pending: Option<(usize, PreparedPortOwnerExitPending)>,
}

/// Original link endpoint. Only an accepted start can route while unpublished;
/// its Home comes from the same exact-table reservation, never a Live lookup.
#[cfg(feature = "beam")]
pub(crate) struct PreparedPortExitEndpoint {
    pub(crate) port: dreamvm_term::Port,
    pub(crate) receipt: Option<dreamvm_port::PortOwnerExitReceipt>,
    pub(crate) admitted_home: Option<usize>,
}

// This terminal purpose retains only the two actual owner-exit operations.
// The generic Home carrier exists only while submitting the original source.
#[cfg(feature = "beam")]
pub(crate) struct PreparedPortOwnerExitPending {
    port: dreamvm_term::Port,
    call: PreparedPortOwnerExitCall,
    subject: DreamPid,
    domain: dreamvm_term::VmIdentityDomain,
    receipt: dreamvm_node_substrate::selected_port_home::SelectedPortOwnerExitCompletion,
}

#[cfg(feature = "beam")]
pub(crate) enum PreparedPortOwnerExitCall {
    Exit {
        port: dreamvm_term::Port,
        reason: OwnedTerm,
    },
    Demonitor {
        reference: dreamvm_term::Ref,
        options: dreamvm_port::ResidentPortDemonitorOptions,
    },
}

#[cfg(feature = "beam")]
impl PreparedPortOwnerExitPending {
    fn from_request(
        request: dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest,
    ) -> Self {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall, SelectedPortHomeDestination,
        };
        let dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
            command_execution: _,
            port,
            resume_ip,
            call,
            completion,
        } = request;
        assert_eq!(resume_ip, 0, "owner-exit ingress has no caller instruction");
        let call = match call {
            SelectedPortHomeCall::Call(dreamvm_port::ResidentPortCall::Exit { port, reason }) => {
                PreparedPortOwnerExitCall::Exit { port, reason }
            }
            SelectedPortHomeCall::Demonitor { reference, options } => {
                PreparedPortOwnerExitCall::Demonitor { reference, options }
            }
            _ => unreachable!("owner-exit refusal preserves its original purpose"),
        };
        let SelectedPortHomeDestination::OwnerExit {
            subject,
            domain,
            receipt,
        } = completion
        else {
            unreachable!("owner-exit refusal preserves its original completion")
        };
        Self {
            port,
            call,
            subject,
            domain,
            receipt,
        }
    }

    fn into_request(self) -> dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall, SelectedPortHomeDestination, SelectedPortHomeRequest,
        };
        let Self {
            port,
            call,
            subject,
            domain,
            receipt,
        } = self;
        SelectedPortHomeRequest {
            command_execution:
                dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
            port,
            resume_ip: 0,
            call: match call {
                PreparedPortOwnerExitCall::Exit { port, reason } => {
                    SelectedPortHomeCall::Call(dreamvm_port::ResidentPortCall::Exit {
                        port,
                        reason,
                    })
                }
                PreparedPortOwnerExitCall::Demonitor { reference, options } => {
                    SelectedPortHomeCall::Demonitor { reference, options }
                }
            },
            completion: SelectedPortHomeDestination::OwnerExit {
                subject,
                domain,
                receipt,
            },
        }
    }

    fn retire(self) -> std::thread::Result<()> {
        self.into_request().retire()
    }
}

#[cfg(feature = "beam")]
impl PreparedClassicPortExitProgress {
    fn is_empty(&self) -> bool {
        self.ports.is_none()
            && self.next == 0
            && !self.links_complete
            && self.monitor_next == 0
            && !self.pending_monitor
            && self.awaiting.is_none()
            && self.pending.is_none()
    }

    fn advance_cursor(&mut self) {
        if self.pending_monitor {
            self.monitor_next += 1;
        } else {
            self.next += 1;
        }
    }
}

/// One cold, guard-free global-table cleanup purpose in the existing terminal.
/// Its bounded scan retains identities; table rows remain canonically owned.
#[cfg(feature = "beam")]
pub(crate) struct PreparedEtsFixationExit {
    scan: dreamvm_ets::ResidentEtsFixationExitScan,
    request: Option<dreamvm_ets::ResidentEtsPreparedFixation>,
    retirement: Option<dreamvm_ets::ResidentEtsPreparedFixation>,
    displaced: Option<dreamvm_ets::ResidentEtsClearRetirement>,
    complete: bool,
}

#[cfg(feature = "beam")]
impl PreparedEtsFixationExit {
    fn advance(
        &mut self,
        registry: &dreamvm_ets::ResidentEtsRegistry,
        budget: usize,
    ) -> Result<bool, dreamvm_ets::ResidentEtsFixationRejection> {
        use dreamvm_ets::{
            ResidentEtsFixationExitStep as Step, ResidentEtsFixationRejection as Failure,
        };
        let state = self;
        if state.complete {
            return Ok(true);
        }
        if state.request.is_none() {
            match registry.advance_fixation_exit(&mut state.scan, budget)? {
                Step::Pending => return Ok(false),
                Step::Request(request) => state.request = Some(request),
                Step::Complete => {
                    state.complete = true;
                    return Ok(true);
                }
            }
        }
        let request = state
            .request
            .as_mut()
            .expect("the scan retains one exact release request");
        match registry.advance_fixation(request, budget) {
            Ok(false) => return Ok(false),
            Ok(true) => {}
            Err(Failure::Stale) => {
                let retry = request.retry_request();
                state.retirement = state.request.replace(retry);
                return Ok(false);
            }
            Err(failure) => return Err(failure),
        }
        match registry.commit_fixation(
            request,
            dreamvm_ets::ResidentEtsFixationTime {
                monotonic: 0,
                timestamp: [0; 3],
            },
        ) {
            Ok(displaced) => {
                state.displaced = displaced;
                state.retirement = state.request.take();
            }
            Err(Failure::Stale) => {
                let retry = request.retry_request();
                state.retirement = state.request.replace(retry);
            }
            Err(Failure::Badarg) => {
                // The exact table can disappear while the admitted scan yields.
                state.retirement = state.request.take();
            }
            Err(failure) => return Err(failure),
        }
        Ok(false)
    }

    fn retire_step(&mut self) -> std::thread::Result<()> {
        let mut first = None;
        retain_first_panic(
            self.retirement
                .take()
                .map_or(Ok(()), dreamvm_ets::ResidentEtsPreparedFixation::retire),
            &mut first,
        );
        retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.displaced.take()))),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }

    fn retire(mut self) -> std::thread::Result<()> {
        let mut first = None;
        retain_first_panic(self.retire_step(), &mut first);
        retain_first_panic(
            self.request
                .take()
                .map_or(Ok(()), dreamvm_ets::ResidentEtsPreparedFixation::retire),
            &mut first,
        );
        retain_first_panic(self.scan.retire(), &mut first);
        first.map_or(Ok(()), Err)
    }
}

/// Local teardown retains its exact scan until cleanup admission succeeds.
/// No resident or registry guard is held while waiting for allocator capacity.
#[cfg(feature = "beam")]
pub(crate) fn release_selected_ets_fixations_for_teardown(
    registry: &dreamvm_ets::ResidentEtsRegistry,
    pid: &DreamPid,
) -> std::thread::Result<()> {
    use dreamvm_ets::ResidentEtsFixationRejection as Failure;
    let mut attempt = 0;
    let scan = loop {
        match registry.begin_fixation_exit(pid.clone()) {
            Ok(scan) => break scan,
            Err(Failure::Allocation) => wait_selected_cleanup_admission(&mut attempt),
            Err(failure) => {
                panic!("local teardown fixation admission violates its invariant: {failure:?}")
            }
        }
    };
    let mut state = PreparedEtsFixationExit {
        scan,
        request: None,
        retirement: None,
        displaced: None,
        complete: false,
    };
    let mut first = None;
    loop {
        retain_first_panic(state.retire_step(), &mut first);
        match state.advance(registry, 64) {
            Ok(true) => break,
            Ok(false) => {
                attempt = 0;
                std::thread::yield_now();
            }
            Err(Failure::Allocation) => wait_selected_cleanup_admission(&mut attempt),
            Err(failure) => {
                panic!("local teardown fixation release violates its invariant: {failure:?}")
            }
        }
    }
    retain_first_panic(state.retire(), &mut first);
    first.map_or(Ok(()), Err)
}

#[cfg(feature = "beam")]
pub(crate) fn wait_selected_cleanup_admission(attempt: &mut u8) {
    *attempt = attempt.saturating_add(1);
    std::thread::sleep(std::time::Duration::from_millis(
        selected_owner_exit_retry_delay_ms(*attempt),
    ));
}

pub(crate) struct PreparedSelectedResidentCloseState {
    pub(crate) closing: PreparedClosingResident,
    #[cfg(feature = "beam")]
    pub(crate) was_application_controller: bool,
    pub(crate) containment: bool,
    pub(crate) retry: Option<PreparedPendingResident>,
    pub(crate) retry_attempt: u8,
    #[cfg(feature = "beam")]
    pub(crate) exit_routes: Option<Vec<SelectedScheduledExitTrace>>,
    #[cfg(feature = "beam")]
    pub(crate) exit_prepare_cursor: usize,
    #[cfg(feature = "beam")]
    pub(crate) exit_publish_cursor: usize,
    #[cfg(feature = "beam")]
    pub(crate) exit_port_batch: Option<dreamvm_port::PreparedSelectedTracePortBatch>,
    #[cfg(feature = "beam")]
    scheduler_cleanup_complete: bool,
    #[cfg(feature = "beam")]
    schedule_close_handed_off: bool,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedTerminalStateForward {
    code: Option<dreamvm_interp::ResidentCodeMutationRetirementForward>,
    code_box: Option<
        allocator_api2::boxed::Box<
            [Option<dreamvm_interp::ResidentCodeMutationRetirementTransfer>; 1],
            dreamvm_alloc::OriginAllocator,
        >,
    >,
    ets: Option<dreamvm_interp::ResidentEtsClearRetirementOwnerForward>,
    materialization: Option<crate::task::ResidentMaterializationSeatForward>,
    active_completion_box: Option<
        allocator_api2::boxed::Box<
            [Option<crate::run_loop::PendingActiveBeamCompletionFlight>; 1],
            dreamvm_alloc::OriginAllocator,
        >,
    >,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedTerminalStateInverse {
    code: Option<dreamvm_interp::ResidentCodeMutationRetirementInverse>,
    code_box: Option<
        allocator_api2::boxed::Box<
            [Option<dreamvm_interp::ResidentCodeMutationRetirement>; 1],
            dreamvm_alloc::OriginAllocator,
        >,
    >,
    ets: Option<dreamvm_interp::ResidentEtsClearRetirementOwnerInverse>,
    materialization: Option<crate::task::ResidentMaterializationSeatInverse>,
    active_completion_box: Option<
        allocator_api2::boxed::Box<
            [Option<crate::run_loop::PendingActiveBeamCompletion>; 1],
            dreamvm_alloc::OriginAllocator,
        >,
    >,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedTerminalOwnerForward {
    values: Vec<PreparedTerminalCleanupFlight>,
    forward: Vec<PreparedTerminalStateForward>,
    inverse: Vec<PreparedTerminalStateInverse>,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedTerminalOwnerInverse {
    values:
        allocator_api2::vec::Vec<PreparedResidentTerminalCleanup, dreamvm_alloc::OriginAllocator>,
    inverse: Vec<PreparedTerminalStateInverse>,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedTerminalOwnerFlight {
    values: Vec<PreparedTerminalCleanupFlight>,
}

#[cfg(feature = "beam")]
pub(crate) type TerminalTransferRefusal = dreamvm_term::RegionSetSemanticWorkspaceTransferRejection;

#[cfg(feature = "beam")]
impl PreparedResidentTerminalCleanupOwner {
    pub(crate) fn prepare_terminal_owner_transfer(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<PreparedTerminalOwnerForward, TerminalTransferRefusal> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(self.storage.len())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        let mut forward = Vec::new();
        forward
            .try_reserve_exact(self.storage.len())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        let mut inverse = Vec::new();
        inverse
            .try_reserve_exact(self.storage.len())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        for value in self.storage.iter() {
            let code_owner = value
                .nif_init_retirement
                .as_deref()
                .and_then(|[slot]| slot.as_ref());
            let code = code_owner
                .map(|owner| owner.prepare_owner_transfer_storage(scope, lease))
                .transpose()?;
            let (code, code_inverse) = match code {
                Some((forward, inverse)) => (Some(forward), Some(inverse)),
                None => (None, None),
            };
            let code_box = if code_owner.is_some() {
                Some(
                    allocator_api2::boxed::Box::try_new_in(
                        [None],
                        dreamvm_alloc::capture_allocator(),
                    )
                    .map_err(|_| TerminalTransferRefusal::Allocation)?,
                )
            } else {
                None
            };
            let ets = value
                .ets_clear_retirement
                .as_ref()
                .map(|owner| owner.prepare_owner_transfer_storage(scope, lease))
                .transpose()?;
            let (ets, ets_inverse) = match ets {
                Some((forward, inverse)) => (Some(forward), Some(inverse)),
                None => (None, None),
            };
            let materialization = value
                .trace_callback_retirement
                .as_ref()
                .map(|owner| owner.prepare_owner_transfer_storage(scope, lease))
                .transpose()?;
            let active_completion_box = if value.has_active_completion() {
                Some(
                    allocator_api2::boxed::Box::try_new_in(
                        [None],
                        dreamvm_alloc::capture_allocator(),
                    )
                    .map_err(|_| TerminalTransferRefusal::Allocation)?,
                )
            } else {
                None
            };
            forward.push(PreparedTerminalStateForward {
                code,
                code_box,
                ets,
                materialization,
                active_completion_box,
            });
            inverse.push(PreparedTerminalStateInverse {
                code: code_inverse,
                code_box: None,
                ets: ets_inverse,
                materialization: None,
                active_completion_box: None,
            });
        }
        Ok(PreparedTerminalOwnerForward {
            values,
            forward,
            inverse,
        })
    }

    pub(crate) fn into_terminal_owner_transfer(
        self,
        storage: PreparedTerminalOwnerForward,
    ) -> (PreparedTerminalOwnerFlight, PreparedTerminalOwnerInverse) {
        // The flight retains this exact allocation empty for rollback.
        // A fixed-array box converts to its one-element Vec without allocation.
        let mut original = self.storage.into_vec();
        let PreparedTerminalOwnerForward {
            mut values,
            forward,
            mut inverse,
        } = storage;
        assert!(values.is_empty() && values.capacity() >= original.len());
        assert_eq!(forward.len(), original.len());
        assert_eq!(inverse.len(), original.len());
        for ((value, forward), inverse) in original.drain(..).zip(forward).zip(inverse.iter_mut()) {
            values.push(value.into_terminal_owner_transfer(forward, inverse));
        }
        (
            PreparedTerminalOwnerFlight { values },
            PreparedTerminalOwnerInverse {
                values: original,
                inverse,
            },
        )
    }
}

#[cfg(feature = "beam")]
impl PreparedTerminalCleanupFlight {
    fn prepare_terminal_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<PreparedTerminalStateInverse, TerminalTransferRefusal> {
        let code = self
            .nif_init_retirement
            .as_deref()
            .and_then(|[slot]| slot.as_ref())
            .map(|owner| owner.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let code_box = Some(
            allocator_api2::boxed::Box::try_new_in([None], dreamvm_alloc::capture_allocator())
                .map_err(|_| TerminalTransferRefusal::Allocation)?,
        );
        let ets = self
            .ets_clear_retirement
            .as_ref()
            .map(|owner| owner.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let materialization = self
            .trace_callback_retirement
            .as_ref()
            .map(|owner| owner.prepare_owner_restore_storage(scope, lease))
            .transpose()?;
        let active_completion_box = Some(
            allocator_api2::boxed::Box::try_new_in([None], dreamvm_alloc::capture_allocator())
                .map_err(|_| TerminalTransferRefusal::Allocation)?,
        );
        Ok(PreparedTerminalStateInverse {
            code,
            code_box,
            ets,
            materialization,
            active_completion_box,
        })
    }

    fn validate_terminal_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TerminalTransferRefusal> {
        if let Some(owner) = self
            .nif_init_retirement
            .as_deref()
            .and_then(|[slot]| slot.as_ref())
        {
            owner.validate_owner_restore(scope, lease)?;
        }
        if let Some(owner) = &self.ets_clear_retirement {
            owner.validate_owner_restore(scope, lease)?;
        }
        if let Some(owner) = &self.trace_callback_retirement {
            owner.validate_containment_restore(scope, lease)?;
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
impl PreparedTerminalOwnerFlight {
    pub(crate) fn prepare_terminal_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<PreparedTerminalOwnerInverse, TerminalTransferRefusal> {
        let mut values = allocator_api2::vec::Vec::new_in(dreamvm_alloc::capture_allocator());
        values
            .try_reserve_exact(self.values.capacity())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        let mut inverse = Vec::new();
        inverse
            .try_reserve_exact(self.values.len())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        for value in &self.values {
            inverse.push(value.prepare_terminal_owner_restore(scope, lease)?);
        }
        Ok(PreparedTerminalOwnerInverse { values, inverse })
    }

    pub(crate) fn validate_terminal_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TerminalTransferRefusal> {
        for value in &self.values {
            value.validate_terminal_owner_restore(scope, lease)?;
        }
        Ok(())
    }

    pub(crate) fn into_terminal_owner_restore(
        self,
        storage: PreparedTerminalOwnerInverse,
    ) -> PreparedResidentTerminalCleanupOwner {
        let PreparedTerminalOwnerInverse {
            mut values,
            inverse,
        } = storage;
        assert!(values.is_empty() && values.capacity() >= self.values.len());
        assert_eq!(inverse.len(), self.values.len());
        for (value, inverse) in self.values.into_iter().zip(inverse) {
            values.push(value.into_terminal_owner_restore(inverse));
        }
        let storage = values
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| panic!("terminal restoration retains exactly one cleanup"));
        PreparedResidentTerminalCleanupOwner { storage }
    }
}

#[cfg(feature = "beam")]
pub(crate) enum PendingTerminalForward {
    Admission,
    Prepare(PreparedTerminalOwnerForward),
    DeferredOverride(PreparedTerminalOwnerForward),
    LivePanic(PreparedTerminalOwnerForward),
    PreparedContainment(PreparedTerminalOwnerForward),
}

#[cfg(feature = "beam")]
pub(crate) enum PendingTerminalInverse {
    Admission,
    Prepare(PreparedTerminalOwnerInverse),
    DeferredOverride(PreparedTerminalOwnerInverse),
    LivePanic(PreparedTerminalOwnerInverse),
    PreparedContainment(PreparedTerminalOwnerInverse),
}

/// Transfer metadata excludes an original-thread cleanup owner. A restored
/// native home is ineligible for migration before this boundary is reached.
#[cfg(feature = "beam")]
pub(crate) struct TerminalCleanupAdmissionFlight {
    directory: dreamvm_process::DirectoryGeneration,
    incident: Option<crate::host_attachment::HostPanic>,
    force_immediate: bool,
    containment: bool,
    pending_work_overflow: Option<PendingWorkOverflowReason>,
    port_signal_terminal: bool,
    schedule_exit_entry_published: bool,
    attempt: u8,
    retry_not_before_ms: u64,
}

#[cfg(feature = "beam")]
impl TerminalCleanupAdmission {
    fn into_owner_transfer(mut self) -> TerminalCleanupAdmissionFlight {
        let incident = self.take_incident();
        let Self {
            cold,
            directory,
            force_immediate,
            containment,
            pending_work_overflow,
            port_signal_terminal,
            schedule_exit_entry_published,
            attempt,
            retry_not_before_ms,
        } = self;
        assert!(
            cold.is_none(),
            "native original cleanup is excluded before transfer extraction"
        );
        TerminalCleanupAdmissionFlight {
            directory,
            incident,
            force_immediate,
            containment,
            pending_work_overflow,
            port_signal_terminal,
            schedule_exit_entry_published,
            attempt,
            retry_not_before_ms,
        }
    }
}

#[cfg(feature = "beam")]
impl TerminalCleanupAdmissionFlight {
    fn restore(self) -> TerminalCleanupAdmission {
        let Self {
            directory,
            incident,
            force_immediate,
            containment,
            pending_work_overflow,
            port_signal_terminal,
            schedule_exit_entry_published,
            attempt,
            retry_not_before_ms,
        } = self;
        TerminalCleanupAdmission {
            cold: incident.map(TerminalCleanupAdmissionCold::Incident),
            directory,
            force_immediate,
            containment,
            pending_work_overflow,
            port_signal_terminal,
            schedule_exit_entry_published,
            attempt,
            retry_not_before_ms,
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) enum PendingTerminalFlight {
    Admission(TerminalCleanupAdmissionFlight),
    Prepare {
        prepared: PreparedTerminalOwnerFlight,
        halted: bool,
        containment: bool,
        pending_work_overflow: Option<PendingWorkOverflowReason>,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    DeferredOverride {
        prepared: PreparedTerminalOwnerFlight,
        payload: DeferredOwnerExitOverride,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    LivePanic {
        prepared: PreparedTerminalOwnerFlight,
        payload: LivePanicOwnerExitPayload,
        attempt: u8,
        retry_not_before_ms: u64,
    },
    PreparedContainment {
        prepared: PreparedTerminalOwnerFlight,
        retry_not_before_ms: u64,
    },
}

#[cfg(feature = "beam")]
impl PendingSelectedResidentTerminal {
    fn prepare_terminal_owner_transfer(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<PendingTerminalForward, TerminalTransferRefusal> {
        Ok(match self {
            Self::Admission(admission) => {
                if matches!(
                    admission.cold,
                    Some(
                        TerminalCleanupAdmissionCold::Cleanup(..)
                            | TerminalCleanupAdmissionCold::ApplyAck { .. }
                    )
                ) {
                    return Err(TerminalTransferRefusal::Root(
                        dreamvm_term::RegionRootValidationRejection::OwnerStorageMalformed,
                    ));
                }
                PendingTerminalForward::Admission
            }
            Self::Prepare {
                prepared,
                halted: _,
                containment: _,
                pending_work_overflow: _,
                attempt: _,
                retry_not_before_ms: _,
            } => PendingTerminalForward::Prepare(
                prepared
                    .cleanup
                    .prepare_terminal_owner_transfer(scope, lease)?,
            ),
            Self::DeferredOverride {
                prepared,
                payload: _,
                attempt: _,
                retry_not_before_ms: _,
            } => PendingTerminalForward::DeferredOverride(
                prepared
                    .prepared
                    .cleanup
                    .prepare_terminal_owner_transfer(scope, lease)?,
            ),
            Self::LivePanic {
                prepared,
                payload: _,
                attempt: _,
                retry_not_before_ms: _,
            } => PendingTerminalForward::LivePanic(
                prepared
                    .cleanup
                    .prepare_terminal_owner_transfer(scope, lease)?,
            ),
            Self::PreparedContainment {
                prepared,
                retry_not_before_ms: _,
            } => PendingTerminalForward::PreparedContainment(
                prepared
                    .prepared
                    .cleanup
                    .prepare_terminal_owner_transfer(scope, lease)?,
            ),
        })
    }

    fn into_terminal_owner_transfer(
        self,
        storage: PendingTerminalForward,
    ) -> (PendingTerminalFlight, PendingTerminalInverse) {
        match (self, storage) {
            (Self::Admission(admission), PendingTerminalForward::Admission) => (
                PendingTerminalFlight::Admission(admission.into_owner_transfer()),
                PendingTerminalInverse::Admission,
            ),
            (
                Self::Prepare {
                    prepared,
                    halted,
                    containment,
                    pending_work_overflow,
                    attempt,
                    retry_not_before_ms,
                },
                PendingTerminalForward::Prepare(storage),
            ) => {
                let (prepared, inverse) = prepared.cleanup.into_terminal_owner_transfer(storage);
                (
                    PendingTerminalFlight::Prepare {
                        prepared,
                        halted,
                        containment,
                        pending_work_overflow,
                        attempt,
                        retry_not_before_ms,
                    },
                    PendingTerminalInverse::Prepare(inverse),
                )
            }
            (
                Self::DeferredOverride {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                },
                PendingTerminalForward::DeferredOverride(storage),
            ) => {
                let (prepared, inverse) = prepared
                    .prepared
                    .cleanup
                    .into_terminal_owner_transfer(storage);
                (
                    PendingTerminalFlight::DeferredOverride {
                        prepared,
                        payload,
                        attempt,
                        retry_not_before_ms,
                    },
                    PendingTerminalInverse::DeferredOverride(inverse),
                )
            }
            (
                Self::LivePanic {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                },
                PendingTerminalForward::LivePanic(storage),
            ) => {
                let (prepared, inverse) = prepared.cleanup.into_terminal_owner_transfer(storage);
                (
                    PendingTerminalFlight::LivePanic {
                        prepared,
                        payload,
                        attempt,
                        retry_not_before_ms,
                    },
                    PendingTerminalInverse::LivePanic(inverse),
                )
            }
            (
                Self::PreparedContainment {
                    prepared,
                    retry_not_before_ms,
                },
                PendingTerminalForward::PreparedContainment(storage),
            ) => {
                let (prepared, inverse) = prepared
                    .prepared
                    .cleanup
                    .into_terminal_owner_transfer(storage);
                (
                    PendingTerminalFlight::PreparedContainment {
                        prepared,
                        retry_not_before_ms,
                    },
                    PendingTerminalInverse::PreparedContainment(inverse),
                )
            }
            _ => panic!("original pending terminal and admitted forward shape must match"),
        }
    }
}

#[cfg(feature = "beam")]
impl PendingTerminalFlight {
    fn prepare_terminal_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<PendingTerminalInverse, TerminalTransferRefusal> {
        Ok(match self {
            Self::Admission(_) => PendingTerminalInverse::Admission,
            Self::Prepare {
                prepared,
                halted: _,
                containment: _,
                pending_work_overflow: _,
                attempt: _,
                retry_not_before_ms: _,
            } => PendingTerminalInverse::Prepare(
                prepared.prepare_terminal_owner_restore(scope, lease)?,
            ),
            Self::DeferredOverride {
                prepared,
                payload: _,
                attempt: _,
                retry_not_before_ms: _,
            } => PendingTerminalInverse::DeferredOverride(
                prepared.prepare_terminal_owner_restore(scope, lease)?,
            ),
            Self::LivePanic {
                prepared,
                payload: _,
                attempt: _,
                retry_not_before_ms: _,
            } => PendingTerminalInverse::LivePanic(
                prepared.prepare_terminal_owner_restore(scope, lease)?,
            ),
            Self::PreparedContainment {
                prepared,
                retry_not_before_ms: _,
            } => PendingTerminalInverse::PreparedContainment(
                prepared.prepare_terminal_owner_restore(scope, lease)?,
            ),
        })
    }

    fn validate_terminal_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TerminalTransferRefusal> {
        match self {
            Self::Admission(_) => Ok(()),
            Self::Prepare {
                prepared,
                halted: _,
                containment: _,
                pending_work_overflow: _,
                attempt: _,
                retry_not_before_ms: _,
            } => prepared.validate_terminal_owner_restore(scope, lease),
            Self::DeferredOverride {
                prepared,
                payload: _,
                attempt: _,
                retry_not_before_ms: _,
            } => prepared.validate_terminal_owner_restore(scope, lease),
            Self::LivePanic {
                prepared,
                payload: _,
                attempt: _,
                retry_not_before_ms: _,
            } => prepared.validate_terminal_owner_restore(scope, lease),
            Self::PreparedContainment {
                prepared,
                retry_not_before_ms: _,
            } => prepared.validate_terminal_owner_restore(scope, lease),
        }
    }

    fn into_terminal_owner_restore(
        self,
        storage: PendingTerminalInverse,
    ) -> PendingSelectedResidentTerminal {
        match (self, storage) {
            (Self::Admission(admission), PendingTerminalInverse::Admission) => {
                PendingSelectedResidentTerminal::Admission(admission.restore())
            }
            (
                Self::Prepare {
                    prepared,
                    halted,
                    containment,
                    pending_work_overflow,
                    attempt,
                    retry_not_before_ms,
                },
                PendingTerminalInverse::Prepare(storage),
            ) => {
                let cleanup = prepared.into_terminal_owner_restore(storage);
                let prepared = PreparedResidentTerminal { cleanup };
                PendingSelectedResidentTerminal::Prepare {
                    prepared,
                    halted,
                    containment,
                    pending_work_overflow,
                    attempt,
                    retry_not_before_ms,
                }
            }
            (
                Self::DeferredOverride {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                },
                PendingTerminalInverse::DeferredOverride(storage),
            ) => {
                let cleanup = prepared.into_terminal_owner_restore(storage);
                let prepared = PreparedSelectedResidentTerminal {
                    prepared: PreparedResidentTerminal { cleanup },
                };
                PendingSelectedResidentTerminal::DeferredOverride {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                }
            }
            (
                Self::LivePanic {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                },
                PendingTerminalInverse::LivePanic(storage),
            ) => {
                let cleanup = prepared.into_terminal_owner_restore(storage);
                let prepared = PreparedResidentTerminal { cleanup };
                PendingSelectedResidentTerminal::LivePanic {
                    prepared,
                    payload,
                    attempt,
                    retry_not_before_ms,
                }
            }
            (
                Self::PreparedContainment {
                    prepared,
                    retry_not_before_ms,
                },
                PendingTerminalInverse::PreparedContainment(storage),
            ) => {
                let cleanup = prepared.into_terminal_owner_restore(storage);
                let prepared = PreparedSelectedResidentTerminal {
                    prepared: PreparedResidentTerminal { cleanup },
                };
                PendingSelectedResidentTerminal::PreparedContainment {
                    prepared,
                    retry_not_before_ms,
                }
            }
            _ => panic!("original pending terminal and admitted inverse shape must match"),
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyTerminalsForward {
    pending: Option<PendingTerminalForward>,
    deferred: Option<PreparedTerminalOwnerForward>,
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyTerminalsInverse {
    pending: Option<PendingTerminalInverse>,
    deferred: Option<PreparedTerminalOwnerInverse>,
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyTerminalsFlight {
    pending: Option<PendingTerminalFlight>,
    deferred: Option<PreparedTerminalOwnerFlight>,
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_resident_body_terminal_transfer(
    pending: &Option<PendingSelectedResidentTerminal>,
    deferred: &Option<PreparedSelectedResidentTerminal>,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &dreamvm_term::SchedulerTermLease,
) -> Result<ResidentBodyTerminalsForward, TerminalTransferRefusal> {
    let pending = pending
        .as_ref()
        .map(|owner| owner.prepare_terminal_owner_transfer(scope, lease))
        .transpose()?;
    let deferred = deferred
        .as_ref()
        .map(|owner| {
            owner
                .prepared
                .cleanup
                .prepare_terminal_owner_transfer(scope, lease)
        })
        .transpose()?;
    Ok(ResidentBodyTerminalsForward { pending, deferred })
}

#[cfg(feature = "beam")]
pub(crate) fn into_resident_body_terminal_transfer(
    pending: Option<PendingSelectedResidentTerminal>,
    deferred: Option<PreparedSelectedResidentTerminal>,
    storage: ResidentBodyTerminalsForward,
) -> (ResidentBodyTerminalsFlight, ResidentBodyTerminalsInverse) {
    let ResidentBodyTerminalsForward {
        pending: pending_storage,
        deferred: deferred_storage,
    } = storage;
    let (pending, pending_inverse) = match (pending, pending_storage) {
        (Some(owner), Some(storage)) => {
            let (flight, inverse) = owner.into_terminal_owner_transfer(storage);
            (Some(flight), Some(inverse))
        }
        (None, None) => (None, None),
        _ => panic!("original pending terminal and forward storage must match"),
    };
    let (deferred, deferred_inverse) = match (deferred, deferred_storage) {
        (Some(owner), Some(storage)) => {
            let (flight, inverse) = owner.prepared.cleanup.into_terminal_owner_transfer(storage);
            (Some(flight), Some(inverse))
        }
        (None, None) => (None, None),
        _ => panic!("original deferred terminal and forward storage must match"),
    };
    (
        ResidentBodyTerminalsFlight { pending, deferred },
        ResidentBodyTerminalsInverse {
            pending: pending_inverse,
            deferred: deferred_inverse,
        },
    )
}

#[cfg(feature = "beam")]
impl ResidentBodyTerminalsFlight {
    pub(crate) fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<ResidentBodyTerminalsInverse, TerminalTransferRefusal> {
        let pending = self
            .pending
            .as_ref()
            .map(|owner| owner.prepare_terminal_owner_restore(scope, lease))
            .transpose()?;
        let deferred = self
            .deferred
            .as_ref()
            .map(|owner| owner.prepare_terminal_owner_restore(scope, lease))
            .transpose()?;
        Ok(ResidentBodyTerminalsInverse { pending, deferred })
    }

    pub(crate) fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TerminalTransferRefusal> {
        if let Some(owner) = &self.pending {
            owner.validate_terminal_owner_restore(scope, lease)?;
        }
        if let Some(owner) = &self.deferred {
            owner.validate_terminal_owner_restore(scope, lease)?;
        }
        Ok(())
    }

    pub(crate) fn into_prepared_owner_restore(
        self,
        storage: ResidentBodyTerminalsInverse,
    ) -> (
        Option<PendingSelectedResidentTerminal>,
        Option<PreparedSelectedResidentTerminal>,
    ) {
        let ResidentBodyTerminalsInverse {
            pending: pending_storage,
            deferred: deferred_storage,
        } = storage;
        let pending = match (self.pending, pending_storage) {
            (Some(owner), Some(storage)) => Some(owner.into_terminal_owner_restore(storage)),
            (None, None) => None,
            _ => panic!("original pending terminal and inverse storage must match"),
        };
        let deferred = match (self.deferred, deferred_storage) {
            (Some(owner), Some(storage)) => Some(PreparedSelectedResidentTerminal {
                prepared: PreparedResidentTerminal {
                    cleanup: owner.into_terminal_owner_restore(storage),
                },
            }),
            (None, None) => None,
            _ => panic!("original deferred terminal and inverse storage must match"),
        };
        (pending, deferred)
    }
}

/// Borrowed authority for the original detached terminal and trace holders.
///
/// Live terminal reasons remain in Process and enter its existing inventory.
/// Prepared fanout, callback sources and lower retirement custody are detached
/// or cancellation-only. This proof grants no lifecycle, route, seat, execution
/// or heap installation permission. In particular, a Closing claim remains a
/// Closing claim and its source Store address still requires exact rebind.
#[cfg(feature = "beam")]
pub(crate) struct BeamResidentTerminalDetachedRootAuthority<'roots> {
    pending: &'roots mut Option<PendingSelectedResidentTerminal>,
    deferred: &'roots mut Option<PreparedSelectedResidentTerminal>,
    trace: &'roots mut Option<PreparedSelectedRelationshipTrace>,
}

#[cfg(feature = "beam")]
impl BeamResidentTerminalDetachedRootAuthority<'_> {
    pub(crate) fn retain(&self) {
        let Self {
            pending,
            deferred,
            trace,
        } = self;
        let _ = (pending, deferred, trace);
    }
}

/// Retain the exact original holders without traversing residents or roots.
#[cfg(feature = "beam")]
pub(crate) fn retain_beam_terminal_detached_roots<'roots>(
    pending: &'roots mut Option<PendingSelectedResidentTerminal>,
    deferred: &'roots mut Option<PreparedSelectedResidentTerminal>,
    trace: &'roots mut Option<PreparedSelectedRelationshipTrace>,
) -> BeamResidentTerminalDetachedRootAuthority<'roots> {
    let _: fn(&PendingSelectedResidentTerminal) =
        PendingSelectedResidentTerminal::assert_detached_terminal_field_contract;
    let _: fn(&PreparedSelectedResidentTerminal) =
        PreparedSelectedResidentTerminal::assert_detached_terminal_field_contract;
    let _: fn(&PreparedSelectedRelationshipTrace) =
        PreparedSelectedRelationshipTrace::assert_detached_terminal_field_contract;
    BeamResidentTerminalDetachedRootAuthority {
        pending,
        deferred,
        trace,
    }
}

#[cfg(feature = "beam")]
impl TerminalCleanupAdmission {
    fn assert_detached_terminal_field_contract(&self) {
        let Self {
            cold,
            directory,
            force_immediate,
            containment,
            pending_work_overflow,
            #[cfg(feature = "beam")]
            port_signal_terminal,
            #[cfg(feature = "beam")]
            schedule_exit_entry_published,
            attempt,
            retry_not_before_ms,
        } = self;
        let _: &Option<TerminalCleanupAdmissionCold> = cold;
        let _: &dreamvm_process::DirectoryGeneration = directory;
        let _: &bool = force_immediate;
        let _: &bool = containment;
        let _: &Option<PendingWorkOverflowReason> = pending_work_overflow;
        #[cfg(feature = "beam")]
        let _: &bool = port_signal_terminal;
        #[cfg(feature = "beam")]
        let _: &bool = schedule_exit_entry_published;
        let _: &u8 = attempt;
        let _: &u64 = retry_not_before_ms;
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedResidentTerminal {
    fn assert_detached_terminal_field_contract(&self) {
        match self {
            Self::Admission(admission) => {
                let _: &TerminalCleanupAdmission = admission;
            }
            Self::Prepare {
                prepared,
                halted,
                containment,
                pending_work_overflow,
                attempt,
                retry_not_before_ms,
            } => {
                let _: &PreparedResidentTerminal = prepared;
                let _: &bool = halted;
                let _: &bool = containment;
                let _: &Option<PendingWorkOverflowReason> = pending_work_overflow;
                let _: &u8 = attempt;
                let _: &u64 = retry_not_before_ms;
            }
            Self::DeferredOverride {
                prepared,
                payload,
                attempt,
                retry_not_before_ms,
            } => {
                let _: &PreparedSelectedResidentTerminal = prepared;
                let _: &DeferredOwnerExitOverride = payload;
                let _: &u8 = attempt;
                let _: &u64 = retry_not_before_ms;
            }
            Self::LivePanic {
                prepared,
                payload,
                attempt,
                retry_not_before_ms,
            } => {
                let _: &PreparedResidentTerminal = prepared;
                let _: &LivePanicOwnerExitPayload = payload;
                let _: &u8 = attempt;
                let _: &u64 = retry_not_before_ms;
            }
            Self::PreparedContainment {
                prepared,
                retry_not_before_ms,
            } => {
                let _: &PreparedSelectedResidentTerminal = prepared;
                let _: &u64 = retry_not_before_ms;
            }
        }
        let _: fn(&TerminalCleanupAdmission) =
            TerminalCleanupAdmission::assert_detached_terminal_field_contract;
        let _: fn(&PreparedResidentTerminal) =
            PreparedResidentTerminal::assert_detached_terminal_field_contract;
        let _: fn(&PreparedSelectedResidentTerminal) =
            PreparedSelectedResidentTerminal::assert_detached_terminal_field_contract;
    }
}

#[cfg(feature = "beam")]
impl PreparedResidentTerminal {
    fn assert_detached_terminal_field_contract(&self) {
        let Self { cleanup } = self;
        let _: &PreparedResidentTerminalCleanupOwner = cleanup;
        let _: fn(&PreparedResidentTerminalCleanupOwner) =
            PreparedResidentTerminalCleanupOwner::assert_detached_terminal_field_contract;
    }
}

#[cfg(feature = "beam")]
impl PreparedResidentTerminalRecord {
    fn assert_detached_terminal_field_contract(&self) {
        let Self {
            pid,
            directory,
            attachment,
            startup_selected,
            #[cfg(feature = "beam")]
            birth_seq_trace_installed,
            force_immediate,
            host_exit_policy,
            absorb_holder_drop_panic,
            #[cfg(feature = "beam")]
            port_signal_terminal,
            #[cfg(feature = "beam")]
            exit_trace_snapshot_pending,
            #[cfg(feature = "beam")]
            selected_prefix_drained,
            #[cfg(feature = "beam")]
            schedule_exit_entry_published,
            holder_drop_panic,
        } = self;
        let _: &DreamPid = pid;
        let _: &dreamvm_process::DirectoryGeneration = directory;
        let _: &PreparedTerminalAttachment = attachment;
        let _: &bool = startup_selected;
        #[cfg(feature = "beam")]
        let _: &bool = birth_seq_trace_installed;
        let _: &bool = force_immediate;
        let _: &crate::host_attachment::HostTerminalExitPolicy = host_exit_policy;
        let _: &bool = absorb_holder_drop_panic;
        #[cfg(feature = "beam")]
        let _: &bool = port_signal_terminal;
        #[cfg(feature = "beam")]
        let _: &bool = exit_trace_snapshot_pending;
        #[cfg(feature = "beam")]
        let _: &bool = selected_prefix_drained;
        #[cfg(feature = "beam")]
        let _: &bool = schedule_exit_entry_published;
        let _: &Option<crate::host_attachment::HostPanic> = holder_drop_panic;
    }
}

#[cfg(feature = "beam")]
impl PreparedResidentTerminalCleanupOwner {
    fn assert_detached_terminal_field_contract(&self) {
        let Self { storage } = self;
        let _: &allocator_api2::boxed::Box<
            [PreparedResidentTerminalCleanup; 1],
            dreamvm_alloc::OriginAllocator,
        > = storage;
        let _: fn(&PreparedResidentTerminalCleanup) =
            PreparedResidentTerminalCleanup::assert_detached_terminal_field_contract;
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedResidentTerminal {
    fn assert_detached_terminal_field_contract(&self) {
        let Self { prepared } = self;
        let _: &PreparedResidentTerminal = prepared;
        let _: fn(&PreparedResidentTerminal) =
            PreparedResidentTerminal::assert_detached_terminal_field_contract;
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedResidentCloseState {
    fn assert_detached_terminal_field_contract(&self) {
        let Self {
            closing,
            #[cfg(feature = "beam")]
            was_application_controller,
            containment,
            retry,
            retry_attempt,
            #[cfg(feature = "beam")]
            exit_routes,
            #[cfg(feature = "beam")]
            exit_prepare_cursor,
            #[cfg(feature = "beam")]
            exit_publish_cursor,
            #[cfg(feature = "beam")]
            exit_port_batch,
            #[cfg(feature = "beam")]
            scheduler_cleanup_complete,
            #[cfg(feature = "beam")]
            schedule_close_handed_off,
        } = self;
        let _: &PreparedClosingResident = closing;
        #[cfg(feature = "beam")]
        let _: &bool = was_application_controller;
        let _: &bool = containment;
        let _: &Option<PreparedPendingResident> = retry;
        let _: &u8 = retry_attempt;
        #[cfg(feature = "beam")]
        let _: &Option<Vec<SelectedScheduledExitTrace>> = exit_routes;
        #[cfg(feature = "beam")]
        let _: &usize = exit_prepare_cursor;
        #[cfg(feature = "beam")]
        let _: &usize = exit_publish_cursor;
        #[cfg(feature = "beam")]
        let _: &Option<dreamvm_port::PreparedSelectedTracePortBatch> = exit_port_batch;
        #[cfg(feature = "beam")]
        let _: &bool = scheduler_cleanup_complete;
        #[cfg(feature = "beam")]
        let _: &bool = schedule_close_handed_off;
    }
}

impl std::ops::Deref for PreparedSelectedResidentTerminal {
    type Target = PreparedSelectedResidentCloseState;

    fn deref(&self) -> &Self::Target {
        self.prepared
            .cleanup
            .close_state
            .as_ref()
            .expect("prepared terminal retains its admitted close state")
    }
}

impl std::ops::DerefMut for PreparedSelectedResidentTerminal {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.prepared
            .cleanup
            .close_state
            .as_mut()
            .expect("prepared terminal retains its admitted close state")
    }
}

impl PreparedSelectedResidentTerminal {
    #[cfg(feature = "beam")]
    pub(crate) fn accepted_port_trace_receipts_pending(
        &mut self,
        kernel: &mut ProcessKernel,
    ) -> bool {
        if self
            .prepared
            .cleanup
            .trace_callback_retirement
            .as_mut()
            .and_then(crate::task::ResidentMaterializationSeat::as_mut)
            .is_some_and(
                crate::task::PendingResidentMaterialization::accepted_port_trace_receipts_pending,
            )
        {
            return true;
        }
        let mut lease = kernel
            .residents
            .lease_selected_closing(&self.closing, self.prepared.cleanup.owner_exit());
        let closing =
            lease.prepare_closing_disposition(&self.closing, self.prepared.cleanup.owner_exit());
        let pending = lease.accepted_port_trace_receipts_pending();
        lease.finish_parked_closing(closing);
        pending
    }

    /// Finish only a committed name cohort, retaining its original retirement seat.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_committed_name_trace_before_close(
        &mut self,
        kernel: &mut ProcessKernel,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<bool> {
        use crate::task::PendingResidentMaterialization as Purpose;
        if self.prepared.cleanup.trace_callback_retirement.is_none() {
            let mut lease = kernel
                .residents
                .lease_selected_closing(&self.closing, self.prepared.cleanup.owner_exit());
            let closing = lease
                .prepare_closing_disposition(&self.closing, self.prepared.cleanup.owner_exit());
            let original = lease.take_committed_name_trace_retirement(
                &self.closing,
                self.prepared.cleanup.owner_exit(),
            );
            lease.finish_parked_closing(closing);
            self.prepared.cleanup.trace_callback_retirement = original;
        }
        let Some(Purpose::NameRegistry(pending)) = self
            .prepared
            .cleanup
            .trace_callback_retirement
            .as_mut()
            .and_then(crate::task::ResidentMaterializationSeat::as_mut)
        else {
            return Ok(true);
        };
        if pending.operation.is_some() || pending.port_home.is_some() || pending.failure.is_some() {
            return Ok(true);
        }
        match kernel.advance_selected_name_trace_prefix(table, pending) {
            Ok(Ok(SelectedTracerEventProgress::Complete { .. })) => Ok(true),
            Ok(Ok(SelectedTracerEventProgress::Pending { .. })) => Ok(false),
            failure => {
                // An actual callback incident stops later routes, just as it does
                // for a live caller. The already selected terminal remains first.
                pending.failure =
                    Some(dreamvm_process::name_registry::SelectedNameRegistryRejection::Resource);
                match failure {
                    Ok(Err(failure)) => Err(Box::new(failure)),
                    Err(incident) => Err(incident),
                    Ok(Ok(_)) => unreachable!(),
                }
            }
        }
    }

    /// Extract only this terminal's original root-free classic birth sources.
    #[cfg(feature = "beam")]
    pub(crate) fn take_classic_port_retirement(
        &mut self,
    ) -> Option<crate::task::PendingResidentMaterialization> {
        take_classic_port_retirement(&mut self.prepared.cleanup.trace_callback_retirement)
    }

    /// Cancel the original birth withdrawn before execution-holder projection.
    /// This runs after the terminal's resident loan ends and before close.
    #[cfg(feature = "beam")]
    pub(crate) fn cancel_classic_birth_before_close(
        &mut self,
        kernel: &mut ProcessKernel,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<()> {
        if self.prepared.cleanup.trace_callback_retirement.is_none() {
            // A BEAM terminal can preserve its Task through physical close.
            // Withdraw the original root-free worker before publishing death;
            // dropping its plain JoinHandle later would detach infinite accept.
            let mut lease = kernel
                .residents
                .lease_selected_closing(&self.closing, self.prepared.cleanup.owner_exit());
            let closing = lease
                .prepare_closing_disposition(&self.closing, self.prepared.cleanup.owner_exit());
            let original =
                lease.take_port_birth_retirement(&self.closing, self.prepared.cleanup.owner_exit());
            lease.finish_parked_closing(closing);
            self.prepared.cleanup.trace_callback_retirement = original;
        }
        cancel_classic_birth_retirement(&mut self.prepared.cleanup.trace_callback_retirement, table)
    }

    /// Advance global-table fixation release outside any resident lease.
    /// Each completed or stale table receipt retires before the next slice,
    /// keeping rollback storage independent of writer churn or table count.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_ets_fixation_exit(
        &mut self,
        registry: &dreamvm_ets::ResidentEtsRegistry,
        budget: usize,
    ) -> Result<bool, dreamvm_ets::ResidentEtsFixationRejection> {
        use dreamvm_ets::ResidentEtsFixationRejection as Failure;
        if self.prepared.cleanup.ets_fixation_exit.is_empty() {
            self.prepared
                .cleanup
                .ets_fixation_exit
                .try_reserve_exact(1)
                .map_err(|_| Failure::Allocation)?;
            let scan = registry.begin_fixation_exit(self.pid().clone())?;
            self.prepared
                .cleanup
                .ets_fixation_exit
                .push(PreparedEtsFixationExit {
                    scan,
                    request: None,
                    retirement: None,
                    displaced: None,
                    complete: false,
                });
        }
        let incident = self.prepared.cleanup.ets_fixation_exit[0].retire_step();
        self.retain_preclose_panic(incident);
        self.prepared.cleanup.ets_fixation_exit[0].advance(registry, budget)
    }

    pub(crate) fn new(
        mut prepared: PreparedResidentTerminal,
        close_state: PreparedSelectedResidentCloseState,
    ) -> Self {
        assert!(
            prepared.cleanup.close_state.is_none(),
            "prepared close state enters its admitted cohort once"
        );
        prepared.cleanup.close_state = Some(close_state);
        Self { prepared }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn scheduler_cleanup_complete(&self) -> bool {
        self.scheduler_cleanup_complete
    }

    #[cfg(feature = "beam")]
    pub(crate) fn finish_scheduler_cleanup(&mut self) {
        self.scheduler_cleanup_complete = true;
    }

    #[cfg(feature = "beam")]
    pub(crate) fn schedule_close_handed_off(&self) -> bool {
        self.schedule_close_handed_off
    }

    #[cfg(feature = "beam")]
    pub(crate) fn hand_off_schedule_close(&mut self) {
        assert!(self.scheduler_cleanup_complete);
        self.schedule_close_handed_off = true;
    }

    pub(crate) fn closing_resident(&self) -> &PreparedClosingResident {
        &self.closing
    }

    pub(crate) fn closing_owner_exit(&self) -> &dreamvm_process::PreparedSelectedOwnerExit {
        self.prepared.cleanup.owner_exit()
    }

    pub(crate) fn pid(&self) -> &DreamPid {
        &self.prepared.pid
    }

    /// Transfer original process-death signals through each Port's immutable
    /// home. That Home rechecks the original link and connected-owner semantics
    /// before driver close; no weak provider index selects membership.
    #[cfg(feature = "beam")]
    pub(crate) fn advance_classic_port_exit(
        &mut self,
        table: &dreamvm_port::PortTable,
        kernel: &mut ProcessKernel,
        budget: usize,
    ) -> Result<bool, dreamvm_port::PortIdentityError> {
        use dreamvm_node_substrate::selected_port_home::{
            SelectedPortHomeCall, SelectedPortHomeDestination, SelectedPortHomeRequest,
        };
        if self.prepared.cleanup.classic_exit.ports.is_none() {
            // External Port cleanup precedes execution-holder projection. Move
            // the original accepted-start purpose now, while its result word
            // remains in the Task's ordinary interpreter root inventory.
            if self.prepared.cleanup.trace_callback_retirement.is_none() {
                let mut lease = kernel
                    .residents
                    .lease_selected_closing(&self.closing, self.prepared.cleanup.owner_exit());
                let closing = lease
                    .prepare_closing_disposition(&self.closing, self.prepared.cleanup.owner_exit());
                let original = lease
                    .take_port_birth_retirement(&self.closing, self.prepared.cleanup.owner_exit());
                lease.finish_parked_closing(closing);
                self.prepared.cleanup.trace_callback_retirement = original;
            }
            let ports = table.linked_ports_for_owner(self.pid())?;
            let original_start = self
                .prepared
                .cleanup
                .trace_callback_retirement
                .as_mut()
                .and_then(crate::task::ResidentMaterializationSeat::as_mut)
                .and_then(|purpose| match purpose {
                    crate::task::PendingResidentMaterialization::RootlessTrace(source)
                        if matches!(
                            source.port_trace_phase,
                            SelectedPortBirthTracePhase::AwaitStartOut { .. }
                                | SelectedPortBirthTracePhase::StartComplete
                                | SelectedPortBirthTracePhase::StartFinalizing
                        ) && !source.start_exit.is_empty() =>
                    {
                        Some(source)
                    }
                    _ => None,
                });
            let mut retained = if let Some(source) = original_start {
                // Admit linked-snapshot extent before withdrawing the original
                // accepted endpoint. Refusal leaves it in its original seat.
                source
                    .start_exit
                    .try_reserve(ports.len())
                    .map_err(|_| dreamvm_port::PortIdentityError::Storage)?;
                std::mem::take(&mut source.start_exit)
            } else {
                let mut retained = Vec::new();
                retained
                    .try_reserve_exact(ports.len())
                    .map_err(|_| dreamvm_port::PortIdentityError::Storage)?;
                retained
            };
            let retained_prefix_len = retained.len();
            for port in ports {
                if !retained[..retained_prefix_len]
                    .iter()
                    .any(|endpoint| endpoint.port == port)
                {
                    retained.push(PreparedPortExitEndpoint {
                        port,
                        receipt: None,
                        admitted_home: None,
                    });
                }
            }
            self.prepared.cleanup.classic_exit.ports = Some(retained);
        }
        for _ in 0..budget {
            if let Some(receipt) = self.prepared.cleanup.classic_exit.awaiting.as_ref() {
                if !receipt.is_settled() {
                    return Ok(false);
                }
                let receipt = self
                    .prepared
                    .cleanup
                    .classic_exit
                    .awaiting
                    .take()
                    .expect("settled original receipt");
                self.retain_preclose_panic(receipt.take_wake_incident());
                self.prepared.cleanup.classic_exit.advance_cursor();
                // Only actual endpoint progress starts a new backoff episode.
                self.retry_attempt = 0;
            }
            if self.prepared.cleanup.classic_exit.pending.is_none() {
                let progress = &self.prepared.cleanup.classic_exit;
                let (port, monitor_ref, monitor_home) = if progress.links_complete {
                    let Some((reference, target)) =
                        self.port_monitors_out().get(progress.monitor_next)
                    else {
                        return Ok(true);
                    };
                    (
                        target.port.clone(),
                        Some(reference.clone()),
                        Some(target.home),
                    )
                } else {
                    let Some(port) = progress
                        .ports
                        .as_ref()
                        .and_then(|ports| ports.get(progress.next))
                    else {
                        self.prepared.cleanup.classic_exit.links_complete = true;
                        continue;
                    };
                    (port.port.clone(), None, port.admitted_home)
                };
                self.prepared.cleanup.classic_exit.pending_monitor = monitor_ref.is_some();
                let Some(home) = (match monitor_home {
                    Some(home) => Some(home),
                    None => table.selected_port_home(&port)?,
                }) else {
                    self.prepared.cleanup.classic_exit.advance_cursor();
                    // Only actual endpoint progress starts a new backoff episode.
                    self.retry_attempt = 0;
                    continue;
                };
                let receipt =
                    dreamvm_port::PortOwnerExitReceipt::new(Arc::clone(table.data_notify()));
                if !self.prepared.cleanup.classic_exit.pending_monitor {
                    let next = self.prepared.cleanup.classic_exit.next;
                    self.prepared
                        .cleanup
                        .classic_exit
                        .ports
                        .as_mut()
                        .expect("saved original cohort")[next]
                        .receipt = Some(receipt.clone());
                }
                let request = SelectedPortHomeRequest {
            command_execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
                    port: port.clone(),
                    resume_ip: 0,
                    call: match monitor_ref {
                        Some(reference) => SelectedPortHomeCall::Demonitor {
                            reference,
                            options: dreamvm_port::ResidentPortDemonitorOptions { flush: true, info: false },
                        },
                        None => SelectedPortHomeCall::Call(dreamvm_port::ResidentPortCall::Exit {
                            port,
                            reason: self.reason().clone(),
                        }),
                    },
                    completion: SelectedPortHomeDestination::OwnerExit {
                        subject: self.pid().clone(),
                        domain: kernel.state().identity_domain().clone(),
                        receipt: dreamvm_node_substrate::selected_port_home::SelectedPortOwnerExitCompletion(receipt),
                    },
                };
                self.prepared.cleanup.classic_exit.pending =
                    Some((home, PreparedPortOwnerExitPending::from_request(request)));
            }
            let (home, request) = self
                .prepared
                .cleanup
                .classic_exit
                .pending
                .as_ref()
                .expect("original exit ingress remains in its prepared terminal");
            let admitted_start = self
                .prepared
                .cleanup
                .classic_exit
                .ports
                .as_ref()
                .and_then(|ports| ports.get(self.prepared.cleanup.classic_exit.next))
                .is_some_and(|endpoint| endpoint.admitted_home.is_some());
            if !self.prepared.cleanup.classic_exit.pending_monitor && !admitted_start {
                match table.selected_port_home(&request.port)? {
                    None => {
                        let (_, request) = self
                            .prepared
                            .cleanup
                            .classic_exit
                            .pending
                            .take()
                            .expect("the exact retired Port keeps its refused source");
                        self.retain_preclose_panic(request.retire());
                        self.prepared.cleanup.classic_exit.advance_cursor();
                        // Only actual endpoint progress starts a new backoff episode.
                        self.retry_attempt = 0;
                        continue;
                    }
                    Some(current_home) => assert_eq!(
                        *home, current_home,
                        "a published Port retains its original table home"
                    ),
                }
            }
            let (home, request) = self
                .prepared
                .cleanup
                .classic_exit
                .pending
                .take()
                .expect("qualified exit ingress remains in its prepared terminal");
            let receipt = request.receipt.0.clone();
            match kernel.enqueue_selected_port_home(home, request.into_request()) {
                Ok(()) => self.prepared.cleanup.classic_exit.awaiting = Some(receipt),
                Err(request) => {
                    self.prepared.cleanup.classic_exit.pending =
                        Some((home, PreparedPortOwnerExitPending::from_request(request)));
                    return Ok(false);
                }
            }
        }
        Ok(false)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn reason(&self) -> &OwnedTerm {
        self.prepared.cleanup.owner_exit().external_reason()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn take_reason(&mut self) -> OwnedTerm {
        self.prepared
            .cleanup
            .owner_exit_mut()
            .take_external_reason()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn take_exit_traces(&mut self) -> Vec<dreamvm_process::SelectedPreparedExitTrace> {
        self.prepared.cleanup.owner_exit_mut().take_exit_traces()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn take_active_completion(
        &mut self,
    ) -> Option<crate::run_loop::PendingActiveBeamCompletion> {
        self.prepared.cleanup.take_active_completion()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn active_completion_preserves_transient_route(&self) -> bool {
        self.prepared
            .cleanup
            .active_completion()
            .is_some_and(|completion| completion.preserves_transient_route())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn port_monitors_out(&self) -> &[(DreamRef, dreamvm_process::PortMonitorOut)] {
        self.prepared.cleanup.owner_exit().port_monitors_out()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn was_application_controller(&self) -> bool {
        self.was_application_controller
    }

    pub(crate) fn requires_containment(&self) -> bool {
        self.containment
    }

    pub(crate) fn retain_retry(&mut self, retry: PreparedPendingResident, attempt: u8) {
        assert!(
            self.retry.replace(retry).is_none(),
            "one prepared owner exit retains one retry authority"
        );
        self.retry_attempt = attempt;
    }

    #[cfg(feature = "beam")]
    pub(crate) fn take_retry(&mut self) -> PreparedPendingResident {
        self.retry
            .take()
            .expect("a prepared owner exit retains its exact retry authority")
    }

    pub(crate) fn retry_attempt(&self) -> u8 {
        self.retry_attempt
    }

    /// Retain the first incident observed before the kernel close tail.
    ///
    /// Holder destruction precedes scheduler-owned cleanup. Folding the later
    /// cleanup result into the prepared token lets the kernel finish off-VM
    /// notification and physical close before replaying the chronological
    /// first panic.
    pub(crate) fn retain_preclose_panic(&mut self, result: std::thread::Result<()>) {
        retain_first_panic(result, &mut self.prepared.holder_drop_panic);
    }

    /// Retain a durable-publication incident as the first contained close
    /// payload when terminal preparation already completed.
    pub(crate) fn retain_contained_publication_incident(
        &mut self,
        incident: crate::host_attachment::HostPanic,
    ) {
        if let Some(later) = self.prepared.holder_drop_panic.replace(incident) {
            crate::host_attachment::retire_panic_contained(later);
        }
        self.prepared.absorb_holder_drop_panic = true;
        self.mark_contained();
    }

    pub(crate) fn mark_contained(&mut self) {
        self.containment = true;
    }

    /// Retain the directory claim after a post-claim holder invariant.
    ///
    /// The contained close tail cancels any startup runtime directly and
    /// detaches a still-live host without another callback. Every supplemental
    /// role that was not consumed remains inside `owner_exit` and is discarded
    /// before the complete prepared relationship retirement is published.
    pub(crate) fn mark_contained_after_claim(&mut self) {
        self.prepared.startup_selected = true;
        self.containment = true;
    }

    /// Commit the holder-side roles prepared in the same owner-exit fanout.
    ///
    /// Startup consumes its role before user host code. A deferred host leaves
    /// this complete transaction armed for parking; an immediate host keeps
    /// the same transaction for ordinary external cleanup and physical close.
    pub(crate) fn select_supplemental_roles(
        &mut self,
        lease: &mut RunLease<'_>,
        hosts: &mut HostAttachmentStore,
    ) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
        if self.prepared.startup_selected {
            debug_assert!(
                self.prepared
                    .cleanup
                    .owner_exit_mut()
                    .take_startup_close_reason()
                    .is_none()
            );
        } else if let Some(reason) = self
            .prepared
            .cleanup
            .owner_exit_mut()
            .take_startup_close_reason()
        {
            let interrupt = self.prepared.host_exit_policy
                == crate::host_attachment::HostTerminalExitPolicy::ShutdownCancellation
                && !lease.startup_terminal_is_selected();
            let (selected, incident) = lease.select_owned_startup_fanout_terminal(reason);
            if let Some(incident) = incident {
                retain_first_panic(Err(incident), &mut self.prepared.holder_drop_panic);
                self.mark_contained();
            }
            if !selected {
                return Err(ResidentTerminalPrepareError::StartupTerminalChanged);
            }
            if interrupt && let Some(cleanup) = lease.body().startup_cleanup.as_ref() {
                // Match contained halt: cancelling an unfinished initializer
                // interrupts its ticket, rather than inventing an init error.
                // An earlier selected cause and a ready winner remain intact.
                cleanup.interrupt_selected_reason();
            }
        } else if lease.body().startup_cleanup.is_some() {
            return Err(ResidentTerminalPrepareError::StartupOwnedReasonRequired);
        }
        self.prepared.startup_selected = true;

        if self.containment {
            return Ok(ResidentTerminalSelection::Continue);
        }

        let PreparedResidentTerminalCleanupCold {
            record, owner_exit, ..
        } = &mut **self.prepared.cleanup;
        let record = record
            .as_ref()
            .expect("ordinary terminal retains its admitted metadata");
        let PreparedTerminalAttachment::RustHost(host) = &record.attachment else {
            return Ok(ResidentTerminalSelection::Continue);
        };
        if !host.is_live() {
            return Ok(ResidentTerminalSelection::Continue);
        }
        let owner_exit = owner_exit
            .as_mut()
            .expect("prepared close retains its admitted owner exit");
        if hosts.callback_exit_waiting(host) {
            let attachment_reason = owner_exit
                .take_rust_host_attachment_reason()
                .ok_or(ResidentTerminalPrepareError::HostTerminalChanged)?;
            hosts
                .mark_terminal_pending_owned(host, attachment_reason, || {
                    debug_assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
                })
                .map_err(|()| ResidentTerminalPrepareError::HostTerminalChanged)?;
            return Ok(if record.force_immediate {
                ResidentTerminalSelection::Continue
            } else {
                ResidentTerminalSelection::Deferred
            });
        }
        let callback_reason = owner_exit
            .take_rust_host_callback_reason()
            .ok_or(ResidentTerminalPrepareError::HostTerminalChanged)?;
        let attachment_reason = owner_exit
            .take_rust_host_attachment_reason()
            .ok_or(ResidentTerminalPrepareError::HostTerminalChanged)?;
        hosts
            .select_terminal_exit_owned(
                host,
                callback_reason,
                attachment_reason,
                record.force_immediate,
                record.host_exit_policy,
                || {
                    debug_assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
                },
            )
            .map(|selection| match selection {
                HostTerminalSelection::Immediate => ResidentTerminalSelection::Continue,
                HostTerminalSelection::Deferred => ResidentTerminalSelection::Deferred,
            })
            .map_err(|()| ResidentTerminalPrepareError::HostTerminalChanged)
    }
}

/// Recoverable selected owner-exit preparation rejection.
pub(crate) struct SelectedResidentTerminalPrepareFailure {
    pub(crate) terminal: SelectedResidentTerminal,
    pub(crate) lower: Option<dreamvm_gc::ProcessOwnedTermFanoutDetachFailure>,
    pub(crate) forced_disposition: Option<SelectedOwnerExitPrepareDisposition>,
    pub(crate) preselection_replacement: Option<OwnedTerm>,
}

/// Failure metadata produced while an outer guard still owns the terminal.
pub(crate) struct ArmedSelectedResidentTerminalPrepareFailure {
    lower: Option<dreamvm_gc::ProcessOwnedTermFanoutDetachFailure>,
    forced_disposition: Option<SelectedOwnerExitPrepareDisposition>,
}

impl ArmedSelectedResidentTerminalPrepareFailure {
    #[cfg(not(feature = "beam"))]
    pub(crate) fn attach(
        self,
        terminal: SelectedResidentTerminal,
        preselection_replacement: Option<OwnedTerm>,
    ) -> SelectedResidentTerminalPrepareFailure {
        SelectedResidentTerminalPrepareFailure {
            terminal,
            lower: self.lower,
            forced_disposition: self.forced_disposition,
            preselection_replacement,
        }
    }

    fn disposition(&self) -> SelectedOwnerExitPrepareDisposition {
        selected_owner_exit_prepare_disposition(self.lower.as_ref(), self.forced_disposition)
    }
}

/// Scheduler action for one selected owner-exit preparation rejection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedOwnerExitPrepareDisposition {
    /// Allocation-backed storage may become available on a later timer turn.
    Retry,
    /// A representation bound requires one rootless `system_limit` escalation.
    Capacity,
    /// Owner, cardinality, or structural validation failed.
    Invariant,
}

impl SelectedResidentTerminalPrepareFailure {
    pub(crate) fn into_terminal(self) -> SelectedResidentTerminal {
        assert!(
            self.preselection_replacement.is_none(),
            "ordinary preparation cannot discard a preselection replacement"
        );
        self.terminal
    }

    pub(crate) fn into_terminal_and_preselection_replacement(
        self,
    ) -> (SelectedResidentTerminal, Option<OwnedTerm>) {
        (self.terminal, self.preselection_replacement)
    }

    pub(crate) fn lower(&self) -> Option<&dreamvm_gc::ProcessOwnedTermFanoutDetachFailure> {
        self.lower.as_ref()
    }

    pub(crate) fn disposition(&self) -> SelectedOwnerExitPrepareDisposition {
        selected_owner_exit_prepare_disposition(self.lower(), self.forced_disposition)
    }
}

pub(crate) fn selected_owner_exit_prepare_disposition(
    lower: Option<&dreamvm_gc::ProcessOwnedTermFanoutDetachFailure>,
    forced_disposition: Option<SelectedOwnerExitPrepareDisposition>,
) -> SelectedOwnerExitPrepareDisposition {
    use dreamvm_gc::{
        ProcessOwnedTermCohortDetachFailure as CohortDetach,
        ProcessOwnedTermFanoutDetachFailure as FanoutDetach,
    };
    use dreamvm_term::{
        OwnedTermCohortRejection as Cohort, OwnedTermPublicationRejection as Publication,
        RegionSetFragmentDetachRejection as Fragment,
        SharedRootPublicationRejection as SharedRoots,
    };

    if let Some(disposition) = forced_disposition {
        return disposition;
    }
    let Some(lower) = lower else {
        return SelectedOwnerExitPrepareDisposition::Retry;
    };
    match lower {
        FanoutDetach::Scratch => SelectedOwnerExitPrepareDisposition::Retry,
        FanoutDetach::Detach(CohortDetach::Scratch)
        | FanoutDetach::Detach(CohortDetach::Fragment(Fragment::AllocationFailure))
        | FanoutDetach::Detach(CohortDetach::Publication(Publication::Roots(
            SharedRoots::Storage,
        )))
        | FanoutDetach::Detach(CohortDetach::Cohort(Cohort::Storage))
        | FanoutDetach::Cohort {
            rejection: Cohort::Storage,
            ..
        } => SelectedOwnerExitPrepareDisposition::Retry,
        FanoutDetach::Detach(CohortDetach::Fragment(Fragment::Capacity)) => {
            SelectedOwnerExitPrepareDisposition::Capacity
        }
        FanoutDetach::EmptySources
        | FanoutDetach::EmptyDestinations
        | FanoutDetach::DestinationArity { .. }
        | FanoutDetach::Detach(_)
        | FanoutDetach::Cohort { .. } => SelectedOwnerExitPrepareDisposition::Invariant,
    }
}

impl SelectedResidentTerminal {
    pub(crate) fn pid(&self) -> &DreamPid {
        &self.prepared.pid
    }

    pub(crate) fn replace_reason(&mut self, reason: ExitReason) {
        // Materializing a replacement reason does not turn contained
        // shutdown cancellation into an orderly user callback.
        if self.prepared.host_exit_policy
            != crate::host_attachment::HostTerminalExitPolicy::ShutdownCancellation
        {
            self.prepared.host_exit_policy = if reason.is_kill() {
                crate::host_attachment::HostTerminalExitPolicy::UntrappableKill
            } else {
                crate::host_attachment::HostTerminalExitPolicy::Orderly
            };
        }
        self.reason = reason;
        #[cfg(feature = "beam")]
        {
            if let Some(previous) = self.prepared.cleanup.active_reason_replacement.take() {
                assert!(self.prepared.cleanup.active_reason_retirement.is_none());
                self.prepared.cleanup.active_reason_retirement = Some(previous);
            }
            self.prepared.cleanup.active_status_replacement = None;
        }
    }

    /// Select fail-closed cleanup after a reply publication incident.
    ///
    /// Publication precedes exit-trace snapshotting, so `incident` is the
    /// chronological first payload. Any later snapshot incident is retired
    /// under containment now, while this exact payload remains attached to the
    /// ordinary owner-exit and physical-close transaction across retries.
    pub(crate) fn retain_contained_publication_incident(
        &mut self,
        incident: crate::host_attachment::HostPanic,
    ) {
        if let Some(later) = self.prepared.holder_drop_panic.replace(incident) {
            crate::host_attachment::retire_panic_contained(later);
        }
        self.prepared.absorb_holder_drop_panic = true;
        self.prepared.force_immediate = true;
        self.replace_reason(ExitReason::SystemLimit);
    }
}

/// Reuse the original terminal proof after startup teardown removed its holder.
/// The pending purpose, rather than a new Taskless interpretation, owns the
/// already-validated startup join until halt consumes it.
pub(crate) fn take_reprojected_pending_terminal_for_halt(
    lease: &mut RunLease<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
) -> Result<Option<PreparedResidentTerminal>, ResidentTerminalPrepareError> {
    if lease.execution_kind() != ResidentExecutionKind::Taskless {
        return Ok(None);
    }
    let prepared = match lease.body().pending_owner_exit.as_ref() {
        Some(PendingSelectedResidentTerminal::Prepare { prepared, .. })
        | Some(PendingSelectedResidentTerminal::LivePanic { prepared, .. })
            if matches!(prepared.attachment, PreparedTerminalAttachment::None) =>
        {
            prepared
        }
        _ => return Ok(None),
    };
    lease
        .prevalidate_close()
        .map_err(ResidentTerminalPrepareError::Resident)?;
    if prepared.pid != lease.process().pid
        || prepared.directory != lease.address().directory_generation()
        || !lease.process().has_pending_owner_exit_reason()
        || hosts.has_terminal_entry(&prepared.pid)
        || fibers.has_terminal_entry(&prepared.pid)
    {
        return Err(ResidentTerminalPrepareError::StartupCleanupMismatch);
    }
    let pending = lease
        .body_mut()
        .pending_owner_exit
        .take()
        .expect("the validated halt purpose retains its terminal");
    let reason = lease.process_mut().take_pending_owner_exit_reason();
    let mut prepared = match pending {
        PendingSelectedResidentTerminal::Prepare { prepared, .. } => prepared,
        PendingSelectedResidentTerminal::LivePanic {
            mut prepared,
            payload,
            ..
        } => {
            assert!(prepared.cleanup.live_panic_retirement.is_none());
            // Keep the final owned reason until physical close releases the lease.
            prepared.cleanup.live_panic_retirement = Some(payload);
            prepared
        }
        _ => unreachable!("halt consumes only the validated unprepared purpose"),
    };
    assert!(prepared.cleanup.halted_reason_retirement.is_none());
    prepared.cleanup.halted_reason_retirement = Some(reason);
    lease.clear_taken_owner_exit_pending();
    Ok(Some(prepared))
}

/// Validate the complete resident, startup, and external attachment join.
///
/// Every mismatch is answered while the lease is still armed. In particular,
/// an attachment-free resident requires both external registries to be empty,
/// and either attachment kind rejects an entry in the opposite registry.
pub(crate) fn prepare_resident_terminal(
    lease: &RunLease<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
) -> Result<PreparedResidentTerminal, ResidentTerminalPrepareError> {
    #[cfg(feature = "beam")]
    if lease.requires_rust_apply_terminal_restore() {
        return Err(ResidentTerminalPrepareError::CleanupAllocation);
    }
    let cleanup = PreparedResidentTerminalCleanupOwner::try_new()?;
    prepare_resident_terminal_with_cleanup(lease, hosts, fibers, cleanup)
}

pub(crate) fn prepare_resident_terminal_with_cleanup(
    lease: &RunLease<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
    cleanup: PreparedResidentTerminalCleanupOwner,
) -> Result<PreparedResidentTerminal, ResidentTerminalPrepareError> {
    let record = prepare_resident_terminal_record(lease, hosts, fibers)?;
    Ok(PreparedResidentTerminal::with_record(cleanup, record))
}

pub(crate) fn prepare_resident_terminal_record(
    lease: &RunLease<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
) -> Result<PreparedResidentTerminalRecord, ResidentTerminalPrepareError> {
    lease
        .prevalidate_close()
        .map_err(ResidentTerminalPrepareError::Resident)?;
    if !lease.startup_cleanup_matches() {
        return Err(ResidentTerminalPrepareError::StartupCleanupMismatch);
    }
    let pid = lease.process().pid.clone();
    let directory = lease.address().directory_generation();
    join_terminal_record(pid, directory, lease.terminal_attachment(), hosts, fibers)
}

/// Join the resident's terminal attachment with the host and fiber registries
/// and build the unprepared record. Shared by the lease and active-scope paths.
pub(crate) fn join_terminal_record(
    pid: DreamPid,
    directory: DirectoryGeneration,
    terminal_attachment: ResidentTerminalAttachment,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
) -> Result<PreparedResidentTerminalRecord, ResidentTerminalPrepareError> {
    let host_present = hosts.has_terminal_entry(&pid);
    let fiber_present = fibers.has_terminal_entry(&pid);
    let attachment = match terminal_attachment {
        ResidentTerminalAttachment::None => {
            if host_present {
                return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
            }
            if fiber_present {
                return Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment);
            }
            PreparedTerminalAttachment::None
        }
        ResidentTerminalAttachment::RustHost(key) => {
            if fiber_present {
                return Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment);
            }
            let prepared = hosts
                .prepare_terminal_attachment(&pid, directory, key)
                .ok_or(ResidentTerminalPrepareError::MissingHostAttachment)?;
            PreparedTerminalAttachment::RustHost(prepared)
        }
        ResidentTerminalAttachment::Fiber(key) => {
            if host_present {
                return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
            }
            if !fibers.exact_terminal_matches(&pid, directory, key) {
                return Err(ResidentTerminalPrepareError::MissingFiberAttachment);
            }
            PreparedTerminalAttachment::Fiber(key)
        }
    };
    Ok(PreparedResidentTerminalRecord {
        pid,
        holder_drop_panic: None,
        directory,
        attachment,
        startup_selected: false,
        #[cfg(feature = "beam")]
        birth_seq_trace_installed: false,

        force_immediate: false,
        host_exit_policy: crate::host_attachment::HostTerminalExitPolicy::Orderly,

        absorb_holder_drop_panic: false,
        #[cfg(feature = "beam")]
        port_signal_terminal: false,
        #[cfg(feature = "beam")]
        exit_trace_snapshot_pending: false,
        #[cfg(feature = "beam")]
        selected_prefix_drained: true,
        #[cfg(feature = "beam")]
        schedule_exit_entry_published: false,
    })
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_active_resident_terminal(
    resident: &ActiveBeamResidentScope<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
) -> Result<PreparedResidentTerminal, ResidentTerminalPrepareError> {
    let cleanup = PreparedResidentTerminalCleanupOwner::try_new()?;
    prepare_active_resident_terminal_with_cleanup(resident, hosts, fibers, cleanup)
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_active_resident_terminal_with_spare(
    resident: &ActiveBeamResidentScope<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
    cleanup_spare: &mut Option<PreparedResidentTerminalCleanupOwner>,
) -> Result<PreparedResidentTerminal, ResidentTerminalPrepareError> {
    let record = prepare_active_resident_terminal_record(resident, hosts, fibers)?;
    let cleanup = cleanup_spare
        .take()
        .ok_or(ResidentTerminalPrepareError::CleanupAllocation)?;
    Ok(PreparedResidentTerminal::with_record(cleanup, record))
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_active_resident_terminal_with_cleanup(
    resident: &ActiveBeamResidentScope<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
    cleanup: PreparedResidentTerminalCleanupOwner,
) -> Result<PreparedResidentTerminal, ResidentTerminalPrepareError> {
    let record = prepare_active_resident_terminal_record(resident, hosts, fibers)?;
    Ok(PreparedResidentTerminal::with_record(cleanup, record))
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_active_resident_terminal_record(
    resident: &ActiveBeamResidentScope<'_>,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
) -> Result<PreparedResidentTerminalRecord, ResidentTerminalPrepareError> {
    resident
        .prevalidate_close()
        .map_err(ResidentTerminalPrepareError::Resident)?;
    if !resident.startup_cleanup_matches() {
        return Err(ResidentTerminalPrepareError::StartupCleanupMismatch);
    }
    let pid = resident.process().pid.clone();
    let directory = resident.directory_generation();
    join_terminal_record(
        pid,
        directory,
        resident.terminal_attachment(),
        hosts,
        fibers,
    )
}

impl std::ops::Deref for PreparedResidentTerminal {
    type Target = PreparedResidentTerminalRecord;

    fn deref(&self) -> &Self::Target {
        self.cleanup
            .record
            .as_ref()
            .expect("ordinary terminal retains its admitted metadata")
    }
}

impl std::ops::DerefMut for PreparedResidentTerminal {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.cleanup
            .record
            .as_mut()
            .expect("ordinary terminal retains its admitted metadata")
    }
}

/// VM halt is transient and never enters the ordinary terminal FIFO.
pub(crate) struct SelectedResidentHalt {
    pub(crate) record: PreparedResidentTerminalRecord,
    pub(crate) cleanup: Option<PreparedResidentTerminalCleanupOwner>,
}

impl std::ops::Deref for SelectedResidentHalt {
    type Target = PreparedResidentTerminalRecord;

    fn deref(&self) -> &Self::Target {
        &self.record
    }
}

impl std::ops::DerefMut for SelectedResidentHalt {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.record
    }
}

pub(crate) enum ResidentHaltStart {
    Missing,
    Ready(SelectedResidentHalt),
}

/// A lexical close input owns all withdrawn sources until physical close.
pub(crate) struct PreparedResidentTerminalClose {
    record: PreparedResidentTerminalRecord,
    cleanup: PreparedResidentTerminalCleanup,
}

impl std::ops::Deref for PreparedResidentTerminalClose {
    type Target = PreparedResidentTerminalRecord;

    fn deref(&self) -> &Self::Target {
        &self.record
    }
}

impl std::ops::DerefMut for PreparedResidentTerminalClose {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.record
    }
}

/// Withdraw only root-free classic sources from their existing cleanup seat.
#[cfg(feature = "beam")]
pub(crate) fn take_classic_port_retirement(
    retirement: &mut Option<crate::task::ResidentMaterializationSeat>,
) -> Option<crate::task::PendingResidentMaterialization> {
    if !matches!(
        retirement.as_ref().and_then(|seat| seat.as_ref()),
        Some(
            crate::task::PendingResidentMaterialization::ClassicBirth(_)
                | crate::task::PendingResidentMaterialization::PrimitivePortConnect(_)
                | crate::task::PendingResidentMaterialization::PortHome(_)
                | crate::task::PendingResidentMaterialization::ClassicDatagram(_)
                | crate::task::PendingResidentMaterialization::Send(
                    crate::task::PendingResidentSend::ClassicDatagram(_)
                )
        )
    ) {
        return None;
    }
    retirement
        .take()
        .expect("qualified classic retirement keeps its seat")
        .take()
}

#[cfg(feature = "beam")]
pub(crate) fn cancel_classic_birth_retirement(
    retirement: &mut Option<crate::task::ResidentMaterializationSeat>,
    table: &mut dreamvm_port::PortTable,
) -> std::thread::Result<()> {
    match take_classic_port_retirement(retirement) {
        Some(crate::task::PendingResidentMaterialization::ClassicBirth(pending)) => {
            pending.cancel_and_retire(table)
        }
        Some(crate::task::PendingResidentMaterialization::PrimitivePortConnect(pending)) => {
            pending.retire_after_lease()
        }
        Some(crate::task::PendingResidentMaterialization::PortHome(pending)) => {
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

impl PreparedResidentTerminal {
    fn with_record(
        mut cleanup: PreparedResidentTerminalCleanupOwner,
        record: PreparedResidentTerminalRecord,
    ) -> Self {
        assert!(cleanup.record.is_none());
        cleanup.record = Some(record);
        Self { cleanup }
    }

    /// Reclaim the unchanged cleanup box from a clean dispatcher receipt.
    /// Callers may use this only for `DispatcherEffectContainment::Prepared`,
    /// before settlement can change the resident's attachments.
    #[cfg(feature = "beam")]
    pub(crate) fn into_dispatcher_cleanup_spare(mut self) -> PreparedResidentTerminalCleanupOwner {
        assert!(self.cleanup.is_empty_except_record());
        drop(
            self.cleanup
                .record
                .take()
                .expect("a clean dispatcher receipt retains its terminal record"),
        );
        self.cleanup
    }

    pub(crate) fn into_halt(mut self) -> SelectedResidentHalt {
        let record = self
            .cleanup
            .record
            .take()
            .expect("adopted halt retains exact terminal metadata");
        SelectedResidentHalt {
            record,
            cleanup: Some(self.cleanup),
        }
    }

    fn into_close(self) -> PreparedResidentTerminalClose {
        let mut cleanup = self.cleanup.into_cleanup();
        let record = cleanup
            .record
            .take()
            .expect("ordinary close consumes exact metadata once");
        PreparedResidentTerminalClose { record, cleanup }
    }
}

impl SelectedResidentHalt {
    /// Preserve the first postlease cleanup incident through physical close.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_preclose_panic(&mut self, result: std::thread::Result<()>) {
        retain_first_panic(result, &mut self.record.holder_drop_panic);
    }

    /// An ordinary prepared exit adopted by Halt keeps the same cold cohort.
    #[cfg(feature = "beam")]
    pub(crate) fn cancel_adopted_classic_birth(
        &mut self,
        table: &mut dreamvm_port::PortTable,
    ) -> std::thread::Result<()> {
        match self.cleanup.as_mut() {
            Some(cleanup) => {
                cancel_classic_birth_retirement(&mut cleanup.trace_callback_retirement, table)
            }
            None => Ok(()),
        }
    }

    pub(crate) fn into_close(self) -> PreparedResidentTerminalClose {
        let cleanup = self.cleanup.map_or_else(
            PreparedResidentTerminalCleanup::empty,
            PreparedResidentTerminalCleanupOwner::into_cleanup,
        );
        PreparedResidentTerminalClose {
            record: self.record,
            cleanup,
        }
    }
}

impl PreparedResidentTerminal {
    #[cfg(feature = "beam")]
    fn withdraw_nif_init_retirement(
        &mut self,
        lease: &mut RunLease<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
    ) {
        if lease.execution_kind() != ResidentExecutionKind::Beam {
            return;
        }
        let retirement = lease
            .with_active_beam(|scope| {
                let (task, mut heap, _store_roots, _resident) = scope.into_parts();
                task.interp
                    .cancel_resident_yielding_body(&mut heap, term_lease)
                    .expect("terminal cancellation rejoins its original encode claim");
                if matches!(
                    task.pending_resident_materialization.as_ref(),
                    Some(
                        crate::task::PendingResidentMaterialization::CallTrace(_)
                            | crate::task::PendingResidentMaterialization::ExceptionFrom(_)
                            | crate::task::PendingResidentMaterialization::Send(_)
                            | crate::task::PendingResidentMaterialization::NameRegistry(_)
                            | crate::task::PendingResidentMaterialization::ProcessInfoProbe(_)
                            | crate::task::PendingResidentMaterialization::RootlessTrace(_)
                            | crate::task::PendingResidentMaterialization::LocalSpawn(_)
                            | crate::task::PendingResidentMaterialization::NativeSpawn(_)
                            | crate::task::PendingResidentMaterialization::ClassicBirth(_)
                            | crate::task::PendingResidentMaterialization::PrimitivePortConnect(_)
                            | crate::task::PendingResidentMaterialization::ClassicDatagram(_)
                            | crate::task::PendingResidentMaterialization::FailedNativeBuild(_)
                    )
                ) {
                    assert!(self.cleanup.trace_callback_retirement.is_none());
                    self.cleanup.trace_callback_retirement =
                        Some(task.pending_resident_materialization.withdraw());
                }
                if let Some(retirement) = task.interp.take_ets_clear_cancellation() {
                    assert!(self.cleanup.ets_clear_retirement.is_none());
                    self.cleanup.ets_clear_retirement = Some(retirement);
                }
                task.interp.retire_selected_owned_send_preparation();
                task.interp.take_resident_nif_init_cancellation()
            })
            .expect("a BEAM terminal retains its exact Task");
        if let Some(retirement) = retirement {
            self.cleanup.set_nif_init_retirement(retirement);
        }
    }

    /// Classify one selected watcher outcome without claiming resident state.
    ///
    /// In particular, a deferred terminal-producer panic remains an owned
    /// rootless payload here. The later replacement transaction must prove its
    /// retry carrier before it may claim the parked prepared owner exit.
    pub(crate) fn classify_selected_supervised_host_stop(
        &self,
        role: SupervisedHostTaskRole,
        outcome: SupervisedHostTaskOutcome,
    ) -> Result<SelectedSupervisedHostStop, ResidentTerminalPrepareError> {
        let PreparedTerminalAttachment::RustHost(host) = &self.attachment else {
            return Err(ResidentTerminalPrepareError::HostTerminalNotRustHost);
        };
        if host.is_live() {
            return Ok(match outcome {
                SupervisedHostTaskOutcome::Panicked { message } => {
                    SelectedSupervisedHostStop::LivePanicked { message }
                }
                SupervisedHostTaskOutcome::Cancelled => SelectedSupervisedHostStop::LiveCancelled,
            });
        }
        if role == SupervisedHostTaskRole::Auxiliary {
            return Ok(SelectedSupervisedHostStop::AuxiliaryDeferred);
        }
        Ok(match outcome {
            SupervisedHostTaskOutcome::Panicked { message } => {
                SelectedSupervisedHostStop::ReplaceDeferred { message }
            }
            SupervisedHostTaskOutcome::Cancelled => SelectedSupervisedHostStop::CompleteRetained,
        })
    }

    pub(crate) fn refresh_selected_host_phase(
        &mut self,
        hosts: &HostAttachmentStore,
    ) -> Result<(), ResidentTerminalPrepareError> {
        let PreparedTerminalAttachment::RustHost(host) = &self.attachment else {
            return Err(ResidentTerminalPrepareError::HostTerminalNotRustHost);
        };
        let refreshed = hosts
            .refresh_prepared_terminal_attachment(host)
            .ok_or(ResidentTerminalPrepareError::HostTerminalChanged)?;
        self.attachment = PreparedTerminalAttachment::RustHost(refreshed);
        Ok(())
    }

    /// Reproject the selected holder to Taskless before moving owner-exit work.
    /// A deferred tombstone, pending startup host, and fiber retire here. An
    /// immediate host remains keyed until the composite physical close.
    pub(crate) fn reproject_selected_holder(
        &mut self,
        lease: &mut RunLease<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        hosts: &mut HostAttachmentStore,
        fibers: &mut NativeFiberRegistry,
    ) -> Result<(), ResidentTerminalPrepareError> {
        let _ = term_lease;
        if matches!(&self.attachment, PreparedTerminalAttachment::RustHost(_)) {
            self.refresh_selected_host_phase(hosts)?;
        }
        let expected = match &self.attachment {
            PreparedTerminalAttachment::None => ResidentTerminalAttachment::None,
            PreparedTerminalAttachment::RustHost(_) => lease.terminal_attachment(),
            PreparedTerminalAttachment::Fiber(key) => ResidentTerminalAttachment::Fiber(*key),
        };
        lease
            .prevalidate_selected_terminal_holder(expected)
            .map_err(ResidentTerminalPrepareError::Resident)?;
        let retain_host_until_close = matches!(
            &self.attachment,
            PreparedTerminalAttachment::RustHost(host) if host.is_terminal_pending()
        );
        let attachment_drop = match &self.attachment {
            PreparedTerminalAttachment::None => None,
            PreparedTerminalAttachment::RustHost(host) => {
                let pending_spawn = lease.execution_kind() == ResidentExecutionKind::PendingSpawn;
                if !host.is_terminal_pending() && !host.is_deferred() && !pending_spawn {
                    return Err(ResidentTerminalPrepareError::HostTerminalChanged);
                }
                None
            }
            PreparedTerminalAttachment::Fiber(key) => Some(
                fibers
                    .take_exact(&self.pid, self.directory, *key)
                    .ok_or(ResidentTerminalPrepareError::MissingFiberAttachment)?,
            ),
        };
        let host = if retain_host_until_close {
            None
        } else {
            let attachment =
                std::mem::replace(&mut self.attachment, PreparedTerminalAttachment::None);
            match attachment {
                PreparedTerminalAttachment::RustHost(host) => {
                    Some(hosts.take_prepared_terminal(host))
                }
                PreparedTerminalAttachment::None | PreparedTerminalAttachment::Fiber(_) => None,
            }
        };
        #[cfg(feature = "beam")]
        self.withdraw_nif_init_retirement(lease, term_lease);
        #[cfg(feature = "beam")]
        let birth_plan = lease
            .body()
            .startup_cleanup
            .as_ref()
            .is_some_and(|cleanup| {
                cleanup.matches(
                    &self.pid,
                    self.directory,
                    crate::spawn_child::ChildExecutionKind::BeamIntent,
                )
            });
        let prior = lease.commit_selected_terminal_holder_reprojection(expected);
        let attachment_drop = match (host, attachment_drop) {
            (Some(host), None) => host.drop_contained(),
            (None, Some(fiber)) => {
                #[cfg(not(feature = "beam"))]
                {
                    if fiber.completed_without_live_roots {
                        assert!(self.cleanup.native_fiber_retirement.is_none());
                        self.cleanup.native_fiber_retirement = Some(fiber);
                        Ok(())
                    } else {
                        drop_native_fiber_result(fiber)
                    }
                }
                #[cfg(feature = "beam")]
                {
                    drop_native_fiber_result(fiber)
                }
            }
            (None, None) => Ok(()),
            (Some(_), Some(_)) => unreachable!("one resident has one execution holder"),
        };
        if self.holder_drop_panic.is_none() {
            self.holder_drop_panic = attachment_drop.err();
        }
        if let Some(prior) = prior {
            #[cfg(feature = "beam")]
            let prior = if birth_plan {
                let crate::resident_store::ResidentExecution::PendingSpawn(plan) = prior else {
                    unreachable!("the gated birth terminal retains its original pending plan")
                };
                assert!(self.cleanup.birth_plan_retirement.is_none());
                self.cleanup.birth_plan_retirement = Some(plan);
                return Ok(());
            } else {
                prior
            };
            let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(prior)));
            if self.holder_drop_panic.is_none() {
                self.holder_drop_panic = dropped.err();
            }
        }
        Ok(())
    }

    /// Select a non-host selected terminal without duplicating its reason.
    ///
    /// Native fibers and taskless residents have no callback which can defer.
    /// Their startup runtime must already have won readiness; a non-ready
    /// startup and a live Rust host require the supplemental owned-reason
    /// fanout and are rejected before either status or terminal state changes.
    #[cfg(test)]
    pub(crate) fn select_exit_selected(
        &mut self,
        lease: &mut RunLease<'_>,
        reason: ExitReason,
    ) -> Result<ExitReason, ResidentTerminalPrepareError> {
        if matches!(self.attachment, PreparedTerminalAttachment::RustHost(_)) {
            return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
        }
        if !lease.select_ready_startup_terminal() {
            return Err(ResidentTerminalPrepareError::StartupOwnedReasonRequired);
        }
        lease.process_mut().transition_to_exiting(ExitStatusReason {
            is_normal: reason.is_normal(),
        });
        self.startup_selected = true;
        Ok(reason)
    }

    /// Select an active BEAM exit without cloning or projecting its reason.
    ///
    /// A running BEAM holder cannot also be a Rust host or native fiber. A
    /// ready startup consumes no reason. A startup still awaiting readiness
    /// keeps its cleanup baton for the supplemental owned-reason fanout.
    #[cfg(feature = "beam")]
    pub(crate) fn select_active_exit_selected(
        &mut self,
        resident: &mut ActiveBeamResidentScope<'_>,
        reason: ExitReason,
        status: ExitStatusReason,
    ) -> Result<ExitReason, ResidentTerminalPrepareError> {
        debug_assert_eq!(resident.process().pid, self.pid);
        if !matches!(self.attachment, PreparedTerminalAttachment::None) {
            return Err(ResidentTerminalPrepareError::UnexpectedHostAttachment);
        }
        self.startup_selected = resident.select_ready_startup_terminal();
        resident.process_mut().transition_to_exiting(status);
        Ok(reason)
    }
}

/// Finish one prepared terminal using only the claim returned by the common
/// `ResidentOwner` exit or halt walk.
///
/// This function never originates directory authority and never repeats the
/// relationship algorithm. Once the claim exists, every attachment, startup,
/// and resident-body failure is contained until `Dead`, `+P` release, and the
/// startup completion ticket are settled. The chronologically first panic is
/// returned for the caller to resume last.
#[cfg(test)]
pub(crate) fn finish_prepared_resident_terminal_with_claim(
    lease: RunLease<'_>,
    prepared: PreparedResidentTerminal,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    claim: dreamvm_process::ResidentCloseClaim,
) -> std::thread::Result<()> {
    let close = lease.begin_close_with_claim(claim);
    finish_prepared_resident_close(close, prepared.into_close(), hosts, fibers)
}

pub(crate) fn finish_prepared_closing_resident_terminal(
    lease: RunLease<'_>,
    closing: PreparedClosingResident,
    prepared: PreparedResidentTerminal,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    retirement: ResidentRetirement,
) -> std::thread::Result<()> {
    let (pid, claim) = retirement.into_parts();
    assert_eq!(
        pid, prepared.pid,
        "the selected owner walk retired the prepared closing resident"
    );
    let close = lease.begin_close_with_selected_claim(closing, claim);
    finish_prepared_resident_close(close, prepared.into_close(), hosts, fibers)
}

pub(crate) fn finish_prepared_resident_close(
    mut close: crate::resident_store::CloseTransaction<'_>,
    prepared: PreparedResidentTerminalClose,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
) -> std::thread::Result<()> {
    let mut prepared = prepared;
    let mut cleanup = std::mem::replace(
        &mut prepared.cleanup,
        PreparedResidentTerminalCleanup::empty(),
    );
    #[cfg(feature = "beam")]
    let close_nif_init = close.take_nif_init_retirement();
    #[cfg(feature = "beam")]
    if close_nif_init.is_some() {
        assert!(cleanup.take_nif_init_retirement().is_none());
    }

    #[cfg(feature = "beam")]
    if let Some(retirement) = close.take_ets_clear_retirement() {
        assert!(cleanup.ets_clear_retirement.is_none());
        cleanup.ets_clear_retirement = Some(retirement);
    }

    #[cfg(feature = "beam")]
    if let Some(retirement) = close.take_trace_callback_retirement() {
        assert!(cleanup.trace_callback_retirement.is_none());
        cleanup.trace_callback_retirement = Some(retirement);
    }
    let mut admission_retirement = close.take_terminal_cleanup_admission();
    #[cfg(feature = "beam")]
    let gc_trace_retirement = close.take_gc_trace_retirement();
    #[cfg(feature = "beam")]
    let relationship_trace_retirement = close.take_relationship_trace_retirement();

    let absorb_holder_drop_panic = prepared.absorb_holder_drop_panic;
    assert!(
        prepared.startup_selected,
        "startup cleanup is selected before the common walk claims close"
    );
    let mut startup_cleanup = close.take_startup_cleanup();

    let mut first = prepared.holder_drop_panic.take();
    if let Some(admission) = admission_retirement.as_mut() {
        #[cfg(feature = "beam")]
        let incident = admission.take_incident();
        #[cfg(not(feature = "beam"))]
        let incident = admission.incident.take();
        retain_first_panic(incident.map_or(Ok(()), Err), &mut first);
    }

    let detached = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        match prepared.record.attachment {
            PreparedTerminalAttachment::None => DetachedTerminalAttachment::None,
            PreparedTerminalAttachment::RustHost(host) => {
                DetachedTerminalAttachment::RustHost(hosts.take_prepared_terminal(host))
            }
            PreparedTerminalAttachment::Fiber(key) => {
                let fiber = fibers
                    .take_exact(&prepared.record.pid, prepared.record.directory, key)
                    .expect("a prepared fiber terminal remains exact until detach");
                DetachedTerminalAttachment::Fiber(fiber)
            }
        }
    }));
    match detached {
        Ok(detached) => retain_first_panic(detached.drop_contained(), &mut first),
        Err(payload) => retain_first_panic(Err(payload), &mut first),
    }
    #[cfg(not(feature = "beam"))]
    if let Some(fiber) = cleanup
        .cold
        .as_deref_mut()
        .and_then(|[cold]| cold.native_fiber_retirement.take())
    {
        retain_first_panic(drop_native_fiber_result(fiber), &mut first);
    }
    if let Some(cleanup) = startup_cleanup.as_mut() {
        retain_first_panic(cleanup.drop_runtime_contained(), &mut first);
    }
    retain_first_panic(close.finish_contained(), &mut first);
    if let Some(admission) = admission_retirement {
        retain_first_panic(admission.retire(), &mut first);
    }
    #[cfg(feature = "beam")]
    if let Some(event) = relationship_trace_retirement {
        retain_first_panic(event.retire(), &mut first);
    }
    #[cfg(feature = "beam")]
    if let Some(event) = gc_trace_retirement {
        retain_first_panic(event.retire(), &mut first);
    }

    #[cfg(feature = "beam")]
    if let Some((_, request)) = cleanup
        .cold
        .as_deref_mut()
        .and_then(|[cold]| cold.classic_exit.pending.take())
    {
        retain_first_panic(request.retire(), &mut first);
    }
    #[cfg(feature = "beam")]
    if let Some(receipt) = cleanup
        .cold
        .as_deref_mut()
        .and_then(|[cold]| cold.classic_exit.awaiting.take())
    {
        retain_first_panic(receipt.take_wake_incident(), &mut first);
    }
    #[cfg(feature = "beam")]
    if let Some(ports) = cleanup
        .cold
        .as_deref_mut()
        .and_then(|[cold]| cold.classic_exit.ports.take())
    {
        // Ordinary fanout paths withdrew these gates before physical close.
        // Shutdown/adopted close consumes any remaining source only here,
        // after the resident seat and all lexical loans have been restored.
        for PreparedPortExitEndpoint { receipt, .. } in ports {
            if let Some(receipt) = receipt {
                retain_first_panic(receipt.take_wake_incident(), &mut first);
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        receipt.release_downs();
                    })),
                    &mut first,
                );
            }
        }
    }
    #[cfg(feature = "beam")]
    if let Some(retirement) = cleanup.ets_clear_retirement.take() {
        retain_first_panic(retirement.retire(), &mut first);
    }
    #[cfg(feature = "beam")]
    if let Some([cold]) = cleanup.cold.as_deref_mut() {
        for retirement in cold.ets_fixation_exit.drain(..) {
            retain_first_panic(retirement.retire(), &mut first);
        }
        if let Some(plan) = cold.birth_plan_retirement.take() {
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(plan))),
                &mut first,
            );
        }
    }
    #[cfg(feature = "beam")]
    if let Some(retirement) = cleanup.take_nif_init_retirement().or(close_nif_init) {
        retain_first_panic(retirement.retire(), &mut first);
    }
    #[cfg(feature = "beam")]
    if let Some(mut retirement) = cleanup.trace_callback_retirement.take() {
        match retirement
            .take()
            .expect("a withdrawn callback seat retains its purpose")
        {
            crate::task::PendingResidentMaterialization::FailedNativeBuild(pending) => {
                retain_first_panic(pending.retire(), &mut first)
            }
            crate::task::PendingResidentMaterialization::CallTrace(pending) => {
                retain_first_panic(pending.retire(), &mut first)
            }
            crate::task::PendingResidentMaterialization::ExceptionFrom(pending) => {
                retain_first_panic(pending.retire(), &mut first)
            }
            crate::task::PendingResidentMaterialization::Send(pending) => {
                if let Some(incident) = pending.retire_with_incident() {
                    retain_first_panic(Err(incident), &mut first);
                }
            }
            crate::task::PendingResidentMaterialization::NameRegistry(pending) => {
                retain_first_panic(pending.retire(), &mut first)
            }
            crate::task::PendingResidentMaterialization::ProcessInfoProbe(pending) => {
                retain_first_panic(pending.retire(), &mut first)
            }
            crate::task::PendingResidentMaterialization::RootlessTrace(pending) => {
                retain_first_panic(pending.retire(), &mut first)
            }
            crate::task::PendingResidentMaterialization::LocalSpawn(pending) => {
                retain_first_panic(pending.retire(), &mut first)
            }
            crate::task::PendingResidentMaterialization::NativeSpawn(pending) => {
                retain_first_panic(pending.retire(), &mut first)
            }
            _ => unreachable!("only trace callback holders enter terminal retirement"),
        }
    }
    #[cfg(feature = "beam")]
    {
        retain_first_panic(
            retire_selected_send_values(cleanup.take_active_completion()).map_or(Ok(()), Err),
            &mut first,
        );
        if let Some([cold]) = cleanup.cold.as_deref_mut() {
            retain_first_panic(
                retire_selected_send_values(cold.active_reason_replacement.take())
                    .map_or(Ok(()), Err),
                &mut first,
            );
            retain_first_panic(
                retire_selected_send_values(cold.active_reason_retirement.take())
                    .map_or(Ok(()), Err),
                &mut first,
            );
            for route in cold.exit_traces.drain(..) {
                retain_first_panic(
                    retire_selected_send_values(route).map_or(Ok(()), Err),
                    &mut first,
                );
            }
        }
    }
    if let Some([cold]) = cleanup.cold.as_deref_mut() {
        retain_first_panic(
            retire_selected_send_values(cold.halted_reason_retirement.take()).map_or(Ok(()), Err),
            &mut first,
        );
        if let Some(payload) = cold.live_panic_retirement.take() {
            let incident = match payload {
                LivePanicOwnerExitPayload::Rootless { message, .. } => {
                    retire_selected_send_values(message)
                }
                LivePanicOwnerExitPayload::Owned { reason, .. } => {
                    retire_selected_send_values(reason)
                }
            };
            retain_first_panic(incident.map_or(Ok(()), Err), &mut first);
        }
    }
    if let Some(cleanup) = startup_cleanup {
        cleanup.complete();
    }

    if absorb_holder_drop_panic {
        if let Some(payload) = first {
            crate::host_attachment::retire_panic_contained(payload);
        }
        return Ok(());
    }
    first.map_or(Ok(()), Err)
}

/// Test-only close harness for the contained tail.
///
/// Production code must receive its claim from the unchanged common
/// `ResidentOwner` walk. This helper deliberately bypasses that walk only so
/// unit tests can fault the private contained-close machinery in isolation.
#[cfg(test)]
pub(crate) fn finish_prepared_resident_terminal_with_test_claim(
    mut lease: RunLease<'_>,
    prepared: PreparedResidentTerminal,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    directory: &Arc<dreamvm_process::PidDirectory>,
    vm_halt: bool,
) -> std::thread::Result<()> {
    let generation = lease
        .process_mut()
        .take_generation_claim()
        .expect("the test-only close harness owns the exact generation claim");
    let claim = if vm_halt {
        directory.claim_resident_close_for_vm_halt(generation, &prepared.pid)
    } else {
        match directory.claim_resident_close(generation, &prepared.pid) {
            Ok(claim) => claim,
            Err((_reason, generation)) => {
                lease.process_mut().install_generation_claim(generation);
                panic!("the source-free test close is lifecycle-admitted");
            }
        }
    };
    finish_prepared_resident_terminal_with_claim(lease, prepared, hosts, fibers, claim)
}

#[cfg(feature = "beam")]
impl PreparedTerminalOwnerFlight {
    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(
            PreparedPendingResident,
            PendingReservationProvenance<'_>,
        ) -> Result<(), ResidentSeatError>,
    ) -> Result<(), ResidentSeatError> {
        for value in &self.values {
            if let Some(seat) = &value.trace_callback_retirement {
                seat.visit_pending_reservations(&mut |ticket| {
                    let cold = value
                        .cold
                        .as_deref()
                        .map(|[cold]| cold)
                        .expect("flight cleanup retains cold storage");
                    let provenance = match &cold.close_state {
                        Some(close) => PendingReservationProvenance::Closing(
                            &close.closing,
                            cold.owner_exit
                                .as_ref()
                                .ok_or(ResidentSeatError::AdmissionMismatch)?,
                        ),
                        None => PendingReservationProvenance::Active,
                    };
                    visitor(ticket, provenance)
                })?;
                seat.visit_nested_terminal_reservations(visitor)?;
            }
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
impl ResidentBodyTerminalsFlight {
    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(
            PreparedPendingResident,
            PendingReservationProvenance<'_>,
        ) -> Result<(), ResidentSeatError>,
    ) -> Result<(), ResidentSeatError> {
        if let Some(pending) = &self.pending {
            match pending {
                PendingTerminalFlight::Admission(_) => {}
                PendingTerminalFlight::Prepare { prepared, .. }
                | PendingTerminalFlight::DeferredOverride { prepared, .. }
                | PendingTerminalFlight::LivePanic { prepared, .. }
                | PendingTerminalFlight::PreparedContainment { prepared, .. } => {
                    prepared.visit_pending_reservations(visitor)?
                }
            }
        }
        if let Some(deferred) = &self.deferred {
            deferred.visit_pending_reservations(visitor)?;
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
pub(crate) fn apply_terminal_owner_pending_reservations(
    owner: &mut PreparedResidentTerminalCleanupOwner,
    visitor: &mut impl FnMut(&mut PreparedPendingResident),
) {
    for value in owner.storage.iter_mut() {
        if let Some(seat) = &mut value.trace_callback_retirement {
            seat.apply_pending_reservations(visitor);
            seat.apply_nested_terminal_reservations(visitor);
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) fn apply_body_terminal_pending_reservations(
    pending: &mut Option<PendingSelectedResidentTerminal>,
    deferred: &mut Option<PreparedSelectedResidentTerminal>,
    visitor: &mut impl FnMut(&mut PreparedPendingResident),
) {
    if let Some(pending) = pending {
        match pending {
            PendingSelectedResidentTerminal::Admission(_) => {}
            PendingSelectedResidentTerminal::Prepare { prepared, .. }
            | PendingSelectedResidentTerminal::LivePanic { prepared, .. } => {
                apply_terminal_owner_pending_reservations(&mut prepared.cleanup, visitor)
            }
            PendingSelectedResidentTerminal::DeferredOverride { prepared, .. }
            | PendingSelectedResidentTerminal::PreparedContainment { prepared, .. } => {
                apply_terminal_owner_pending_reservations(&mut prepared.prepared.cleanup, visitor)
            }
        }
    }
    if let Some(deferred) = deferred {
        apply_terminal_owner_pending_reservations(&mut deferred.prepared.cleanup, visitor);
    }
}
