//! Operation-admitted live storage and immutable postlease stateless sources.
use super::*;

impl ResidentStatelessBifInlineAdmission {
    pub(super) fn is_rootless_and_unmodified(&self, nil_word: ProcessWord) -> bool {
        self.owner.0.is_empty()
            && self.retirement.0.is_empty()
            && self.arguments.iter().all(|word| *word == nil_word)
            && self.trace_session_retirement.is_empty()
            && self.retirement_incident.is_none()
    }

    pub(super) fn into_vacant_storage(self) -> StatelessVacantStorage {
        let ResidentStatelessBifInlineAdmission {
            owner,
            retirement,
            arguments,
            trace_session_retirement,
            retirement_incident,
        } = self;
        assert!(owner.0.is_empty());
        assert!(retirement.0.is_empty());
        assert!(trace_session_retirement.is_empty());
        assert!(retirement_incident.is_none());
        let mut arguments = arguments.into_vec();
        arguments.clear();
        StatelessVacantStorage {
            live: owner.0,
            cleanup: retirement,
            arguments,
        }
    }
}

/// Original allocation-only storage returned by qualified plain retirement.
/// Every collection is empty; no word, source or code owner survives here.
pub(super) struct StatelessVacantStorage {
    live: Vec<ResidentStatelessBifCohort>,
    cleanup: StatelessRetirement,
    arguments: Vec<ProcessWord>,
}
impl StatelessVacantStorage {
    pub(super) fn take_arguments(&mut self, arity: usize) -> Option<Vec<ProcessWord>> {
        (self.arguments.capacity() == arity).then(|| core::mem::take(&mut self.arguments))
    }
    pub(super) fn into_admission(
        mut self,
    ) -> Result<(ResidentStatelessBifOwner, StatelessRetirement), ResidentStatelessBifFailure> {
        debug_assert!(
            self.live.is_empty() && self.cleanup.0.is_empty() && self.arguments.is_empty()
        );
        self.live
            .try_reserve_exact(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        self.cleanup
            .0
            .try_reserve_exact(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        Ok((ResidentStatelessBifOwner(self.live), self.cleanup))
    }
}

pub(super) struct ResidentStatelessBifOwner(Vec<ResidentStatelessBifCohort>);
impl ResidentStatelessBifOwner {
    pub(super) fn try_admit() -> Result<(Self, StatelessRetirement), ResidentStatelessBifFailure> {
        let mut live = Vec::new();
        live.try_reserve_exact(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        let mut cleanup = Vec::new();
        cleanup
            .try_reserve_exact(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        Ok((Self(live), StatelessRetirement(cleanup)))
    }
    pub(super) fn install(&mut self, holder: ResidentStatelessBifCohort) {
        assert!(self.0.is_empty() && self.0.capacity() >= 1);
        self.0.push(holder);
    }
    /// Consume only a plain lexical cohort while its exact module lender lives.
    /// A declined attempt returns the sole original owner unchanged.
    pub(super) fn try_retire_nonfinal(
        self,
        lender: &ExecutionModuleOwner,
    ) -> Result<StatelessVacantStorage, Self> {
        self.try_retire_nonfinal_qualified(|owner| owner.same_owner(lender))
    }
    /// Use the independent original opcode loan after a tail return changes
    /// the current module. Exact dispatch-owner identity remains required.
    pub(super) fn try_retire_nonfinal_dispatch(
        self,
        lender: &ExecutionModuleDispatchBorrow,
    ) -> Result<StatelessVacantStorage, Self> {
        self.try_retire_nonfinal_qualified(|owner| owner.same_dispatch_owner(lender))
    }

    fn try_retire_nonfinal_qualified(
        self,
        same_lender: impl FnOnce(&ExecutionModuleDispatchBorrow) -> bool,
    ) -> Result<StatelessVacantStorage, Self> {
        let holder = self.0.first().expect("occupied stateless owner");
        // Exhaustive field classification makes a new owning field require an
        // explicit decision here. Words remain the original lexical seats.
        let ResidentStatelessBifCohort {
            trace_session_retirement,
            retirement_incident,
            retirement,
            generation: _,
            resume_ip: _,
            target: _,
            site: _,
            destination: _,
            fail: _,
            tail: _,
            owner,
            arguments: _,
            saved_otp_argument_register_count_on_trap: _,
            literals_ready: _,
            opcode_paid: _,
            prebody_request,
            init_get_argument,
            config_fd,
            code_atomic_load,
            remote_flag,
            system_info_sequential_tracer,
            system_logger_next,
            net_kernel_result,
            compatibility_build,
            init_notification,
            runtime_debugger_notify,
            make_fun3,
            data_construction: _,
            binary_match,
            erl_debugger_breakpoint,
            result: _,
            exception,
            terminal,
            once_terminal,
        } = holder;
        if let Some(request) = prebody_request {
            request.assert_detached_root_contract();
        }
        if !trace_session_retirement.is_empty()
            || retirement_incident.is_some()
            || !same_lender(owner)
            || !retirement
                .as_ref()
                .is_some_and(|cleanup| cleanup.0.is_empty())
            || init_get_argument.is_some()
            || config_fd.is_some()
            || code_atomic_load.is_some()
            || remote_flag.is_some()
            || system_info_sequential_tracer.is_some()
            || system_logger_next.is_some()
            || net_kernel_result.is_some()
            || compatibility_build.is_some()
            || init_notification.is_some()
            || runtime_debugger_notify.is_some()
            || make_fun3.is_some()
            || binary_match.is_some()
            || erl_debugger_breakpoint.is_some()
            || exception.is_some()
            || terminal.is_some()
            || once_terminal.is_some()
        {
            return Err(self);
        }
        // The immutable lender reference spans this complete drop. Its exact
        // Arc record remains strong, so no module/code finalizer can run here.
        // Empty cleanup backing, scalar construction metadata (Cons, Tuple
        // arity or Float value), and word arrays have no owned sources.
        let mut live = self.0;
        let mut holder = live.pop().expect("one qualified plain cohort");
        let cleanup = holder.retirement.take().expect("qualified empty cleanup");
        let mut arguments = core::mem::replace(&mut holder.arguments, Box::new([])).into_vec();
        arguments.clear();
        drop(holder);
        Ok(StatelessVacantStorage {
            live,
            cleanup,
            arguments,
        })
    }
    fn into_retirement(mut self) -> StatelessRetirement {
        let mut holder = self.0.pop().expect("occupied stateless owner");
        let mut cleanup = holder
            .retirement
            .take()
            .expect("operation admitted its cleanup before effects");
        let (future, yielding) = match holder.terminal.take() {
            Some(ResidentStatelessBifTerminal::Trap(future)) => (Some(future), None),
            Some(ResidentStatelessBifTerminal::Yielding(seed)) => (None, Some(seed)),
            _ => (None, None),
        };
        let init_notification = holder.init_notification.take().map(|mut notification| {
            ResidentInitNotificationRetirement {
                source: notification.source.take(),
                detach: notification
                    .detach
                    .take()
                    .map(dreamvm_gc::ProcessOwnedTermCohortDetachSession::into_cancellation),
            }
        });
        cleanup.0.push(StatelessSources {
            trace_session_retirement: core::mem::take(&mut holder.trace_session_retirement),
            retirement_incident: holder.retirement_incident.take(),
            dist_spawn_abandon: None,
            owner: Some(holder.owner),
            init_get_argument: holder.init_get_argument.take(),
            config_fd: holder
                .config_fd
                .take()
                .map(|owner| owner.into_cancellation()),
            code_atomic_load: holder
                .code_atomic_load
                .take()
                .map(|owner| owner.into_cancellation()),
            remote_flag: holder
                .remote_flag
                .take()
                .map(|mut owner| selected_process_flag::take_retirement(&mut owner[0])),
            system_info_sequential_tracer: holder.system_info_sequential_tracer.take(),
            system_logger_next: holder.system_logger_next.take(),
            net_kernel_result: holder.net_kernel_result.take(),
            compatibility_build: holder.compatibility_build.take(),
            init_notification,
            runtime_debugger_notify: holder.runtime_debugger_notify.take(),
            make_fun3: holder.make_fun3.take(),
            binary_match: holder.binary_match.take(),
            erl_debugger_breakpoint: holder.erl_debugger_breakpoint.take(),
            once_terminal: holder.once_terminal.take(),
            future,
            yielding,
        });
        // Arguments, result and exception seats disappear only with this lexical
        // holder. No execution coordinate enters StatelessSources.
        cleanup
    }
}
impl core::ops::Deref for ResidentStatelessBifOwner {
    type Target = ResidentStatelessBifCohort;
    fn deref(&self) -> &Self::Target {
        self.0.first().expect("occupied stateless owner")
    }
}
impl core::ops::DerefMut for ResidentStatelessBifOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.first_mut().expect("occupied stateless owner")
    }
}

/// Preadmitted cleanup backing; no execution seat or resume operation.
pub struct StatelessRetirement(Vec<StatelessSources>);
#[derive(Default)]
pub(crate) struct StatelessSources {
    trace_session_retirement: Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>,
    retirement_incident: Option<Box<dyn core::any::Any + Send>>,
    dist_spawn_abandon: Option<dreamvm_process::DistSpawnAbandonRetirement>,
    owner: Option<ExecutionModuleDispatchBorrow>,
    init_get_argument: Option<InitGetArgumentAnswer>,
    config_fd: Option<selected_config_fd::ConfigFdCancellation>,
    code_atomic_load: Option<selected_atomic_load::AtomicLoadCancellation>,
    remote_flag: Option<selected_process_flag::RemoteFlagInputRetirement>,
    system_info_sequential_tracer: Option<SystemInfoSequentialTracerAnswer>,
    system_logger_next: Option<dreamvm_bif_erlang::vm_registries::SystemLoggerDestination>,
    net_kernel_result: Option<NetKernelResultAnswer>,
    compatibility_build: Option<ResidentCompatibilityBuildAnswer>,
    init_notification: Option<ResidentInitNotificationRetirement>,
    runtime_debugger_notify: Option<RuntimeDebuggerNotifyAnswer>,
    make_fun3: Option<ResidentMakeFun3Answer>,
    binary_match: Option<ResidentBinaryMatchAnswer>,
    erl_debugger_breakpoint: Option<ErlDebuggerBreakpointVerdict>,
    once_terminal: Option<ResidentStatelessBifOnceTerminal>,
    future: Option<dreamvm_error::TrapFuture>,
    yielding: Option<dreamvm_error::YieldingBifStart>,
}
impl StatelessRetirement {
    // Admit an empty original source before any session upgrade or removal.
    pub(super) fn try_admit_trace_sources() -> Result<Self, NativeCallBackendRejection> {
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(1)
            .map_err(|_| NativeCallBackendRejection::Allocation)?;
        sources.push(StatelessSources::default());
        Ok(Self(sources))
    }

    pub(super) fn trace_sources_mut(&mut self) -> TraceSessionSourceSlots<'_> {
        let source = self.0.first_mut().expect("admitted direct process source");
        (
            &mut source.trace_session_retirement,
            &mut source.retirement_incident,
        )
    }

    pub(super) fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        macro_rules! keep {
            ($result:expr) => {
                if let Err(incident) = $result {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        contain_inline_owned_drop(incident);
                    }
                }
            };
        }
        macro_rules! retire {
            ($value:expr) => {
                keep!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop($value)
                )));
            };
        }
        for sources in self.0 {
            if let Some(incident) = sources.retirement_incident {
                keep!(Err::<(), _>(incident));
            }
            if let Some(owner) = sources.dist_spawn_abandon {
                keep!(owner.retire());
            }
            for source in sources.trace_session_retirement {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| source.retire())) {
                    Ok(result) => keep!(result),
                    Err(incident) => keep!(Err::<(), _>(incident)),
                }
            }
            retire!(sources.owner);
            retire!(sources.init_get_argument);
            if let Some(owner) = sources.config_fd {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.retire())) {
                    Ok(result) => {
                        keep!(result);
                    }
                    Err(incident) => {
                        keep!(Err::<(), _>(incident));
                    }
                }
            }
            if let Some(owner) = sources.code_atomic_load {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.retire())) {
                    Ok(result) => {
                        keep!(result);
                    }
                    Err(incident) => {
                        keep!(Err::<(), _>(incident));
                    }
                }
            }
            if let Some(source) = sources.remote_flag {
                keep!(source.retire());
            }
            retire!(sources.system_info_sequential_tracer);
            retire!(sources.system_logger_next);
            retire!(sources.net_kernel_result);
            retire!(sources.compatibility_build);
            if let Some(owner) = sources.init_notification {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.retire())) {
                    Ok(result) => {
                        keep!(result);
                    }
                    Err(incident) => {
                        keep!(Err::<(), _>(incident));
                    }
                }
            }
            retire!(sources.runtime_debugger_notify);
            retire!(sources.make_fun3);
            retire!(sources.binary_match);
            retire!(sources.erl_debugger_breakpoint);
            retire!(sources.once_terminal);
            retire!(sources.future);
            retire!(sources.yielding);
        }
        first.map_or(Ok(()), Err)
    }
}
impl ProcessImpl {
    /// Preadmit the existing cold retirement source before abandoning a spawn.
    ///
    /// # Errors
    ///
    /// Returns allocation failure before changing the existing retirement.
    #[doc(hidden)]
    pub fn prepare_dist_spawn_abandon_retirement(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<(), NativeCallBackendRejection> {
        self.validate_direct_process_bif_call(call)
            .map_err(|_| NativeCallBackendRejection::Invariant)?;
        if let Some(target) = call.materialized_target {
            let holder = self
                .gates
                .resident_stateless_bif_mut()
                .as_mut()
                .filter(|holder| holder.generation == target.generation)
                .ok_or(NativeCallBackendRejection::Invariant)?;
            let retirement = holder
                .retirement
                .as_mut()
                .ok_or(NativeCallBackendRejection::Invariant)?;
            if retirement.0.is_empty() {
                // Reserve both the abandonment source and the holder's later
                // retirement before any original source is withdrawn.
                retirement
                    .0
                    .try_reserve(2)
                    .map_err(|_| NativeCallBackendRejection::Allocation)?;
                retirement.0.push(StatelessSources::default());
            }
            return Ok(());
        }
        let slot = self.gates.resident_code_mutation_retirement_mut();
        let present = matches!(&*slot, Some(ResidentCodeMutationRetirement::Stateless(_)))
            || matches!(&*slot, Some(ResidentCodeMutationRetirement::TraceCleanup(sources)) if sources.stateless.is_some());
        if !present {
            let sources = StatelessRetirement::try_admit_trace_sources()?;
            let mut combined = ResidentTraceRetirement::empty();
            if let Some(previous) = slot.take() {
                combined.absorb(previous);
            }
            combined.absorb(ResidentCodeMutationRetirement::Stateless(sources));
            *slot = Some(ResidentCodeMutationRetirement::TraceCleanup(combined));
        }
        Ok(())
    }

    fn dist_spawn_abandon_retirement_slot(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> &mut Option<dreamvm_process::DistSpawnAbandonRetirement> {
        let sources = if let Some(target) = call.materialized_target {
            let holder = self
                .gates
                .resident_stateless_bif_mut()
                .as_mut()
                .filter(|holder| holder.generation == target.generation)
                .expect("original materialized BIF owner");
            holder
                .retirement
                .as_mut()
                .expect("preadmitted holder retirement")
        } else {
            match self.gates.resident_code_mutation_retirement_mut().as_mut() {
                Some(ResidentCodeMutationRetirement::Stateless(sources)) => sources,
                Some(ResidentCodeMutationRetirement::TraceCleanup(combined)) => combined
                    .stateless
                    .as_mut()
                    .expect("preadmitted stateless retirement"),
                _ => panic!("preadmitted stateless retirement is missing"),
            }
        };
        &mut sources
            .0
            .first_mut()
            .expect("preadmitted stateless source")
            .dist_spawn_abandon
    }

    /// Seat the empty preadmitted spawn receipt before withdrawing any source.
    ///
    /// # Panics
    ///
    /// Panics if admission was not performed or a previous receipt is present.
    #[doc(hidden)]
    pub fn retain_dist_spawn_abandon_retirement(
        &mut self,
        call: &ResidentProcessBifCall,
        retirement: dreamvm_process::DistSpawnAbandonRetirement,
    ) {
        let slot = self.dist_spawn_abandon_retirement_slot(call);
        assert!(slot.is_none());
        *slot = Some(retirement);
    }

    /// Lend the seated owner while the original sources are withdrawn.
    ///
    /// The exact receipt returns to its preadmitted seat even if the visit
    /// unwinds. The visit must not advance or remove the selected call.
    ///
    /// # Panics
    ///
    /// Resumes a panic from the visit after restoring the original owner.
    /// Panics if the original receipt was not seated.
    #[doc(hidden)]
    pub fn with_dist_spawn_abandon_retirement<R>(
        &mut self,
        call: &ResidentProcessBifCall,
        visit: impl FnOnce(&mut Self, &mut dreamvm_process::DistSpawnAbandonRetirement) -> R,
    ) -> R {
        let mut retirement = self
            .dist_spawn_abandon_retirement_slot(call)
            .take()
            .expect("preadmitted spawn retirement");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            visit(self, &mut retirement)
        }));
        self.retain_dist_spawn_abandon_retirement(call, retirement);
        match result {
            Ok(value) => value,
            Err(incident) => std::panic::resume_unwind(incident),
        }
    }

    /// Withdraw an empty receipt after prepublication refusal.
    ///
    /// # Panics
    ///
    /// Panics if the receipt is missing or already owns a withdrawn source.
    #[doc(hidden)]
    pub fn take_empty_dist_spawn_abandon_retirement(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> dreamvm_process::DistSpawnAbandonRetirement {
        let slot = self.dist_spawn_abandon_retirement_slot(call);
        assert!(
            slot.as_ref()
                .expect("preadmitted spawn retirement")
                .is_empty()
        );
        slot.take().expect("checked spawn retirement")
    }

    pub(super) fn retire_stateless_owner(&mut self, owner: ResidentStatelessBifOwner) {
        self.retain_resident_code_mutation_retirement(ResidentCodeMutationRetirement::Stateless(
            owner.into_retirement(),
        ));
    }
    pub(super) fn clear_resident_stateless_bif(&mut self) {
        if let Some(owner) = self.gates.resident_stateless_bif_mut().take() {
            self.retire_stateless_owner(owner);
        }
    }
}

pub(crate) struct ResidentStatelessBifOwnerOwnerFlight(
    crate::resident_owner_transfer::Flight<Vec<ResidentStatelessBifCohort>>,
);
impl crate::resident_owner_transfer::Custody for ResidentStatelessBifOwner {
    type Flight = ResidentStatelessBifOwnerOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<Vec<ResidentStatelessBifCohort>>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<Vec<ResidentStatelessBifCohort>>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (f0_forward, f0_inverse) =
            <Vec<ResidentStatelessBifCohort> as crate::resident_owner_transfer::Custody>::prepare(
                &self.0, scope, lease,
            )?;
        Ok(((f0_forward,), (f0_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let f0_storage = <Vec<ResidentStatelessBifCohort> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.0, scope, lease)?;
        Ok((f0_storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Vec<ResidentStatelessBifCohort> as crate::resident_owner_transfer::Custody>::validate_restore(&source.0, scope, lease)?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (f0_storage,) = storage;
        let ResidentStatelessBifOwner(f0) = self;
        ResidentStatelessBifOwnerOwnerFlight(
            <Vec<ResidentStatelessBifCohort> as crate::resident_owner_transfer::Custody>::withdraw(
                f0, f0_storage,
            ),
        )
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (f0_storage,) = storage;
        let ResidentStatelessBifOwnerOwnerFlight(f0) = source;
        ResidentStatelessBifOwner(
            <Vec<ResidentStatelessBifCohort> as crate::resident_owner_transfer::Custody>::restore(
                f0, f0_storage,
            ),
        )
    }
}

pub(crate) struct StatelessRetirementOwnerFlight(
    crate::resident_owner_transfer::Flight<Vec<StatelessSources>>,
);
impl crate::resident_owner_transfer::Custody for StatelessRetirement {
    type Flight = StatelessRetirementOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<Vec<StatelessSources>>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<Vec<StatelessSources>>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (f0_forward, f0_inverse) =
            <Vec<StatelessSources> as crate::resident_owner_transfer::Custody>::prepare(
                &self.0, scope, lease,
            )?;
        Ok(((f0_forward,), (f0_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let f0_storage =
            <Vec<StatelessSources> as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.0, scope, lease,
            )?;
        Ok((f0_storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Vec<StatelessSources> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.0, scope, lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (f0_storage,) = storage;
        let StatelessRetirement(f0) = self;
        StatelessRetirementOwnerFlight(
            <Vec<StatelessSources> as crate::resident_owner_transfer::Custody>::withdraw(
                f0, f0_storage,
            ),
        )
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (f0_storage,) = storage;
        let StatelessRetirementOwnerFlight(f0) = source;
        StatelessRetirement(
            <Vec<StatelessSources> as crate::resident_owner_transfer::Custody>::restore(
                f0, f0_storage,
            ),
        )
    }
}

pub(crate) struct ResidentStatelessBifInlineAdmissionOwnerFlight {
    owner: crate::resident_owner_transfer::Flight<ResidentStatelessBifOwner>,
    retirement: crate::resident_owner_transfer::Flight<StatelessRetirement>,
    arguments: Box<[ProcessWord]>,
    trace_session_retirement: Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>,
    retirement_incident: Option<Box<dyn core::any::Any + Send>>,
}
impl crate::resident_owner_transfer::Custody for ResidentStatelessBifInlineAdmission {
    type Flight = ResidentStatelessBifInlineAdmissionOwnerFlight;
    type Forward = (
        crate::resident_owner_transfer::Forward<ResidentStatelessBifOwner>,
        crate::resident_owner_transfer::Forward<StatelessRetirement>,
    );
    type Inverse = (
        crate::resident_owner_transfer::Inverse<ResidentStatelessBifOwner>,
        crate::resident_owner_transfer::Inverse<StatelessRetirement>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (owner_forward, owner_inverse) =
            <ResidentStatelessBifOwner as crate::resident_owner_transfer::Custody>::prepare(
                &self.owner,
                scope,
                lease,
            )?;
        let (retirement_forward, retirement_inverse) =
            <StatelessRetirement as crate::resident_owner_transfer::Custody>::prepare(
                &self.retirement,
                scope,
                lease,
            )?;
        Ok((
            (owner_forward, retirement_forward),
            (owner_inverse, retirement_inverse),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let owner = <ResidentStatelessBifOwner as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.owner,
            scope,
            lease,
        )?;
        let retirement =
            <StatelessRetirement as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.retirement,
                scope,
                lease,
            )?;
        Ok((owner, retirement))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentStatelessBifOwner as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.owner,
            scope,
            lease,
        )?;
        <StatelessRetirement as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.retirement,
            scope,
            lease,
        )
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (owner_storage, retirement_storage) = storage;
        let ResidentStatelessBifInlineAdmission {
            owner,
            retirement,
            arguments,
            trace_session_retirement,
            retirement_incident,
        } = self;
        ResidentStatelessBifInlineAdmissionOwnerFlight {
            owner: <ResidentStatelessBifOwner as crate::resident_owner_transfer::Custody>::withdraw(
                owner,
                owner_storage,
            ),
            retirement: <StatelessRetirement as crate::resident_owner_transfer::Custody>::withdraw(
                retirement,
                retirement_storage,
            ),
            arguments,
            trace_session_retirement,
            retirement_incident,
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (owner_storage, retirement_storage) = storage;
        let ResidentStatelessBifInlineAdmissionOwnerFlight {
            owner,
            retirement,
            arguments,
            trace_session_retirement,
            retirement_incident,
        } = source;
        ResidentStatelessBifInlineAdmission {
            owner: <ResidentStatelessBifOwner as crate::resident_owner_transfer::Custody>::restore(
                owner,
                owner_storage,
            ),
            retirement: <StatelessRetirement as crate::resident_owner_transfer::Custody>::restore(
                retirement,
                retirement_storage,
            ),
            arguments,
            trace_session_retirement,
            retirement_incident,
        }
    }
}

pub(crate) struct ResidentStatelessBifRequestOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    target: ResidentBifTarget,
    site: ResidentStatelessBifSite,
    destination: Register,
    fail: Label,
    tail: bool,
    owner: ExecutionModuleDispatchBorrow,
    activated: Box<[ResidentActivatedOperandCoordinate]>,
    literal_slots: Box<[usize]>,
    inline_admission:
        crate::resident_owner_transfer::Flight<Option<ResidentStatelessBifInlineAdmission>>,
    _thread_bound: (),
}
impl crate::resident_owner_transfer::Custody for ResidentStatelessBifRequest {
    type Flight = ResidentStatelessBifRequestOwnerFlight;
    type Forward =
        (crate::resident_owner_transfer::Forward<Option<ResidentStatelessBifInlineAdmission>>,);
    type Inverse =
        (crate::resident_owner_transfer::Inverse<Option<ResidentStatelessBifInlineAdmission>>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (inline_forward, inline_inverse) =
            <Option<ResidentStatelessBifInlineAdmission> as crate::resident_owner_transfer::Custody>::prepare(
                &self.inline_admission,
                scope,
                lease,
            )?;
        Ok(((inline_forward,), (inline_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let inline_storage =
            <Option<ResidentStatelessBifInlineAdmission> as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.inline_admission,
                scope,
                lease,
            )?;
        Ok((inline_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ResidentStatelessBifInlineAdmission> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.inline_admission,
            scope,
            lease,
        )
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (inline_storage,) = storage;
        let ResidentStatelessBifRequest {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
            inline_admission,
            _thread_bound: _,
        } = self;
        ResidentStatelessBifRequestOwnerFlight {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
            inline_admission:
                <Option<ResidentStatelessBifInlineAdmission> as crate::resident_owner_transfer::Custody>::withdraw(
                    inline_admission,
                    inline_storage,
                ),
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (inline_storage,) = storage;
        let ResidentStatelessBifRequestOwnerFlight {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
            inline_admission,
            _thread_bound: _,
        } = source;
        ResidentStatelessBifRequest {
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            activated,
            literal_slots,
            inline_admission:
                <Option<ResidentStatelessBifInlineAdmission> as crate::resident_owner_transfer::Custody>::restore(
                    inline_admission,
                    inline_storage,
                ),
            _thread_bound: core::marker::PhantomData,
        }
    }
}

pub(crate) struct StatelessSourcesOwnerFlight {
    trace_session_retirement: Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>,
    retirement_incident: Option<Box<dyn core::any::Any + Send>>,
    dist_spawn_abandon: Option<dreamvm_process::DistSpawnAbandonRetirement>,
    owner: Option<ExecutionModuleDispatchBorrow>,
    init_get_argument: Option<InitGetArgumentAnswer>,
    config_fd:
        crate::resident_owner_transfer::Flight<Option<selected_config_fd::ConfigFdCancellation>>,
    code_atomic_load: crate::resident_owner_transfer::Flight<
        Option<selected_atomic_load::AtomicLoadCancellation>,
    >,
    remote_flag: Option<selected_process_flag::RemoteFlagInputRetirement>,
    system_info_sequential_tracer: Option<SystemInfoSequentialTracerAnswer>,
    system_logger_next: Option<dreamvm_bif_erlang::vm_registries::SystemLoggerDestination>,
    net_kernel_result: Option<NetKernelResultAnswer>,
    compatibility_build: Option<ResidentCompatibilityBuildAnswer>,
    init_notification: Option<ResidentInitNotificationRetirement>,
    runtime_debugger_notify: Option<RuntimeDebuggerNotifyAnswer>,
    make_fun3: Option<ResidentMakeFun3Answer>,
    binary_match: Option<ResidentBinaryMatchAnswer>,
    erl_debugger_breakpoint: Option<ErlDebuggerBreakpointVerdict>,
    once_terminal: crate::resident_owner_transfer::Flight<Option<ResidentStatelessBifOnceTerminal>>,
    future: Option<dreamvm_error::TrapFuture>,
    yielding: crate::resident_owner_transfer::Flight<Option<dreamvm_error::YieldingBifStart>>,
}
impl crate::resident_owner_transfer::Custody for StatelessSources {
    type Flight = StatelessSourcesOwnerFlight;
    type Forward = (
        crate::resident_owner_transfer::Forward<Option<selected_config_fd::ConfigFdCancellation>>,
        crate::resident_owner_transfer::Forward<
            Option<selected_atomic_load::AtomicLoadCancellation>,
        >,
        crate::resident_owner_transfer::Forward<Option<ResidentStatelessBifOnceTerminal>>,
        crate::resident_owner_transfer::Forward<Option<dreamvm_error::YieldingBifStart>>,
    );
    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<selected_config_fd::ConfigFdCancellation>>,
        crate::resident_owner_transfer::Inverse<
            Option<selected_atomic_load::AtomicLoadCancellation>,
        >,
        crate::resident_owner_transfer::Inverse<Option<ResidentStatelessBifOnceTerminal>>,
        crate::resident_owner_transfer::Inverse<Option<dreamvm_error::YieldingBifStart>>,
    );
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (config_fd_forward, config_fd_inverse) = <Option<
            selected_config_fd::ConfigFdCancellation,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.config_fd, scope, lease
        )?;
        let (code_atomic_load_forward, code_atomic_load_inverse) = <Option<
            selected_atomic_load::AtomicLoadCancellation,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.code_atomic_load,
            scope,
            lease,
        )?;
        let (once_terminal_forward, once_terminal_inverse) = <Option<
            ResidentStatelessBifOnceTerminal,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.once_terminal, scope, lease
        )?;
        let (yielding_forward, yielding_inverse) = <Option<dreamvm_error::YieldingBifStart> as crate::resident_owner_transfer::Custody>::prepare(&self.yielding, scope, lease)?;
        Ok((
            (
                config_fd_forward,
                code_atomic_load_forward,
                once_terminal_forward,
                yielding_forward,
            ),
            (
                config_fd_inverse,
                code_atomic_load_inverse,
                once_terminal_inverse,
                yielding_inverse,
            ),
        ))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let config_fd_storage = <Option<selected_config_fd::ConfigFdCancellation> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.config_fd, scope, lease)?;
        let code_atomic_load_storage = <Option<selected_atomic_load::AtomicLoadCancellation> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.code_atomic_load, scope, lease)?;
        let once_terminal_storage = <Option<ResidentStatelessBifOnceTerminal> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.once_terminal, scope, lease)?;
        let yielding_storage = <Option<dreamvm_error::YieldingBifStart> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.yielding, scope, lease)?;
        Ok((
            config_fd_storage,
            code_atomic_load_storage,
            once_terminal_storage,
            yielding_storage,
        ))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<selected_config_fd::ConfigFdCancellation> as crate::resident_owner_transfer::Custody>::validate_restore(&source.config_fd, scope, lease)?;
        <Option<selected_atomic_load::AtomicLoadCancellation> as crate::resident_owner_transfer::Custody>::validate_restore(&source.code_atomic_load, scope, lease)?;
        <Option<ResidentStatelessBifOnceTerminal> as crate::resident_owner_transfer::Custody>::validate_restore(&source.once_terminal, scope, lease)?;
        <Option<dreamvm_error::YieldingBifStart> as crate::resident_owner_transfer::Custody>::validate_restore(&source.yielding, scope, lease)?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (config_fd_storage, code_atomic_load_storage, once_terminal_storage, yielding_storage) =
            storage;
        let StatelessSources {
            trace_session_retirement,
            retirement_incident,
            dist_spawn_abandon,
            owner,
            init_get_argument,
            config_fd,
            code_atomic_load,
            remote_flag,
            system_info_sequential_tracer,
            system_logger_next,
            net_kernel_result,
            compatibility_build,
            init_notification,
            runtime_debugger_notify,
            make_fun3,
            binary_match,
            erl_debugger_breakpoint,
            once_terminal,
            future,
            yielding,
        } = self;
        StatelessSourcesOwnerFlight { trace_session_retirement, retirement_incident, dist_spawn_abandon, owner, init_get_argument, config_fd: <Option<selected_config_fd::ConfigFdCancellation> as crate::resident_owner_transfer::Custody>::withdraw(config_fd, config_fd_storage), code_atomic_load: <Option<selected_atomic_load::AtomicLoadCancellation> as crate::resident_owner_transfer::Custody>::withdraw(code_atomic_load, code_atomic_load_storage), remote_flag, system_info_sequential_tracer, system_logger_next, net_kernel_result, compatibility_build, init_notification, runtime_debugger_notify, make_fun3, binary_match, erl_debugger_breakpoint, once_terminal: <Option<ResidentStatelessBifOnceTerminal> as crate::resident_owner_transfer::Custody>::withdraw(once_terminal, once_terminal_storage), future, yielding: <Option<dreamvm_error::YieldingBifStart> as crate::resident_owner_transfer::Custody>::withdraw(yielding, yielding_storage) }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (config_fd_storage, code_atomic_load_storage, once_terminal_storage, yielding_storage) =
            storage;
        let StatelessSourcesOwnerFlight {
            trace_session_retirement,
            retirement_incident,
            dist_spawn_abandon,
            owner,
            init_get_argument,
            config_fd,
            code_atomic_load,
            remote_flag,
            system_info_sequential_tracer,
            system_logger_next,
            net_kernel_result,
            compatibility_build,
            init_notification,
            runtime_debugger_notify,
            make_fun3,
            binary_match,
            erl_debugger_breakpoint,
            once_terminal,
            future,
            yielding,
        } = source;
        StatelessSources { trace_session_retirement, retirement_incident, dist_spawn_abandon, owner, init_get_argument, config_fd: <Option<selected_config_fd::ConfigFdCancellation> as crate::resident_owner_transfer::Custody>::restore(config_fd, config_fd_storage), code_atomic_load: <Option<selected_atomic_load::AtomicLoadCancellation> as crate::resident_owner_transfer::Custody>::restore(code_atomic_load, code_atomic_load_storage), remote_flag, system_info_sequential_tracer, system_logger_next, net_kernel_result, compatibility_build, init_notification, runtime_debugger_notify, make_fun3, binary_match, erl_debugger_breakpoint, once_terminal: <Option<ResidentStatelessBifOnceTerminal> as crate::resident_owner_transfer::Custody>::restore(once_terminal, once_terminal_storage), future, yielding: <Option<dreamvm_error::YieldingBifStart> as crate::resident_owner_transfer::Custody>::restore(yielding, yielding_storage) }
    }
}

impl crate::resident_owner_transfer::Custody for StatelessVacantStorage {
    type Flight = [usize; 3];
    type Forward = ();
    type Inverse = Self;
    fn prepare(
        &self,
        _: &mut dreamvm_gc::ProcessTermScope<'_>,
        _: &dreamvm_term::SchedulerTermLease,
    ) -> Result<((), Self), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        // Generic rollback needs only inert capacity. The public source rollback
        // retains the original empty allocations separately. Admission replenishes
        // missing live and cleanup capacity before any operation effects.
        Ok((
            (),
            Self {
                live: Vec::new(),
                cleanup: StatelessRetirement(Vec::new()),
                arguments: Vec::new(),
            },
        ))
    }
    fn prepare_restore(
        capacities: &[usize; 3],
        _: &mut dreamvm_gc::ProcessTermScope<'_>,
        _: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let mut live = Vec::new();
        let mut cleanup = Vec::new();
        let mut arguments = Vec::new();
        live.try_reserve_exact(capacities[0])
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        cleanup
            .try_reserve_exact(capacities[1])
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        arguments
            .try_reserve_exact(capacities[2])
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        Ok(Self {
            live,
            cleanup: StatelessRetirement(cleanup),
            arguments,
        })
    }
    fn validate_restore(
        _: &[usize; 3],
        _: &mut dreamvm_gc::ProcessTermScope<'_>,
        _: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }
    fn withdraw(self, _: ()) -> [usize; 3] {
        self.capacities()
    }
    fn restore(_: [usize; 3], storage: Self) -> Self {
        storage
    }
}
impl StatelessVacantStorage {
    #[cfg(test)]
    pub(super) fn allocation_identity(&self) -> [usize; 3] {
        [
            self.live.as_ptr() as usize,
            self.cleanup.0.as_ptr() as usize,
            self.arguments.as_ptr() as usize,
        ]
    }
    pub(super) fn capacities(&self) -> [usize; 3] {
        [
            self.live.capacity(),
            self.cleanup.0.capacity(),
            self.arguments.capacity(),
        ]
    }
}
