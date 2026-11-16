//! Custody impls and the owner-transfer and flight types.

use crate::*;

impl ResidentProcessBifCall {
    /// Selected process inventory row invoked at the lexical site.
    #[must_use]
    pub const fn bif(&self) -> dreamvm_process::ProcessBifIndex {
        self.bif
    }

    /// Opcode site whose current frame may already be the private NIF stub.
    #[must_use]
    pub const fn site(&self) -> ResidentStatelessBifSite {
        self.site
    }

    /// Whether the opcode carries a guard failure branch.
    #[must_use]
    pub fn has_failure_branch(&self) -> bool {
        self.fail != Label::NO_FAIL
    }

    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            bif,
            resume_ip,
            continuation_ip,
            failure_ip,
            site,
            destination,
            prepared_destination,
            fail,
            tail,
            owner,
            argument_count,
            materialized_target,
            _thread_bound,
        } = self;
        let _: &dreamvm_process::ProcessBifIndex = bif;
        let _: &usize = resume_ip;
        let _: &Option<usize> = continuation_ip;
        let _: &Option<usize> = failure_ip;
        let _: &ResidentStatelessBifSite = site;
        let _: &Register = destination;
        let _: &ResidentOperandDestination = prepared_destination;
        let _: &Label = fail;
        let _: &bool = tail;
        let _: &ExecutionModuleDispatchBorrow = owner;
        let _: &usize = argument_count;
        let _: &Option<PreparedResidentStatelessBifTarget> = materialized_target;
        let _: &core::marker::PhantomData<std::rc::Rc<()>> = _thread_bound;
    }
}

impl ResidentYieldingMapSnapshotSlab {
    pub(crate) fn prepare(
        wrapper_generation: core::num::NonZeroU64,
        start: &dreamvm_error::YieldingBifStart,
        roots: &ResidentYieldingRootSlab,
        root_ids: &[dreamvm_error::YieldingRootId],
    ) -> Result<
        (Self, Vec<dreamvm_error::YieldingMapSnapshotId>),
        dreamvm_error::YieldingResumeFailure,
    > {
        let snapshot_count = start.map_snapshot_seed_count();
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(snapshot_count)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        let mut ids = Vec::new();
        ids.try_reserve_exact(snapshot_count)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        let initial_generation = core::num::NonZeroU64::MIN;

        for index in 0..snapshot_count {
            let seed = start
                .map_snapshot_seed(index)
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
            let map = root_ids
                .get(seed.map_root_index())
                .copied()
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
            roots.validate(map)?;
            slots.push(ResidentYieldingMapSnapshotSlot {
                generation: initial_generation,
                map: Some(map),
                direction: seed.direction(),
                role: seed.role(),
                position: 0,
                order: dreamvm_term::PreparedResidentMapSnapshotOrder::Representation,
                semantic_roots: Vec::new(),
                semantic_root_admission: None,
                semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
                ready_entry: None,
                ready_has_more: None,
                postcollection_source_category_ordinal: None,
            });
            ids.push(dreamvm_error::YieldingMapSnapshotId::from_resident_parts(
                wrapper_generation,
                index,
                initial_generation,
            ));
        }
        if start.map_snapshot_seed(snapshot_count).is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }

        Ok((
            Self {
                wrapper_generation,
                slots,
            },
            ids,
        ))
    }
}

impl ResidentYieldingBif {
    pub(crate) fn prepare(
        wrapper_generation: core::num::NonZeroU64,
        start: dreamvm_error::YieldingBifStart,
        arguments: &[ProcessWord],
        origin_bif: Option<(BifRef, ResidentStatelessBifSite)>,
        nil: ProcessWord,
    ) -> Result<Self, dreamvm_error::YieldingResumeFailure> {
        let mut retained = Some(start);
        Self::prepare_retaining_start(
            wrapper_generation,
            &mut retained,
            arguments,
            origin_bif,
            nil,
        )
    }
}

pub(crate) struct ParkedResidentProcessBifTrapOwnerFlight {
    call: crate::resident_owner_transfer::Flight<ResidentProcessBifCall>,
    stage: ParkedResidentProcessBifTrapStage,
    fallback: Option<ProcessBifMfaFallback>,
}

impl crate::resident_owner_transfer::Custody for ParkedResidentProcessBifTrapInner {
    type Flight = ParkedResidentProcessBifTrapOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<ResidentProcessBifCall>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<ResidentProcessBifCall>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (call_forward, call_inverse) =
            <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::prepare(
                &self.call, scope, lease,
            )?;
        Ok(((call_forward,), (call_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let call_storage =
            <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.call,
                scope,
                lease,
            )?;
        Ok((call_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.call,
            scope,
            lease,
        )?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (call_storage,) = storage;
        let ParkedResidentProcessBifTrapInner {
            call,
            stage,
            fallback,
        } = self;
        ParkedResidentProcessBifTrapOwnerFlight {
            call: <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::withdraw(
                call,
                call_storage,
            ),
            stage,
            fallback,
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (call_storage,) = storage;
        let ParkedResidentProcessBifTrapOwnerFlight {
            call,
            stage,
            fallback,
        } = source;
        ParkedResidentProcessBifTrapInner {
            call: <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::restore(
                call,
                call_storage,
            ),
            stage,
            fallback,
        }
    }
}

pub(crate) struct PreparedResidentStatelessBifTargetOwnerFlight {
    generation: core::num::NonZeroU64,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for PreparedResidentStatelessBifTarget {
    type Flight = PreparedResidentStatelessBifTargetOwnerFlight;

    type Forward = ();

    type Inverse = ();

    fn prepare(
        &self,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        Ok(((), ()))
    }

    fn prepare_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn validate_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let () = storage;
        let PreparedResidentStatelessBifTarget {
            generation,
            _thread_bound,
        } = self;
        PreparedResidentStatelessBifTargetOwnerFlight {
            generation,
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let () = storage;
        let PreparedResidentStatelessBifTargetOwnerFlight {
            generation,
            _thread_bound,
        } = source;
        PreparedResidentStatelessBifTarget {
            generation,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

pub(crate) struct PreparedYieldingBuildTargetOwnerFlight {
    kind: PreparedYieldingBuildTargetKind,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for PreparedYieldingBuildTarget {
    type Flight = PreparedYieldingBuildTargetOwnerFlight;

    type Forward = ();

    type Inverse = ();

    fn prepare(
        &self,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        Ok(((), ()))
    }

    fn prepare_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn validate_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let () = storage;
        let PreparedYieldingBuildTarget {
            kind,
            _thread_bound,
        } = self;
        PreparedYieldingBuildTargetOwnerFlight {
            kind,
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let () = storage;
        let PreparedYieldingBuildTargetOwnerFlight {
            kind,
            _thread_bound,
        } = source;
        PreparedYieldingBuildTarget {
            kind,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

pub(crate) struct ProcessImplColdOwnerFlight {
    resident_persistent_term:
        crate::resident_owner_transfer::Flight<Option<ResidentPersistentTermHolder>>,
    next_resident_persistent_term_generation: core::num::NonZeroU64,
    resident_port_source: crate::resident_owner_transfer::Flight<Option<ResidentPortSourceOwner>>,
    parked_port_request: crate::resident_owner_transfer::Flight<Option<ParkedPortRequestOwner>>,
    completed_return: crate::resident_owner_transfer::Flight<Option<ResidentCompletedReturnOwner>>,
    parked_resident_ets_folds: crate::resident_owner_transfer::Flight<
        crate::resident_owner_transfer::ColdVec<ResidentEtsOwner>,
    >,
    pending_load_binary_purge: Option<PendingLoadBinaryPurge>,
    callable_purge_token: Option<CallablePurgeToken>,
    on_load_coordinator: Option<OnLoadCoordinatorState>,
    pending_callable_admission: Option<PendingCallableAdmissionRetry>,
    pending_callable_admission_root: Option<ProcessWord>,
    pending_dynamic_apply_outer: crate::resident_owner_transfer::ColdVec<SelectedDynamicApplyOuter>,
    pending_dynamic_apply_ready_result: Option<ProcessWord>,
    pending_module_activation_retry: Option<PendingModuleActivationRetryOwner>,
    resident_select_val: Option<ResidentSelectValOwner>,
    next_resident_select_val_generation: Option<core::num::NonZeroU64>,
    resident_nif_init: crate::resident_owner_transfer::Flight<Option<ResidentNifInitHolder>>,
    resident_rustler_call:
        crate::resident_owner_transfer::Flight<Option<ResidentRustlerCallHolder>>,
    next_resident_nif_init_generation: Option<core::num::NonZeroU64>,
    resident_put_record: Option<ResidentPutRecordOwner>,
    next_resident_put_record_generation: Option<core::num::NonZeroU64>,
    resident_module_info: Option<ResidentModuleInfoOwner>,
    resident_introspect_source: Option<ProcessWord>,
    next_resident_module_info_generation: Option<core::num::NonZeroU64>,
    pending_on_load_trace_retirement:
        Option<Box<[dreamvm_bif_erlang::trace::SelectedOnLoadTraceRetirement; 1]>>,
    parked_direct_process_bif_trap:
        crate::resident_owner_transfer::Flight<Option<ParkedResidentProcessBifTrap>>,
    pending_process_bif_completion:
        crate::resident_owner_transfer::Flight<Option<ResidentProcessBifCompletionOwner>>,
    pending_resident_exception_materialization: Option<PendingResidentExceptionMaterialization>,
    next_resident_exception_generation: Option<core::num::NonZeroU64>,
    pending_resident_exception_unwind: Option<PendingResidentExceptionUnwind>,
    next_resident_exception_unwind_generation: Option<core::num::NonZeroU64>,
}

impl crate::resident_owner_transfer::Custody for crate::ProcessImplCold {
    type Flight = ProcessImplColdOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<ResidentPersistentTermHolder>>,
        crate::resident_owner_transfer::Forward<Option<ResidentPortSourceOwner>>,
        crate::resident_owner_transfer::Forward<Option<ParkedPortRequestOwner>>,
        crate::resident_owner_transfer::Forward<Option<ResidentCompletedReturnOwner>>,
        crate::resident_owner_transfer::Forward<
            crate::resident_owner_transfer::ColdVec<ResidentEtsOwner>,
        >,
        crate::resident_owner_transfer::Forward<Option<ResidentNifInitHolder>>,
        crate::resident_owner_transfer::Forward<Option<ResidentRustlerCallHolder>>,
        crate::resident_owner_transfer::Forward<Option<ParkedResidentProcessBifTrap>>,
        crate::resident_owner_transfer::Forward<Option<ResidentProcessBifCompletionOwner>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<ResidentPersistentTermHolder>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentPortSourceOwner>>,
        crate::resident_owner_transfer::Inverse<Option<ParkedPortRequestOwner>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentCompletedReturnOwner>>,
        crate::resident_owner_transfer::Inverse<
            crate::resident_owner_transfer::ColdVec<ResidentEtsOwner>,
        >,
        crate::resident_owner_transfer::Inverse<Option<ResidentNifInitHolder>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentRustlerCallHolder>>,
        crate::resident_owner_transfer::Inverse<Option<ParkedResidentProcessBifTrap>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentProcessBifCompletionOwner>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (resident_persistent_term_forward, resident_persistent_term_inverse) = <Option<
            ResidentPersistentTermHolder,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.resident_persistent_term,
            scope,
            lease,
        )?;
        let (resident_port_source_forward, resident_port_source_inverse) =
            <Option<ResidentPortSourceOwner> as crate::resident_owner_transfer::Custody>::prepare(
                &self.resident_port_source,
                scope,
                lease,
            )?;
        let (parked_port_request_forward, parked_port_request_inverse) =
            <Option<ParkedPortRequestOwner> as crate::resident_owner_transfer::Custody>::prepare(
                &self.parked_port_request,
                scope,
                lease,
            )?;
        let (completed_return_forward, completed_return_inverse) = <Option<
            ResidentCompletedReturnOwner,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.completed_return,
            scope,
            lease,
        )?;
        let (parked_resident_ets_folds_forward, parked_resident_ets_folds_inverse) = <crate::resident_owner_transfer::ColdVec<
            ResidentEtsOwner,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.parked_resident_ets_folds,
            scope,
            lease,
        )?;
        let (resident_nif_init_forward, resident_nif_init_inverse) =
            <Option<ResidentNifInitHolder> as crate::resident_owner_transfer::Custody>::prepare(
                &self.resident_nif_init,
                scope,
                lease,
            )?;
        let (resident_rustler_call_forward, resident_rustler_call_inverse) = <Option<
            ResidentRustlerCallHolder,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.resident_rustler_call,
            scope,
            lease,
        )?;
        let (parked_direct_process_bif_trap_forward, parked_direct_process_bif_trap_inverse) =
            <Option<ParkedResidentProcessBifTrap> as crate::resident_owner_transfer::Custody>::prepare(
                &self.parked_direct_process_bif_trap,
                scope,
                lease,
            )?;
        let (pending_process_bif_completion_forward, pending_process_bif_completion_inverse) =
            <Option<ResidentProcessBifCompletionOwner> as crate::resident_owner_transfer::Custody>::prepare(
                &self.pending_process_bif_completion,
                scope,
                lease,
            )?;
        Ok((
            (
                resident_persistent_term_forward,
                resident_port_source_forward,
                parked_port_request_forward,
                completed_return_forward,
                parked_resident_ets_folds_forward,
                resident_nif_init_forward,
                resident_rustler_call_forward,
                parked_direct_process_bif_trap_forward,
                pending_process_bif_completion_forward,
            ),
            (
                resident_persistent_term_inverse,
                resident_port_source_inverse,
                parked_port_request_inverse,
                completed_return_inverse,
                parked_resident_ets_folds_inverse,
                resident_nif_init_inverse,
                resident_rustler_call_inverse,
                parked_direct_process_bif_trap_inverse,
                pending_process_bif_completion_inverse,
            ),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let resident_persistent_term_storage = <Option<ResidentPersistentTermHolder> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.resident_persistent_term, scope, lease)?;
        let resident_port_source_storage = <Option<ResidentPortSourceOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.resident_port_source, scope, lease)?;
        let parked_port_request_storage = <Option<ParkedPortRequestOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.parked_port_request, scope, lease)?;
        let completed_return_storage = <Option<ResidentCompletedReturnOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.completed_return, scope, lease)?;
        let parked_resident_ets_folds_storage = <crate::resident_owner_transfer::ColdVec<
            ResidentEtsOwner,
        > as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.parked_resident_ets_folds,
            scope,
            lease,
        )?;
        let resident_nif_init_storage = <Option<ResidentNifInitHolder> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.resident_nif_init, scope, lease)?;
        let resident_rustler_call_storage = <Option<ResidentRustlerCallHolder> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.resident_rustler_call, scope, lease)?;
        let parked_direct_process_bif_trap_storage = <Option<ParkedResidentProcessBifTrap> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.parked_direct_process_bif_trap, scope, lease)?;
        let pending_process_bif_completion_storage = <Option<ResidentProcessBifCompletionOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.pending_process_bif_completion, scope, lease)?;
        Ok((
            resident_persistent_term_storage,
            resident_port_source_storage,
            parked_port_request_storage,
            completed_return_storage,
            parked_resident_ets_folds_storage,
            resident_nif_init_storage,
            resident_rustler_call_storage,
            parked_direct_process_bif_trap_storage,
            pending_process_bif_completion_storage,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ResidentPersistentTermHolder> as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_persistent_term, scope, lease)?;
        <Option<ResidentPortSourceOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_port_source, scope, lease)?;
        <Option<ParkedPortRequestOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.parked_port_request, scope, lease)?;
        <Option<ResidentCompletedReturnOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.completed_return, scope, lease)?;
        <crate::resident_owner_transfer::ColdVec<ResidentEtsOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.parked_resident_ets_folds, scope, lease)?;
        <Option<ResidentNifInitHolder> as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_nif_init, scope, lease)?;
        <Option<ResidentRustlerCallHolder> as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_rustler_call, scope, lease)?;
        <Option<ParkedResidentProcessBifTrap> as crate::resident_owner_transfer::Custody>::validate_restore(&source.parked_direct_process_bif_trap, scope, lease)?;
        <Option<ResidentProcessBifCompletionOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.pending_process_bif_completion, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (
            resident_persistent_term_storage,
            resident_port_source_storage,
            parked_port_request_storage,
            completed_return_storage,
            parked_resident_ets_folds_storage,
            resident_nif_init_storage,
            resident_rustler_call_storage,
            parked_direct_process_bif_trap_storage,
            pending_process_bif_completion_storage,
        ) = storage;
        let crate::ProcessImplCold {
            resident_persistent_term,
            next_resident_persistent_term_generation,
            resident_port_source,
            parked_port_request,
            completed_return,
            parked_resident_ets_folds,
            pending_load_binary_purge,
            callable_purge_token,
            on_load_coordinator,
            pending_callable_admission,
            pending_callable_admission_root,
            pending_dynamic_apply_outer,
            pending_dynamic_apply_ready_result,
            pending_module_activation_retry,
            resident_select_val,
            next_resident_select_val_generation,
            resident_nif_init,
            resident_rustler_call,
            next_resident_nif_init_generation,
            resident_put_record,
            next_resident_put_record_generation,
            resident_module_info,
            resident_introspect_source,
            next_resident_module_info_generation,
            pending_on_load_trace_retirement,
            parked_direct_process_bif_trap,
            pending_process_bif_completion,
            pending_resident_exception_materialization,
            next_resident_exception_generation,
            pending_resident_exception_unwind,
            next_resident_exception_unwind_generation,
        } = self;
        ProcessImplColdOwnerFlight {
            resident_persistent_term: <Option<ResidentPersistentTermHolder> as crate::resident_owner_transfer::Custody>::withdraw(resident_persistent_term, resident_persistent_term_storage),
            next_resident_persistent_term_generation,
            resident_port_source: <Option<ResidentPortSourceOwner> as crate::resident_owner_transfer::Custody>::withdraw(resident_port_source, resident_port_source_storage),
            parked_port_request: <Option<ParkedPortRequestOwner> as crate::resident_owner_transfer::Custody>::withdraw(parked_port_request, parked_port_request_storage),
            completed_return: <Option<ResidentCompletedReturnOwner> as crate::resident_owner_transfer::Custody>::withdraw(completed_return, completed_return_storage),
            parked_resident_ets_folds: <crate::resident_owner_transfer::ColdVec<ResidentEtsOwner> as crate::resident_owner_transfer::Custody>::withdraw(parked_resident_ets_folds, parked_resident_ets_folds_storage),
            pending_load_binary_purge,
            callable_purge_token,
            on_load_coordinator,
            pending_callable_admission,
            pending_callable_admission_root,
            pending_dynamic_apply_outer,
            pending_dynamic_apply_ready_result,
            pending_module_activation_retry,
            resident_select_val,
            next_resident_select_val_generation,
            resident_nif_init: <Option<ResidentNifInitHolder> as crate::resident_owner_transfer::Custody>::withdraw(resident_nif_init, resident_nif_init_storage),
            resident_rustler_call: <Option<ResidentRustlerCallHolder> as crate::resident_owner_transfer::Custody>::withdraw(resident_rustler_call, resident_rustler_call_storage),
            next_resident_nif_init_generation,
            resident_put_record,
            next_resident_put_record_generation,
            resident_module_info,
            resident_introspect_source,
            next_resident_module_info_generation,
            pending_on_load_trace_retirement,
            parked_direct_process_bif_trap: <Option<ParkedResidentProcessBifTrap> as crate::resident_owner_transfer::Custody>::withdraw(parked_direct_process_bif_trap, parked_direct_process_bif_trap_storage),
            pending_process_bif_completion: <Option<ResidentProcessBifCompletionOwner> as crate::resident_owner_transfer::Custody>::withdraw(pending_process_bif_completion, pending_process_bif_completion_storage),
            pending_resident_exception_materialization,
            next_resident_exception_generation,
            pending_resident_exception_unwind,
            next_resident_exception_unwind_generation,
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (
            resident_persistent_term_storage,
            resident_port_source_storage,
            parked_port_request_storage,
            completed_return_storage,
            parked_resident_ets_folds_storage,
            resident_nif_init_storage,
            resident_rustler_call_storage,
            parked_direct_process_bif_trap_storage,
            pending_process_bif_completion_storage,
        ) = storage;
        let ProcessImplColdOwnerFlight {
            resident_persistent_term,
            next_resident_persistent_term_generation,
            resident_port_source,
            parked_port_request,
            completed_return,
            parked_resident_ets_folds,
            pending_load_binary_purge,
            callable_purge_token,
            on_load_coordinator,
            pending_callable_admission,
            pending_callable_admission_root,
            pending_dynamic_apply_outer,
            pending_dynamic_apply_ready_result,
            pending_module_activation_retry,
            resident_select_val,
            next_resident_select_val_generation,
            resident_nif_init,
            resident_rustler_call,
            next_resident_nif_init_generation,
            resident_put_record,
            next_resident_put_record_generation,
            resident_module_info,
            resident_introspect_source,
            next_resident_module_info_generation,
            pending_on_load_trace_retirement,
            parked_direct_process_bif_trap,
            pending_process_bif_completion,
            pending_resident_exception_materialization,
            next_resident_exception_generation,
            pending_resident_exception_unwind,
            next_resident_exception_unwind_generation,
        } = source;
        crate::ProcessImplCold {
            resident_persistent_term: <Option<ResidentPersistentTermHolder> as crate::resident_owner_transfer::Custody>::restore(resident_persistent_term, resident_persistent_term_storage),
            next_resident_persistent_term_generation,
            resident_port_source: <Option<ResidentPortSourceOwner> as crate::resident_owner_transfer::Custody>::restore(resident_port_source, resident_port_source_storage),
            parked_port_request: <Option<ParkedPortRequestOwner> as crate::resident_owner_transfer::Custody>::restore(parked_port_request, parked_port_request_storage),
            completed_return: <Option<ResidentCompletedReturnOwner> as crate::resident_owner_transfer::Custody>::restore(completed_return, completed_return_storage),
            parked_resident_ets_folds: <crate::resident_owner_transfer::ColdVec<ResidentEtsOwner> as crate::resident_owner_transfer::Custody>::restore(parked_resident_ets_folds, parked_resident_ets_folds_storage),
            pending_load_binary_purge,
            callable_purge_token,
            on_load_coordinator,
            pending_callable_admission,
            pending_callable_admission_root,
            pending_dynamic_apply_outer,
            pending_dynamic_apply_ready_result,
            pending_module_activation_retry,
            resident_select_val,
            next_resident_select_val_generation,
            resident_nif_init: <Option<ResidentNifInitHolder> as crate::resident_owner_transfer::Custody>::restore(resident_nif_init, resident_nif_init_storage),
            resident_rustler_call: <Option<ResidentRustlerCallHolder> as crate::resident_owner_transfer::Custody>::restore(resident_rustler_call, resident_rustler_call_storage),
            next_resident_nif_init_generation,
            resident_put_record,
            next_resident_put_record_generation,
            resident_module_info,
            resident_introspect_source,
            next_resident_module_info_generation,
            pending_on_load_trace_retirement,
            parked_direct_process_bif_trap: <Option<ParkedResidentProcessBifTrap> as crate::resident_owner_transfer::Custody>::restore(parked_direct_process_bif_trap, parked_direct_process_bif_trap_storage),
            pending_process_bif_completion: <Option<ResidentProcessBifCompletionOwner> as crate::resident_owner_transfer::Custody>::restore(pending_process_bif_completion, pending_process_bif_completion_storage),
            pending_resident_exception_materialization,
            next_resident_exception_generation,
            pending_resident_exception_unwind,
            next_resident_exception_unwind_generation,
        }
    }
}

impl crate::resident_owner_transfer::Custody for crate::ProcessImplColdSlot {
    type Flight = Option<Box<[ProcessImplColdOwnerFlight; 1]>>;
    type Forward =
        <Option<Box<[crate::ProcessImplCold; 1]>> as crate::resident_owner_transfer::Custody>::Forward;
    type Inverse =
        <Option<Box<[crate::ProcessImplCold; 1]>> as crate::resident_owner_transfer::Custody>::Inverse;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Option<Box<[crate::ProcessImplCold; 1]>> as crate::resident_owner_transfer::Custody>::prepare(
            &self.0, scope, lease,
        )
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<Box<[crate::ProcessImplCold; 1]>> as crate::resident_owner_transfer::Custody>::prepare_restore(
            source, scope, lease,
        )
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<Box<[crate::ProcessImplCold; 1]>> as crate::resident_owner_transfer::Custody>::validate_restore(
            source, scope, lease,
        )
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        <Option<Box<[crate::ProcessImplCold; 1]>> as crate::resident_owner_transfer::Custody>::withdraw(
            self.0, storage,
        )
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        crate::ProcessImplColdSlot(
            <Option<Box<[crate::ProcessImplCold; 1]>> as crate::resident_owner_transfer::Custody>::restore(
                source, storage,
            ),
        )
    }
}

pub(crate) struct ProcessImplOwnerFlight {
    x_regs: Vec<ProcessWord>,
    y_stack: Vec<ProcessWord>,
    nil_word: ExecutionWord,
    native_local_call: selected_native_entry::NativeLocalCallControl,
    y_top: usize,
    stack_words: usize,
    call_stack: Vec<ReturnFrame>,
    fcalls: i32,
    virtual_reduction_adjustment: i64,
    resident_detach_yield: bool,
    debugger_x_context: Option<SavedDebuggerXContext>,
    paid_call_source: Option<PaidCallSource>,
    admitted_beam_call_entry: Option<AdmittedBeamCallEntry>,
    ip: usize,
    pid: Pid,
    exception: Option<ResidentException>,
    catch_stack: Vec<dreamvm_error::CatchFrame>,
    module_catch_stack: Vec<ExecutionModuleCatchContinuation>,
    module: Option<Arc<ActivatedExecutionModule>>,
    bif_table: Option<Arc<dreamvm_bif_erlang::BifTable>>,
    module_table: Option<Arc<ModuleDispatchTable>>,
    code_load_epoch: Option<Arc<CodeLoadEpoch>>,
    pdict: dreamvm_term::ResidentProcessDictionary,
    cold: crate::resident_owner_transfer::Flight<crate::ProcessImplColdSlot>,
    resident_lexical_semantic:
        crate::resident_owner_transfer::Flight<ResidentLexicalSemanticHolder>,
    resident_ets: crate::resident_owner_transfer::Flight<ResidentEtsOwner>,
    ets_super_user: bool,
    next_resident_ets_generation: core::num::NonZeroU64,
    dispatch_module: Option<ExecutionModuleOwner>,
    pending_dynamic_apply_replay: bool,
    fr_regs: Vec<f64>,
    failed_autoload: Option<AtomIndex>,
    pending_release_install_check: bool,
    terminate_on_resume: bool,
    yielding_bif: crate::resident_owner_transfer::Flight<Option<ResidentYieldingBif>>,
    next_yielding_bif_generation: Option<core::num::NonZeroU64>,
    resident_operand: Option<ResidentOperandOwner>,
    resident_receive_candidate: Option<ResidentReceiveCandidateHolder>,
    next_resident_operand_generation: Option<core::num::NonZeroU64>,
    resident_get_map_elements:
        crate::resident_owner_transfer::Flight<Option<ResidentGetMapElementsOwner>>,
    next_get_map_elements_generation: Option<core::num::NonZeroU64>,
    resident_map_update: crate::resident_owner_transfer::Flight<Option<ResidentMapUpdateOwner>>,
    next_map_update_generation: Option<core::num::NonZeroU64>,
    resident_code_mutation_retirement:
        crate::resident_owner_transfer::Flight<Option<ResidentCodeMutationRetirementOwner>>,
    resident_writable_construction: Option<ResidentWritableConstructionHolder>,
    next_writable_construction_generation: Option<core::num::NonZeroU64>,
    selected_trace_pattern_compile:
        crate::resident_owner_transfer::Flight<Option<SelectedTracePatternCompileOwner>>,
    pending_ets_clear_retirement:
        crate::resident_owner_transfer::Flight<Option<ResidentEtsClearRetirementOwner>>,
    selected_call_trace:
        crate::resident_owner_transfer::Flight<Option<SelectedCallTraceEvaluationOwner>>,
    selected_match_spec_test:
        crate::resident_owner_transfer::Flight<Option<SelectedMatchSpecOwner>>,
    next_selected_match_spec_generation: Option<core::num::NonZeroU64>,
    selected_completed_call_trace_entry: Option<SelectedCompletedCallTraceEntry>,
    selected_send: crate::resident_owner_transfer::Flight<Option<SelectedSendState>>,
    next_selected_trace_pattern_generation: Option<core::num::NonZeroU64>,
    next_selected_call_trace_generation: Option<core::num::NonZeroU64>,
    next_selected_send_generation: Option<core::num::NonZeroU64>,
    resident_stateless_bif:
        crate::resident_owner_transfer::Flight<Option<ResidentStatelessBifOwner>>,
    stateless_vacant: crate::resident_owner_transfer::Flight<Option<StatelessVacantStorage>>,
    next_resident_stateless_bif_generation: Option<core::num::NonZeroU64>,
    caught_exception_pending: bool,
    yielding_bif_dst: Register,
    yielding_bif_fail: Label,
    direct_tail_return_after_yielding: bool,
    direct_tail_return_pending: bool,
    resume_via_sentinel_return: bool,
    hibernate_park: Option<HibernateParkKind>,
    caught_stacktrace: ProcessWord,
    caught_catch_value: Option<ProcessWord>,
    caught_class: dreamvm_error::Class,
    trace_flags: u32,
    save_calls_depth: Option<usize>,
    saved_call_refresh_pending: bool,
    gc_live_hint: Option<u16>,
    saved_otp_argument_registers: Option<SavedOtpArgumentRegisters>,
}

impl crate::resident_owner_transfer::Custody for ProcessImpl {
    type Flight = ProcessImplOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<crate::ProcessImplColdSlot>,
        crate::resident_owner_transfer::Forward<ResidentLexicalSemanticHolder>,
        crate::resident_owner_transfer::Forward<ResidentEtsOwner>,
        crate::resident_owner_transfer::Forward<Option<ResidentYieldingBif>>,
        crate::resident_owner_transfer::Forward<Option<ResidentGetMapElementsOwner>>,
        crate::resident_owner_transfer::Forward<Option<ResidentMapUpdateOwner>>,
        crate::resident_owner_transfer::Forward<Option<ResidentCodeMutationRetirementOwner>>,
        crate::resident_owner_transfer::Forward<Option<SelectedTracePatternCompileOwner>>,
        crate::resident_owner_transfer::Forward<Option<ResidentEtsClearRetirementOwner>>,
        crate::resident_owner_transfer::Forward<Option<SelectedCallTraceEvaluationOwner>>,
        crate::resident_owner_transfer::Forward<Option<SelectedMatchSpecOwner>>,
        crate::resident_owner_transfer::Forward<Option<SelectedSendState>>,
        crate::resident_owner_transfer::Forward<Option<ResidentStatelessBifOwner>>,
        crate::resident_owner_transfer::Forward<Option<StatelessVacantStorage>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<crate::ProcessImplColdSlot>,
        crate::resident_owner_transfer::Inverse<ResidentLexicalSemanticHolder>,
        crate::resident_owner_transfer::Inverse<ResidentEtsOwner>,
        crate::resident_owner_transfer::Inverse<Option<ResidentYieldingBif>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentGetMapElementsOwner>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentMapUpdateOwner>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentCodeMutationRetirementOwner>>,
        crate::resident_owner_transfer::Inverse<Option<SelectedTracePatternCompileOwner>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentEtsClearRetirementOwner>>,
        crate::resident_owner_transfer::Inverse<Option<SelectedCallTraceEvaluationOwner>>,
        crate::resident_owner_transfer::Inverse<Option<SelectedMatchSpecOwner>>,
        crate::resident_owner_transfer::Inverse<Option<SelectedSendState>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentStatelessBifOwner>>,
        crate::resident_owner_transfer::Inverse<Option<StatelessVacantStorage>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (cold_forward, cold_inverse) =
            <crate::ProcessImplColdSlot as crate::resident_owner_transfer::Custody>::prepare(
                &self.cold, scope, lease,
            )?;
        let (resident_lexical_semantic_forward, resident_lexical_semantic_inverse) =
            <ResidentLexicalSemanticHolder as crate::resident_owner_transfer::Custody>::prepare(
                &self.resident_lexical_semantic,
                scope,
                lease,
            )?;
        let (resident_ets_forward, resident_ets_inverse) =
            <ResidentEtsOwner as crate::resident_owner_transfer::Custody>::prepare(
                &self.resident_ets,
                scope,
                lease,
            )?;
        let (yielding_bif_forward, yielding_bif_inverse) =
            <Option<ResidentYieldingBif> as crate::resident_owner_transfer::Custody>::prepare(
                &self.yielding_bif,
                scope,
                lease,
            )?;
        let (resident_get_map_elements_forward, resident_get_map_elements_inverse) = <Option<ResidentGetMapElementsOwner> as crate::resident_owner_transfer::Custody>::prepare(&self.resident_get_map_elements, scope, lease)?;
        let (resident_map_update_forward, resident_map_update_inverse) =
            <Option<ResidentMapUpdateOwner> as crate::resident_owner_transfer::Custody>::prepare(
                &self.resident_map_update,
                scope,
                lease,
            )?;
        let (resident_code_mutation_retirement_forward, resident_code_mutation_retirement_inverse) = <Option<ResidentCodeMutationRetirementOwner> as crate::resident_owner_transfer::Custody>::prepare(self.gates.resident_code_mutation_retirement(), scope, lease)?;
        let (selected_trace_pattern_compile_forward, selected_trace_pattern_compile_inverse) = <Option<SelectedTracePatternCompileOwner> as crate::resident_owner_transfer::Custody>::prepare(&self.selected_trace_pattern_compile, scope, lease)?;
        let (pending_ets_clear_retirement_forward, pending_ets_clear_retirement_inverse) = <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::prepare(&self.pending_ets_clear_retirement, scope, lease)?;
        let (selected_call_trace_forward, selected_call_trace_inverse) = <Option<SelectedCallTraceEvaluationOwner> as crate::resident_owner_transfer::Custody>::prepare(&self.selected_call_trace, scope, lease)?;
        let (selected_match_spec_test_forward, selected_match_spec_test_inverse) =
            <Option<SelectedMatchSpecOwner> as crate::resident_owner_transfer::Custody>::prepare(
                &self.selected_match_spec_test,
                scope,
                lease,
            )?;
        let (selected_send_forward, selected_send_inverse) =
            <Option<SelectedSendState> as crate::resident_owner_transfer::Custody>::prepare(
                &self.selected_send,
                scope,
                lease,
            )?;
        let (resident_stateless_bif_forward, resident_stateless_bif_inverse) = <Option<ResidentStatelessBifOwner> as crate::resident_owner_transfer::Custody>::prepare(self.gates.resident_stateless_bif(), scope, lease)?;
        let (stateless_vacant_forward, stateless_vacant_inverse) =
            <Option<StatelessVacantStorage> as crate::resident_owner_transfer::Custody>::prepare(
                &self.stateless_vacant,
                scope,
                lease,
            )?;
        Ok((
            (
                cold_forward,
                resident_lexical_semantic_forward,
                resident_ets_forward,
                yielding_bif_forward,
                resident_get_map_elements_forward,
                resident_map_update_forward,
                resident_code_mutation_retirement_forward,
                selected_trace_pattern_compile_forward,
                pending_ets_clear_retirement_forward,
                selected_call_trace_forward,
                selected_match_spec_test_forward,
                selected_send_forward,
                resident_stateless_bif_forward,
                stateless_vacant_forward,
            ),
            (
                cold_inverse,
                resident_lexical_semantic_inverse,
                resident_ets_inverse,
                yielding_bif_inverse,
                resident_get_map_elements_inverse,
                resident_map_update_inverse,
                resident_code_mutation_retirement_inverse,
                selected_trace_pattern_compile_inverse,
                pending_ets_clear_retirement_inverse,
                selected_call_trace_inverse,
                selected_match_spec_test_inverse,
                selected_send_inverse,
                resident_stateless_bif_inverse,
                stateless_vacant_inverse,
            ),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let cold_storage =
            <crate::ProcessImplColdSlot as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.cold,
                scope,
                lease,
            )?;
        let resident_lexical_semantic_storage = <ResidentLexicalSemanticHolder as crate::resident_owner_transfer::Custody>::prepare_restore(&source.resident_lexical_semantic, scope, lease)?;
        let resident_ets_storage =
            <ResidentEtsOwner as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.resident_ets,
                scope,
                lease,
            )?;
        let yielding_bif_storage = <Option<ResidentYieldingBif> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.yielding_bif, scope, lease)?;
        let resident_get_map_elements_storage = <Option<ResidentGetMapElementsOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.resident_get_map_elements, scope, lease)?;
        let resident_map_update_storage = <Option<ResidentMapUpdateOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.resident_map_update, scope, lease)?;
        let resident_code_mutation_retirement_storage = <Option<
            ResidentCodeMutationRetirementOwner,
        > as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.resident_code_mutation_retirement,
            scope,
            lease,
        )?;
        let selected_trace_pattern_compile_storage = <Option<SelectedTracePatternCompileOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.selected_trace_pattern_compile, scope, lease)?;
        let pending_ets_clear_retirement_storage = <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.pending_ets_clear_retirement, scope, lease)?;
        let selected_call_trace_storage = <Option<SelectedCallTraceEvaluationOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.selected_call_trace, scope, lease)?;
        let selected_match_spec_test_storage = <Option<SelectedMatchSpecOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.selected_match_spec_test, scope, lease)?;
        let selected_send_storage = <Option<SelectedSendState> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.selected_send, scope, lease)?;
        let resident_stateless_bif_storage = <Option<ResidentStatelessBifOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.resident_stateless_bif, scope, lease)?;
        let stateless_vacant_storage = <Option<StatelessVacantStorage> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.stateless_vacant, scope, lease)?;
        Ok((
            cold_storage,
            resident_lexical_semantic_storage,
            resident_ets_storage,
            yielding_bif_storage,
            resident_get_map_elements_storage,
            resident_map_update_storage,
            resident_code_mutation_retirement_storage,
            selected_trace_pattern_compile_storage,
            pending_ets_clear_retirement_storage,
            selected_call_trace_storage,
            selected_match_spec_test_storage,
            selected_send_storage,
            resident_stateless_bif_storage,
            stateless_vacant_storage,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <crate::ProcessImplColdSlot as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.cold,
            scope,
            lease,
        )?;
        <ResidentLexicalSemanticHolder as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_lexical_semantic, scope, lease)?;
        <ResidentEtsOwner as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.resident_ets,
            scope,
            lease,
        )?;
        <Option<ResidentYieldingBif> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.yielding_bif,
            scope,
            lease,
        )?;
        <Option<ResidentGetMapElementsOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_get_map_elements, scope, lease)?;
        <Option<ResidentMapUpdateOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_map_update, scope, lease)?;
        <Option<ResidentCodeMutationRetirementOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_code_mutation_retirement, scope, lease)?;
        <Option<SelectedTracePatternCompileOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.selected_trace_pattern_compile, scope, lease)?;
        <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.pending_ets_clear_retirement, scope, lease)?;
        <Option<SelectedCallTraceEvaluationOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.selected_call_trace, scope, lease)?;
        <Option<SelectedMatchSpecOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.selected_match_spec_test, scope, lease)?;
        <Option<SelectedSendState> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.selected_send,
            scope,
            lease,
        )?;
        <Option<ResidentStatelessBifOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.resident_stateless_bif, scope, lease)?;
        <Option<StatelessVacantStorage> as crate::resident_owner_transfer::Custody>::validate_restore(&source.stateless_vacant, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (
            cold_storage,
            resident_lexical_semantic_storage,
            resident_ets_storage,
            yielding_bif_storage,
            resident_get_map_elements_storage,
            resident_map_update_storage,
            resident_code_mutation_retirement_storage,
            selected_trace_pattern_compile_storage,
            pending_ets_clear_retirement_storage,
            selected_call_trace_storage,
            selected_match_spec_test_storage,
            selected_send_storage,
            resident_stateless_bif_storage,
            stateless_vacant_storage,
        ) = storage;
        let ProcessImpl {
            x_regs,
            y_stack,
            nil_word,
            native_local_call,
            y_top,
            stack_words,
            call_stack,
            fcalls,
            virtual_reduction_adjustment,
            resident_detach_yield,
            gates,
            ip,
            pid,
            exception,
            catch_stack,
            module_catch_stack,
            module,
            bif_table,
            module_table,
            code_load_epoch,
            pdict,
            cold,
            resident_lexical_semantic,
            resident_ets,
            ets_super_user,
            next_resident_ets_generation,
            dispatch_module,
            pending_dynamic_apply_replay,
            fr_regs,
            failed_autoload,
            pending_release_install_check,
            terminate_on_resume,
            yielding_bif,
            next_yielding_bif_generation,
            resident_operand,
            resident_receive_candidate,
            next_resident_operand_generation,
            resident_get_map_elements,
            next_get_map_elements_generation,
            resident_map_update,
            next_map_update_generation,
            resident_writable_construction,
            next_writable_construction_generation,
            selected_trace_pattern_compile,
            pending_ets_clear_retirement,
            selected_call_trace,
            selected_match_spec_test,
            next_selected_match_spec_generation,
            selected_send,
            next_selected_trace_pattern_generation,
            next_selected_call_trace_generation,
            next_selected_send_generation,
            stateless_vacant,
            next_resident_stateless_bif_generation,
            caught_exception_pending,
            yielding_bif_dst,
            yielding_bif_fail,
            direct_tail_return_after_yielding,
            direct_tail_return_pending,
            resume_via_sentinel_return,
            hibernate_park,
            caught_stacktrace,
            caught_catch_value,
            caught_class,
            trace_flags,
            save_calls_depth,
            gc_live_hint,
            saved_otp_argument_registers,
        } = self;
        let DispatchGateParts {
            debugger_x_context,
            paid_call_source,
            admitted_beam_call_entry,
            resident_code_mutation_retirement,
            selected_completed_call_trace_entry,
            resident_stateless_bif,
            saved_call_refresh_pending,
        } = gates.into_parts();
        ProcessImplOwnerFlight {
            x_regs,
            y_stack,
            nil_word,
            native_local_call,
            y_top,
            stack_words,
            call_stack,
            fcalls,
            virtual_reduction_adjustment,
            resident_detach_yield,
            debugger_x_context,
            paid_call_source,
            admitted_beam_call_entry,
            ip,
            pid,
            exception,
            catch_stack,
            module_catch_stack,
            module,
            bif_table,
            module_table,
            code_load_epoch,
            pdict,
            cold: <crate::ProcessImplColdSlot as crate::resident_owner_transfer::Custody>::withdraw(
                cold,
                cold_storage,
            ),
            resident_lexical_semantic:
                <ResidentLexicalSemanticHolder as crate::resident_owner_transfer::Custody>::withdraw(
                    resident_lexical_semantic,
                    resident_lexical_semantic_storage,
                ),
            resident_ets: <ResidentEtsOwner as crate::resident_owner_transfer::Custody>::withdraw(
                resident_ets,
                resident_ets_storage,
            ),
            ets_super_user,
            next_resident_ets_generation,
            dispatch_module,
            pending_dynamic_apply_replay,
            fr_regs,
            failed_autoload,
            pending_release_install_check,
            terminate_on_resume,
            yielding_bif:
                <Option<ResidentYieldingBif> as crate::resident_owner_transfer::Custody>::withdraw(
                    yielding_bif,
                    yielding_bif_storage,
                ),
            next_yielding_bif_generation,
            resident_operand,
            resident_receive_candidate,
            next_resident_operand_generation,
            resident_get_map_elements: <Option<ResidentGetMapElementsOwner> as crate::resident_owner_transfer::Custody>::withdraw(resident_get_map_elements, resident_get_map_elements_storage),
            next_get_map_elements_generation,
            resident_map_update: <Option<ResidentMapUpdateOwner> as crate::resident_owner_transfer::Custody>::withdraw(resident_map_update, resident_map_update_storage),
            next_map_update_generation,
            resident_code_mutation_retirement: <Option<ResidentCodeMutationRetirementOwner> as crate::resident_owner_transfer::Custody>::withdraw(resident_code_mutation_retirement, resident_code_mutation_retirement_storage),
            resident_writable_construction,
            next_writable_construction_generation,
            selected_trace_pattern_compile: <Option<SelectedTracePatternCompileOwner> as crate::resident_owner_transfer::Custody>::withdraw(selected_trace_pattern_compile, selected_trace_pattern_compile_storage),
            pending_ets_clear_retirement: <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::withdraw(pending_ets_clear_retirement, pending_ets_clear_retirement_storage),
            selected_call_trace: <Option<SelectedCallTraceEvaluationOwner> as crate::resident_owner_transfer::Custody>::withdraw(selected_call_trace, selected_call_trace_storage),
            selected_match_spec_test: <Option<SelectedMatchSpecOwner> as crate::resident_owner_transfer::Custody>::withdraw(selected_match_spec_test, selected_match_spec_test_storage),
            next_selected_match_spec_generation,
            selected_completed_call_trace_entry,
            selected_send:
                <Option<SelectedSendState> as crate::resident_owner_transfer::Custody>::withdraw(
                    selected_send,
                    selected_send_storage,
                ),
            next_selected_trace_pattern_generation,
            next_selected_call_trace_generation,
            next_selected_send_generation,
            resident_stateless_bif: <Option<ResidentStatelessBifOwner> as crate::resident_owner_transfer::Custody>::withdraw(resident_stateless_bif, resident_stateless_bif_storage),
            stateless_vacant:
                <Option<StatelessVacantStorage> as crate::resident_owner_transfer::Custody>::withdraw(
                    stateless_vacant,
                    stateless_vacant_storage,
                ),
            next_resident_stateless_bif_generation,
            caught_exception_pending,
            yielding_bif_dst,
            yielding_bif_fail,
            direct_tail_return_after_yielding,
            direct_tail_return_pending,
            resume_via_sentinel_return,
            hibernate_park,
            caught_stacktrace,
            caught_catch_value,
            caught_class,
            trace_flags,
            save_calls_depth,
            saved_call_refresh_pending,
            gc_live_hint,
            saved_otp_argument_registers,
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (
            cold_storage,
            resident_lexical_semantic_storage,
            resident_ets_storage,
            yielding_bif_storage,
            resident_get_map_elements_storage,
            resident_map_update_storage,
            resident_code_mutation_retirement_storage,
            selected_trace_pattern_compile_storage,
            pending_ets_clear_retirement_storage,
            selected_call_trace_storage,
            selected_match_spec_test_storage,
            selected_send_storage,
            resident_stateless_bif_storage,
            stateless_vacant_storage,
        ) = storage;
        let ProcessImplOwnerFlight {
            x_regs,
            y_stack,
            nil_word,
            native_local_call,
            y_top,
            stack_words,
            call_stack,
            fcalls,
            virtual_reduction_adjustment,
            resident_detach_yield,
            debugger_x_context,
            paid_call_source,
            admitted_beam_call_entry,
            ip,
            pid,
            exception,
            catch_stack,
            module_catch_stack,
            module,
            bif_table,
            module_table,
            code_load_epoch,
            pdict,
            cold,
            resident_lexical_semantic,
            resident_ets,
            ets_super_user,
            next_resident_ets_generation,
            dispatch_module,
            pending_dynamic_apply_replay,
            fr_regs,
            failed_autoload,
            pending_release_install_check,
            terminate_on_resume,
            yielding_bif,
            next_yielding_bif_generation,
            resident_operand,
            resident_receive_candidate,
            next_resident_operand_generation,
            resident_get_map_elements,
            next_get_map_elements_generation,
            resident_map_update,
            next_map_update_generation,
            resident_code_mutation_retirement,
            resident_writable_construction,
            next_writable_construction_generation,
            selected_trace_pattern_compile,
            pending_ets_clear_retirement,
            selected_call_trace,
            selected_match_spec_test,
            next_selected_match_spec_generation,
            selected_completed_call_trace_entry,
            selected_send,
            next_selected_trace_pattern_generation,
            next_selected_call_trace_generation,
            next_selected_send_generation,
            resident_stateless_bif,
            stateless_vacant,
            next_resident_stateless_bif_generation,
            caught_exception_pending,
            yielding_bif_dst,
            yielding_bif_fail,
            direct_tail_return_after_yielding,
            direct_tail_return_pending,
            resume_via_sentinel_return,
            hibernate_park,
            caught_stacktrace,
            caught_catch_value,
            caught_class,
            trace_flags,
            save_calls_depth,
            saved_call_refresh_pending,
            gc_live_hint,
            saved_otp_argument_registers,
        } = source;
        ProcessImpl {
            x_regs,
            y_stack,
            nil_word,
            native_local_call,
            y_top,
            stack_words,
            call_stack,
            fcalls,
            virtual_reduction_adjustment,
            resident_detach_yield,
            gates: DispatchGates::from_parts(DispatchGateParts {
                debugger_x_context,
                paid_call_source,
                admitted_beam_call_entry,
                resident_code_mutation_retirement: <Option<ResidentCodeMutationRetirementOwner> as crate::resident_owner_transfer::Custody>::restore(resident_code_mutation_retirement, resident_code_mutation_retirement_storage),
                selected_completed_call_trace_entry,
                resident_stateless_bif: <Option<ResidentStatelessBifOwner> as crate::resident_owner_transfer::Custody>::restore(resident_stateless_bif, resident_stateless_bif_storage),
                saved_call_refresh_pending,
            }),
            ip,
            pid,
            exception,
            catch_stack,
            module_catch_stack,
            module,
            bif_table,
            module_table,
            code_load_epoch,
            pdict,
            cold: <crate::ProcessImplColdSlot as crate::resident_owner_transfer::Custody>::restore(
                cold,
                cold_storage,
            ),
            resident_lexical_semantic:
                <ResidentLexicalSemanticHolder as crate::resident_owner_transfer::Custody>::restore(
                    resident_lexical_semantic,
                    resident_lexical_semantic_storage,
                ),
            resident_ets: <ResidentEtsOwner as crate::resident_owner_transfer::Custody>::restore(
                resident_ets,
                resident_ets_storage,
            ),
            ets_super_user,
            next_resident_ets_generation,
            dispatch_module,
            pending_dynamic_apply_replay,
            fr_regs,
            failed_autoload,
            pending_release_install_check,
            terminate_on_resume,
            yielding_bif:
                <Option<ResidentYieldingBif> as crate::resident_owner_transfer::Custody>::restore(
                    yielding_bif,
                    yielding_bif_storage,
                ),
            next_yielding_bif_generation,
            resident_operand,
            resident_receive_candidate,
            next_resident_operand_generation,
            resident_get_map_elements: <Option<ResidentGetMapElementsOwner> as crate::resident_owner_transfer::Custody>::restore(resident_get_map_elements, resident_get_map_elements_storage),
            next_get_map_elements_generation,
            resident_map_update: <Option<ResidentMapUpdateOwner> as crate::resident_owner_transfer::Custody>::restore(resident_map_update, resident_map_update_storage),
            next_map_update_generation,
            resident_writable_construction,
            next_writable_construction_generation,
            selected_trace_pattern_compile: <Option<SelectedTracePatternCompileOwner> as crate::resident_owner_transfer::Custody>::restore(selected_trace_pattern_compile, selected_trace_pattern_compile_storage),
            pending_ets_clear_retirement: <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::restore(pending_ets_clear_retirement, pending_ets_clear_retirement_storage),
            selected_call_trace: <Option<SelectedCallTraceEvaluationOwner> as crate::resident_owner_transfer::Custody>::restore(selected_call_trace, selected_call_trace_storage),
            selected_match_spec_test: <Option<SelectedMatchSpecOwner> as crate::resident_owner_transfer::Custody>::restore(selected_match_spec_test, selected_match_spec_test_storage),
            next_selected_match_spec_generation,
            selected_send:
                <Option<SelectedSendState> as crate::resident_owner_transfer::Custody>::restore(
                    selected_send,
                    selected_send_storage,
                ),
            next_selected_trace_pattern_generation,
            next_selected_call_trace_generation,
            next_selected_send_generation,
            stateless_vacant:
                <Option<StatelessVacantStorage> as crate::resident_owner_transfer::Custody>::restore(
                    stateless_vacant,
                    stateless_vacant_storage,
                ),
            next_resident_stateless_bif_generation,
            caught_exception_pending,
            yielding_bif_dst,
            yielding_bif_fail,
            direct_tail_return_after_yielding,
            direct_tail_return_pending,
            resume_via_sentinel_return,
            hibernate_park,
            caught_stacktrace,
            caught_catch_value,
            caught_class,
            trace_flags,
            save_calls_depth,
            gc_live_hint,
            saved_otp_argument_registers,
        }
    }
}

pub(crate) struct ResidentCompletedReturnHolderOwnerFlight {
    root: ProcessWord,
    detach: crate::resident_owner_transfer::Flight<
        Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    >,
    source: Option<dreamvm_term::OwnedTerm>,
}

impl crate::resident_owner_transfer::Custody for ResidentCompletedReturnHolder {
    type Flight = ResidentCompletedReturnHolderOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<
            Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
        >,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<
            Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
        >,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (detach_forward, detach_inverse) = <Option<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.detach, scope, lease
        )?;
        Ok(((detach_forward,), (detach_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let detach_storage = <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.detach, scope, lease)?;
        Ok((detach_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::validate_restore(&source.detach, scope, lease)?;
        Ok(())
    }

    fn withdraw(mut self, storage: Self::Forward) -> Self::Flight {
        let (detach_storage,) = storage;
        let root = self.root;
        let detach = self.detach.take();
        let source = self.source.take();
        ResidentCompletedReturnHolderOwnerFlight { root, detach: <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::withdraw(detach, detach_storage), source }
    }

    fn restore(mut source: Self::Flight, storage: Self::Inverse) -> Self {
        let (detach_storage,) = storage;
        let root = source.root;
        let detach = source.detach.take();
        let source = source.source.take();
        ResidentCompletedReturnHolder { root, detach: <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::restore(detach, detach_storage), source }
    }
}

impl Drop for ResidentCompletedReturnHolderOwnerFlight {
    fn drop(&mut self) {
        contain_inline_owned_drop(self.source.take());
        contain_inline_owned_drop(self.detach.take());
    }
}

pub(crate) struct ResidentEtsClearRetirementRecordOwnerFlight {
    state: crate::resident_owner_transfer::Flight<ResidentEtsClearRetirementState>,
    pid: Pid,
    registry: std::sync::Weak<ResidentEtsRegistry>,
    generation: core::num::NonZeroU64,
    resume_ip: usize,
}

impl crate::resident_owner_transfer::Custody
    for crate::resident::ets::ResidentEtsClearRetirementRecord
{
    type Flight = ResidentEtsClearRetirementRecordOwnerFlight;
    type Forward = crate::resident_owner_transfer::Forward<ResidentEtsClearRetirementState>;
    type Inverse = crate::resident_owner_transfer::Inverse<ResidentEtsClearRetirementState>;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <ResidentEtsClearRetirementState as crate::resident_owner_transfer::Custody>::prepare(
            &self.state,
            scope,
            lease,
        )
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentEtsClearRetirementState as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.state,
            scope,
            lease,
        )
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentEtsClearRetirementState as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.state,
            scope,
            lease,
        )
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let crate::resident::ets::ResidentEtsClearRetirementRecord {
            state,
            pid,
            registry,
            generation,
            resume_ip,
        } = self;
        ResidentEtsClearRetirementRecordOwnerFlight {
            state:
                <ResidentEtsClearRetirementState as crate::resident_owner_transfer::Custody>::withdraw(
                    state, storage,
                ),
            pid,
            registry,
            generation,
            resume_ip,
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let ResidentEtsClearRetirementRecordOwnerFlight {
            state,
            pid,
            registry,
            generation,
            resume_ip,
        } = source;
        crate::resident::ets::ResidentEtsClearRetirementRecord {
            state:
                <ResidentEtsClearRetirementState as crate::resident_owner_transfer::Custody>::restore(
                    state, storage,
                ),
            pid,
            registry,
            generation,
            resume_ip,
        }
    }
}

impl crate::resident_owner_transfer::Custody for ResidentEtsClearRetirementOwner {
    type Flight = crate::resident_owner_transfer::Flight<
        Box<[crate::resident::ets::ResidentEtsClearRetirementRecord; 1]>,
    >;
    type Forward = crate::resident_owner_transfer::Forward<
        Box<[crate::resident::ets::ResidentEtsClearRetirementRecord; 1]>,
    >;
    type Inverse = crate::resident_owner_transfer::Inverse<
        Box<[crate::resident::ets::ResidentEtsClearRetirementRecord; 1]>,
    >;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Box<[crate::resident::ets::ResidentEtsClearRetirementRecord; 1]> as crate::resident_owner_transfer::Custody>::prepare(&self.0, scope, lease)
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[crate::resident::ets::ResidentEtsClearRetirementRecord; 1]> as crate::resident_owner_transfer::Custody>::prepare_restore(source, scope, lease)
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[crate::resident::ets::ResidentEtsClearRetirementRecord; 1]> as crate::resident_owner_transfer::Custody>::validate_restore(source, scope, lease)
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        <Box<[crate::resident::ets::ResidentEtsClearRetirementRecord; 1]> as crate::resident_owner_transfer::Custody>::withdraw(self.0, storage)
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        Self(<Box<
            [crate::resident::ets::ResidentEtsClearRetirementRecord; 1],
        > as crate::resident_owner_transfer::Custody>::restore(
            source, storage,
        ))
    }
}

pub(crate) struct ResidentEtsClearRetirementStateOwnerFlight {
    cancellation: crate::resident_owner_transfer::Flight<
        Option<Box<[selected_ets_cold_holder::CancellationSources; 1]>>,
    >,
    next: crate::resident_owner_transfer::Flight<Option<Box<[ResidentEtsClearRetirementOwner; 1]>>>,
    pagination: Option<Box<[ResidentEtsPagination; 1]>>,
    receipt: Option<Box<[dreamvm_ets::ResidentEtsPreparedClear; 1]>>,
    displaced: Option<Box<[dreamvm_ets::ResidentEtsClearRetirement; 1]>>,
    point: Option<Box<[ResidentEtsPointRetirement; 1]>>,
    counter_source: crate::resident_owner_transfer::Flight<
        Option<Box<[ResidentEtsCounterSourceRetirement; 1]>>,
    >,
    select_step: Option<Box<[selected_ets_delete::RetiredStep; 1]>>,
    select_publication: Option<Box<[selected_ets_delete::Publication; 1]>>,
    owner_transfer: Option<Box<[dreamvm_ets::ResidentEtsOwnerTransfer; 1]>>,
    transfer_publisher: Option<Arc<dyn dreamvm_ets::ResidentEtsOwnerTransferPublisher>>,
}

const _: () = assert!(core::mem::size_of::<ResidentEtsClearRetirementStateOwnerFlight>() <= 256);

pub(crate) struct ResidentEtsClearRetirementStateOwnerForwardStorage {
    cancellation: crate::resident_owner_transfer::Forward<
        Option<Box<[selected_ets_cold_holder::CancellationSources; 1]>>,
    >,
    next:
        crate::resident_owner_transfer::Forward<Option<Box<[ResidentEtsClearRetirementOwner; 1]>>>,
    counter_source: crate::resident_owner_transfer::Forward<
        Option<Box<[ResidentEtsCounterSourceRetirement; 1]>>,
    >,
}

pub(crate) struct ResidentEtsClearRetirementStateOwnerInverseStorage {
    cancellation: crate::resident_owner_transfer::Inverse<
        Option<Box<[selected_ets_cold_holder::CancellationSources; 1]>>,
    >,
    next:
        crate::resident_owner_transfer::Inverse<Option<Box<[ResidentEtsClearRetirementOwner; 1]>>>,
    counter_source: crate::resident_owner_transfer::Inverse<
        Option<Box<[ResidentEtsCounterSourceRetirement; 1]>>,
    >,
}

impl crate::resident_owner_transfer::Custody for ResidentEtsClearRetirementState {
    type Flight = ResidentEtsClearRetirementStateOwnerFlight;

    type Forward = ResidentEtsClearRetirementStateOwnerForwardStorage;

    type Inverse = ResidentEtsClearRetirementStateOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (cancellation_forward, cancellation_inverse) = <Option<
            Box<[selected_ets_cold_holder::CancellationSources; 1]>,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.cancellation, scope, lease
        )?;
        let (next_forward, next_inverse) = <Option<
            Box<[ResidentEtsClearRetirementOwner; 1]>,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.next, scope, lease
        )?;
        let (counter_source_forward, counter_source_inverse) = <Option<
            Box<[ResidentEtsCounterSourceRetirement; 1]>,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.counter_source,
            scope,
            lease,
        )?;
        Ok((
            ResidentEtsClearRetirementStateOwnerForwardStorage {
                cancellation: cancellation_forward,
                next: next_forward,
                counter_source: counter_source_forward,
            },
            ResidentEtsClearRetirementStateOwnerInverseStorage {
                cancellation: cancellation_inverse,
                next: next_inverse,
                counter_source: counter_source_inverse,
            },
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let cancellation_storage = <Option<
            Box<[selected_ets_cold_holder::CancellationSources; 1]>,
        > as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.cancellation,
            scope,
            lease,
        )?;
        let next_storage = <Option<Box<[ResidentEtsClearRetirementOwner; 1]>> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.next, scope, lease)?;
        let counter_source_storage = <Option<Box<[ResidentEtsCounterSourceRetirement; 1]>> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.counter_source, scope, lease)?;
        Ok(ResidentEtsClearRetirementStateOwnerInverseStorage {
            cancellation: cancellation_storage,
            next: next_storage,
            counter_source: counter_source_storage,
        })
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<Box<[selected_ets_cold_holder::CancellationSources; 1]>> as crate::resident_owner_transfer::Custody>::validate_restore(&source.cancellation, scope, lease)?;
        <Option<Box<[ResidentEtsClearRetirementOwner; 1]>> as crate::resident_owner_transfer::Custody>::validate_restore(&source.next, scope, lease)?;
        <Option<Box<[ResidentEtsCounterSourceRetirement; 1]>> as crate::resident_owner_transfer::Custody>::validate_restore(&source.counter_source, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let ResidentEtsClearRetirementStateOwnerForwardStorage {
            cancellation: cancellation_storage,
            next: next_storage,
            counter_source: counter_source_storage,
        } = storage;
        let ResidentEtsClearRetirementState {
            cancellation,
            next,
            pagination,
            receipt,
            displaced,
            point,
            counter_source,
            select_step,
            select_publication,
            owner_transfer,
            transfer_publisher,
        } = self;
        ResidentEtsClearRetirementStateOwnerFlight {
            cancellation: <Option<Box<[selected_ets_cold_holder::CancellationSources; 1]>> as crate::resident_owner_transfer::Custody>::withdraw(cancellation, cancellation_storage),
            next: <Option<Box<[ResidentEtsClearRetirementOwner; 1]>> as crate::resident_owner_transfer::Custody>::withdraw(next, next_storage),
            pagination,
            receipt,
            displaced,
            point,
            counter_source: <Option<Box<[ResidentEtsCounterSourceRetirement; 1]>> as crate::resident_owner_transfer::Custody>::withdraw(counter_source, counter_source_storage),
            select_step,
            select_publication,
            owner_transfer,
            transfer_publisher,
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let ResidentEtsClearRetirementStateOwnerInverseStorage {
            cancellation: cancellation_storage,
            next: next_storage,
            counter_source: counter_source_storage,
        } = storage;
        let ResidentEtsClearRetirementStateOwnerFlight {
            cancellation,
            next,
            pagination,
            receipt,
            displaced,
            point,
            counter_source,
            select_step,
            select_publication,
            owner_transfer,
            transfer_publisher,
        } = source;
        ResidentEtsClearRetirementState {
            cancellation: <Option<Box<[selected_ets_cold_holder::CancellationSources; 1]>> as crate::resident_owner_transfer::Custody>::restore(cancellation, cancellation_storage),
            next: <Option<Box<[ResidentEtsClearRetirementOwner; 1]>> as crate::resident_owner_transfer::Custody>::restore(next, next_storage),
            pagination,
            receipt,
            displaced,
            point,
            counter_source: <Option<Box<[ResidentEtsCounterSourceRetirement; 1]>> as crate::resident_owner_transfer::Custody>::restore(counter_source, counter_source_storage),
            select_step,
            select_publication,
            owner_transfer,
            transfer_publisher,
        }
    }
}

pub(crate) struct ResidentEtsCounterOwnerFlight {
    element: bool,
    no_resize_element: bool,
    immediate_element_updates: bool,
    element_list: Option<bool>,
    element_complete: bool,
    element_plan:
        crate::resident_owner_transfer::Flight<Option<selected_ets_counter::ElementResultPlan>>,
    operations_root: ProcessWord,
    operations_cursor: Option<ProcessWord>,
    pending_operation: Option<ProcessWord>,
    fields: Vec<ProcessWord>,
    replacement_root: Option<ProcessWord>,
    input: Option<selected_ets_counter::CounterInput>,
    recipe: Option<selected_ets_counter::CounterRecipe>,
    plan: crate::resident_owner_transfer::Flight<Option<selected_ets_counter::CounterResultPlan>>,
    next_field: usize,
    original_integers: Vec<Option<num_bigint::BigInt>>,
    keypos: Option<usize>,
    default_checked: bool,
    phase: ResidentEtsCounterPhase,
    missing: bool,
    prepared_plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    operation_decode: Option<ResidentEtsCounterOperation>,
    field_copy_remaining: Option<usize>,
    preparation_work: usize,
    operation_copy_work: usize,
}

impl crate::resident_owner_transfer::Custody for ResidentEtsCounter {
    type Flight = ResidentEtsCounterOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<selected_ets_counter::ElementResultPlan>>,
        crate::resident_owner_transfer::Forward<Option<selected_ets_counter::CounterResultPlan>>,
        crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<selected_ets_counter::ElementResultPlan>>,
        crate::resident_owner_transfer::Inverse<Option<selected_ets_counter::CounterResultPlan>>,
        crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (element_plan_forward, element_plan_inverse) = <Option<
            selected_ets_counter::ElementResultPlan,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.element_plan, scope, lease
        )?;
        let (plan_forward, plan_inverse) = <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::prepare(&self.plan, scope, lease)?;
        let (prepared_plan_forward, prepared_plan_inverse) =
            <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(
                &self.prepared_plan,
                scope,
                lease,
            )?;
        Ok((
            (element_plan_forward, plan_forward, prepared_plan_forward),
            (element_plan_inverse, plan_inverse, prepared_plan_inverse),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let element_plan_storage = <Option<selected_ets_counter::ElementResultPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.element_plan, scope, lease)?;
        let plan_storage = <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.plan, scope, lease)?;
        let prepared_plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.prepared_plan, scope, lease)?;
        Ok((element_plan_storage, plan_storage, prepared_plan_storage))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<selected_ets_counter::ElementResultPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.element_plan, scope, lease)?;
        <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.plan, scope, lease)?;
        <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.prepared_plan, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (element_plan_storage, plan_storage, prepared_plan_storage) = storage;
        let ResidentEtsCounter {
            element,
            no_resize_element,
            immediate_element_updates,
            element_list,
            element_complete,
            element_plan,
            operations_root,
            operations_cursor,
            pending_operation,
            fields,
            replacement_root,
            input,
            recipe,
            plan,
            next_field,
            original_integers,
            keypos,
            default_checked,
            phase,
            missing,
            prepared_plan,
            operation_decode,
            field_copy_remaining,
            preparation_work,
            operation_copy_work,
        } = self;
        ResidentEtsCounterOwnerFlight { element, no_resize_element, immediate_element_updates, element_list, element_complete, element_plan: <Option<selected_ets_counter::ElementResultPlan> as crate::resident_owner_transfer::Custody>::withdraw(element_plan, element_plan_storage), operations_root, operations_cursor, pending_operation, fields, replacement_root, input, recipe, plan: <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage), next_field, original_integers, keypos, default_checked, phase, missing, prepared_plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(prepared_plan, prepared_plan_storage), operation_decode, field_copy_remaining, preparation_work, operation_copy_work }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (element_plan_storage, plan_storage, prepared_plan_storage) = storage;
        let ResidentEtsCounterOwnerFlight {
            element,
            no_resize_element,
            immediate_element_updates,
            element_list,
            element_complete,
            element_plan,
            operations_root,
            operations_cursor,
            pending_operation,
            fields,
            replacement_root,
            input,
            recipe,
            plan,
            next_field,
            original_integers,
            keypos,
            default_checked,
            phase,
            missing,
            prepared_plan,
            operation_decode,
            field_copy_remaining,
            preparation_work,
            operation_copy_work,
        } = source;
        ResidentEtsCounter { element, no_resize_element, immediate_element_updates, element_list, element_complete, element_plan: <Option<selected_ets_counter::ElementResultPlan> as crate::resident_owner_transfer::Custody>::restore(element_plan, element_plan_storage), operations_root, operations_cursor, pending_operation, fields, replacement_root, input, recipe, plan: <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage), next_field, original_integers, keypos, default_checked, phase, missing, prepared_plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(prepared_plan, prepared_plan_storage), operation_decode, field_copy_remaining, preparation_work, operation_copy_work }
    }
}

pub(crate) struct ResidentEtsCounterSourceRetirementOwnerFlight {
    match_compile: Option<SelectedTraceMatchCompileWorkspace>,
    match_program: Option<Arc<SelectedTraceMatchProgram>>,
    match_candidate: Option<dreamvm_term::OwnedTerm>,
    match_retirement: Option<dreamvm_term::OwnedTerm>,
    element_plan:
        crate::resident_owner_transfer::Flight<Option<selected_ets_counter::ElementResultPlan>>,
    stage: crate::resident_owner_transfer::Flight<Option<ResidentEtsStage>>,
    input: Option<selected_ets_counter::CounterInput>,
    recipe: Option<selected_ets_counter::CounterRecipe>,
    plan: crate::resident_owner_transfer::Flight<Option<selected_ets_counter::CounterResultPlan>>,
    prepared_plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    decoded_values: Option<[Option<num_bigint::BigInt>; 3]>,
    original_integers: Option<Vec<Option<num_bigint::BigInt>>>,
}

impl crate::resident_owner_transfer::Custody for ResidentEtsCounterSourceRetirement {
    type Flight = ResidentEtsCounterSourceRetirementOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<selected_ets_counter::ElementResultPlan>>,
        crate::resident_owner_transfer::Forward<Option<ResidentEtsStage>>,
        crate::resident_owner_transfer::Forward<Option<selected_ets_counter::CounterResultPlan>>,
        crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<selected_ets_counter::ElementResultPlan>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentEtsStage>>,
        crate::resident_owner_transfer::Inverse<Option<selected_ets_counter::CounterResultPlan>>,
        crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (element_plan_forward, element_plan_inverse) = <Option<
            selected_ets_counter::ElementResultPlan,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.element_plan, scope, lease
        )?;
        let (stage_forward, stage_inverse) =
            <Option<ResidentEtsStage> as crate::resident_owner_transfer::Custody>::prepare(
                &self.stage,
                scope,
                lease,
            )?;
        let (plan_forward, plan_inverse) = <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::prepare(&self.plan, scope, lease)?;
        let (prepared_plan_forward, prepared_plan_inverse) =
            <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(
                &self.prepared_plan,
                scope,
                lease,
            )?;
        Ok((
            (
                element_plan_forward,
                stage_forward,
                plan_forward,
                prepared_plan_forward,
            ),
            (
                element_plan_inverse,
                stage_inverse,
                plan_inverse,
                prepared_plan_inverse,
            ),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let element_plan_storage = <Option<selected_ets_counter::ElementResultPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.element_plan, scope, lease)?;
        let stage_storage =
            <Option<ResidentEtsStage> as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.stage,
                scope,
                lease,
            )?;
        let plan_storage = <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.plan, scope, lease)?;
        let prepared_plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.prepared_plan, scope, lease)?;
        Ok((
            element_plan_storage,
            stage_storage,
            plan_storage,
            prepared_plan_storage,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<selected_ets_counter::ElementResultPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.element_plan, scope, lease)?;
        <Option<ResidentEtsStage> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.stage,
            scope,
            lease,
        )?;
        <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.plan, scope, lease)?;
        <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.prepared_plan, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (element_plan_storage, stage_storage, plan_storage, prepared_plan_storage) = storage;
        let ResidentEtsCounterSourceRetirement {
            match_compile,
            match_program,
            match_candidate,
            match_retirement,
            element_plan,
            stage,
            input,
            recipe,
            plan,
            prepared_plan,
            decoded_values,
            original_integers,
        } = self;
        ResidentEtsCounterSourceRetirementOwnerFlight { match_compile, match_program, match_candidate, match_retirement, element_plan: <Option<selected_ets_counter::ElementResultPlan> as crate::resident_owner_transfer::Custody>::withdraw(element_plan, element_plan_storage), stage: <Option<ResidentEtsStage> as crate::resident_owner_transfer::Custody>::withdraw(stage, stage_storage), input, recipe, plan: <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage), prepared_plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(prepared_plan, prepared_plan_storage), decoded_values, original_integers }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (element_plan_storage, stage_storage, plan_storage, prepared_plan_storage) = storage;
        let ResidentEtsCounterSourceRetirementOwnerFlight {
            match_compile,
            match_program,
            match_candidate,
            match_retirement,
            element_plan,
            stage,
            input,
            recipe,
            plan,
            prepared_plan,
            decoded_values,
            original_integers,
        } = source;
        ResidentEtsCounterSourceRetirement { match_compile, match_program, match_candidate, match_retirement, element_plan: <Option<selected_ets_counter::ElementResultPlan> as crate::resident_owner_transfer::Custody>::restore(element_plan, element_plan_storage), stage: <Option<ResidentEtsStage> as crate::resident_owner_transfer::Custody>::restore(stage, stage_storage), input, recipe, plan: <Option<selected_ets_counter::CounterResultPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage), prepared_plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(prepared_plan, prepared_plan_storage), decoded_values, original_integers }
    }
}

pub(crate) struct ResidentEtsHolderOwnerFlight {
    retirement_token:
        crate::resident_owner_transfer::Flight<Option<ResidentEtsClearRetirementOwner>>,
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    operation: ResidentEtsOperation,
    export_arity: u32,
    destination: ResidentOperandDestination,
    registry: Arc<ResidentEtsRegistry>,
    ets_super_user_target: Option<bool>,
    endpoint_badarg_cause: Option<&'static str>,
    lookup_element_index: Option<usize>,
    key_root: Option<ProcessWord>,
    candidate_root: Option<ProcessWord>,
    default_root: Option<ProcessWord>,
    result_root: Option<ProcessWord>,
    heir_data_root: Option<ProcessWord>,
    fold_fun_root: Option<ProcessWord>,
    fold_acc_root: Option<ProcessWord>,
    match_compile: Option<crate::resident::ets::SelectedTraceMatchCompileWorkspaceBox>,
    match_program: Option<Arc<SelectedTraceMatchProgram>>,
    match_object_compile: Option<crate::resident::ets::SelectedTraceMatchCompileWorkspaceBox>,
    match_evaluation: Option<crate::resident::ets::SelectedEtsPatternMatchWorkspaceBox>,
    match_candidate: Option<dreamvm_term::OwnedTerm>,
    match_retirement: Option<dreamvm_term::OwnedTerm>,
    match_results: Vec<dreamvm_term::OwnedTerm>,
    match_binding_next: Option<usize>,
    match_binding_count: usize,
    match_row_count: usize,
    match_result_steps: Vec<ResidentEtsMatchResultStep>,
    source_detach: crate::resident_owner_transfer::Flight<
        Option<crate::resident::ets::ResidentEtsSourceDetachBox>,
    >,
    insert_batch: Option<crate::resident::ets::SelectedEtsInsertBatchBox>,
    counter:
        crate::resident_owner_transfer::Flight<Option<crate::resident::ets::ResidentEtsCounterBox>>,
    select_delete_table: Option<Arc<ResidentEtsTable>>,
    select_delete: Option<crate::resident::ets::SelectedEtsDeletePublicationBox>,
    pagination: Option<crate::resident::ets::ResidentEtsPaginationBox>,
    pagination_request: Option<ResidentEtsPaginationRequest>,
    tail_call: bool,
    stage: crate::resident_owner_transfer::Flight<crate::resident::ets::ResidentEtsStageBox>,
}
const _: () = assert!(core::mem::size_of::<ResidentEtsHolderOwnerFlight>() <= 512);

impl crate::resident_owner_transfer::Custody for ResidentEtsHolder {
    type Flight = ResidentEtsHolderOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<ResidentEtsClearRetirementOwner>>,
        crate::resident_owner_transfer::Forward<
            Option<crate::resident::ets::ResidentEtsSourceDetachBox>,
        >,
        crate::resident_owner_transfer::Forward<
            Option<crate::resident::ets::ResidentEtsCounterBox>,
        >,
        crate::resident_owner_transfer::Forward<crate::resident::ets::ResidentEtsStageBox>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<ResidentEtsClearRetirementOwner>>,
        crate::resident_owner_transfer::Inverse<
            Option<crate::resident::ets::ResidentEtsSourceDetachBox>,
        >,
        crate::resident_owner_transfer::Inverse<
            Option<crate::resident::ets::ResidentEtsCounterBox>,
        >,
        crate::resident_owner_transfer::Inverse<crate::resident::ets::ResidentEtsStageBox>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (retirement_token_forward, retirement_token_inverse) = <Option<
            ResidentEtsClearRetirementOwner,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.retirement_token,
            scope,
            lease,
        )?;
        let (source_detach_forward, source_detach_inverse) = <Option<
            crate::resident::ets::ResidentEtsSourceDetachBox,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.source_detach, scope, lease
        )?;
        let (counter_forward, counter_inverse) = <Option<
            crate::resident::ets::ResidentEtsCounterBox,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.counter, scope, lease
        )?;
        let (stage_forward, stage_inverse) =
            <crate::resident::ets::ResidentEtsStageBox as crate::resident_owner_transfer::Custody>::prepare(
                &self.stage,
                scope,
                lease,
            )?;
        Ok((
            (
                retirement_token_forward,
                source_detach_forward,
                counter_forward,
                stage_forward,
            ),
            (
                retirement_token_inverse,
                source_detach_inverse,
                counter_inverse,
                stage_inverse,
            ),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let retirement_token_storage = <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.retirement_token, scope, lease)?;
        let source_detach_storage = <Option<
            crate::resident::ets::ResidentEtsSourceDetachBox,
        > as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.source_detach,
            scope,
            lease,
        )?;
        let counter_storage = <Option<
            crate::resident::ets::ResidentEtsCounterBox,
        > as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.counter, scope, lease
        )?;
        let stage_storage =
            <crate::resident::ets::ResidentEtsStageBox as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.stage,
                scope,
                lease,
            )?;
        Ok((
            retirement_token_storage,
            source_detach_storage,
            counter_storage,
            stage_storage,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.retirement_token, scope, lease)?;
        <Option<
            crate::resident::ets::ResidentEtsSourceDetachBox,
        > as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.source_detach,
            scope,
            lease,
        )?;
        <Option<
            crate::resident::ets::ResidentEtsCounterBox,
        > as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.counter,
            scope,
            lease,
        )?;
        <crate::resident::ets::ResidentEtsStageBox as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.stage,
            scope,
            lease,
        )?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (retirement_token_storage, source_detach_storage, counter_storage, stage_storage) =
            storage;
        let ResidentEtsHolder {
            retirement_token,
            generation,
            resume_ip,
            owner,
            operation,
            export_arity,
            destination,
            registry,
            ets_super_user_target,
            endpoint_badarg_cause,
            lookup_element_index,
            key_root,
            candidate_root,
            default_root,
            result_root,
            heir_data_root,
            fold_fun_root,
            fold_acc_root,
            match_compile,
            match_program,
            match_object_compile,
            match_evaluation,
            match_candidate,
            match_retirement,
            match_results,
            match_binding_next,
            match_binding_count,
            match_row_count,
            match_result_steps,
            source_detach,
            insert_batch,
            counter,
            select_delete_table,
            select_delete,
            pagination,
            pagination_request,
            tail_call,
            stage,
        } = self;
        ResidentEtsHolderOwnerFlight {
            retirement_token: <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::withdraw(retirement_token, retirement_token_storage),
            generation,
            resume_ip,
            owner,
            operation,
            export_arity,
            destination,
            registry,
            ets_super_user_target,
            endpoint_badarg_cause,
            lookup_element_index,
            key_root,
            candidate_root,
            default_root,
            result_root,
            heir_data_root,
            fold_fun_root,
            fold_acc_root,
            match_compile,
            match_program,
            match_object_compile,
            match_evaluation,
            match_candidate,
            match_retirement,
            match_results,
            match_binding_next,
            match_binding_count,
            match_row_count,
            match_result_steps,
            source_detach: <Option<crate::resident::ets::ResidentEtsSourceDetachBox> as crate::resident_owner_transfer::Custody>::withdraw(source_detach, source_detach_storage),
            insert_batch,
            counter: <Option<crate::resident::ets::ResidentEtsCounterBox> as crate::resident_owner_transfer::Custody>::withdraw(counter, counter_storage),
            select_delete_table,
            select_delete,
            pagination,
            pagination_request,
            tail_call,
            stage: <crate::resident::ets::ResidentEtsStageBox as crate::resident_owner_transfer::Custody>::withdraw(stage, stage_storage),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (retirement_token_storage, source_detach_storage, counter_storage, stage_storage) =
            storage;
        let ResidentEtsHolderOwnerFlight {
            retirement_token,
            generation,
            resume_ip,
            owner,
            operation,
            export_arity,
            destination,
            registry,
            ets_super_user_target,
            endpoint_badarg_cause,
            lookup_element_index,
            key_root,
            candidate_root,
            default_root,
            result_root,
            heir_data_root,
            fold_fun_root,
            fold_acc_root,
            match_compile,
            match_program,
            match_object_compile,
            match_evaluation,
            match_candidate,
            match_retirement,
            match_results,
            match_binding_next,
            match_binding_count,
            match_row_count,
            match_result_steps,
            source_detach,
            insert_batch,
            counter,
            select_delete_table,
            select_delete,
            pagination,
            pagination_request,
            tail_call,
            stage,
        } = source;
        ResidentEtsHolder {
            retirement_token: <Option<ResidentEtsClearRetirementOwner> as crate::resident_owner_transfer::Custody>::restore(retirement_token, retirement_token_storage),
            generation,
            resume_ip,
            owner,
            operation,
            export_arity,
            destination,
            registry,
            ets_super_user_target,
            endpoint_badarg_cause,
            lookup_element_index,
            key_root,
            candidate_root,
            default_root,
            result_root,
            heir_data_root,
            fold_fun_root,
            fold_acc_root,
            match_compile,
            match_program,
            match_object_compile,
            match_evaluation,
            match_candidate,
            match_retirement,
            match_results,
            match_binding_next,
            match_binding_count,
            match_row_count,
            match_result_steps,
            source_detach: <Option<crate::resident::ets::ResidentEtsSourceDetachBox> as crate::resident_owner_transfer::Custody>::restore(source_detach, source_detach_storage),
            insert_batch,
            counter: <Option<crate::resident::ets::ResidentEtsCounterBox> as crate::resident_owner_transfer::Custody>::restore(counter, counter_storage),
            select_delete_table,
            select_delete,
            pagination,
            pagination_request,
            tail_call,
            stage: <crate::resident::ets::ResidentEtsStageBox as crate::resident_owner_transfer::Custody>::restore(stage, stage_storage),
        }
    }
}

impl crate::resident_owner_transfer::Custody for ResidentGetMapElementsOwner {
    type Flight = crate::resident_owner_transfer::Flight<Box<[ResidentGetMapElementsHolder; 1]>>;
    type Forward = crate::resident_owner_transfer::Forward<Box<[ResidentGetMapElementsHolder; 1]>>;
    type Inverse = crate::resident_owner_transfer::Inverse<Box<[ResidentGetMapElementsHolder; 1]>>;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Box<[ResidentGetMapElementsHolder; 1]> as crate::resident_owner_transfer::Custody>::prepare(
            &self.0, scope, lease,
        )
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[ResidentGetMapElementsHolder; 1]> as crate::resident_owner_transfer::Custody>::prepare_restore(source, scope, lease)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[ResidentGetMapElementsHolder; 1]> as crate::resident_owner_transfer::Custody>::validate_restore(source, scope, lease)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        <Box<[ResidentGetMapElementsHolder; 1]> as crate::resident_owner_transfer::Custody>::withdraw(self.0, storage)
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        Self(<Box<[ResidentGetMapElementsHolder; 1]> as crate::resident_owner_transfer::Custody>::restore(source, storage))
    }
}

impl crate::resident_owner_transfer::Custody for ResidentMapUpdateOwner {
    type Flight = crate::resident_owner_transfer::Flight<Box<[ResidentMapUpdateHolder; 1]>>;
    type Forward = crate::resident_owner_transfer::Forward<Box<[ResidentMapUpdateHolder; 1]>>;
    type Inverse = crate::resident_owner_transfer::Inverse<Box<[ResidentMapUpdateHolder; 1]>>;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Box<[ResidentMapUpdateHolder; 1]> as crate::resident_owner_transfer::Custody>::prepare(
            &self.0, scope, lease,
        )
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[ResidentMapUpdateHolder; 1]> as crate::resident_owner_transfer::Custody>::prepare_restore(source, scope, lease)
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[ResidentMapUpdateHolder; 1]> as crate::resident_owner_transfer::Custody>::validate_restore(source, scope, lease)
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        <Box<[ResidentMapUpdateHolder; 1]> as crate::resident_owner_transfer::Custody>::withdraw(
            self.0, storage,
        )
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        Self(
            <Box<[ResidentMapUpdateHolder; 1]> as crate::resident_owner_transfer::Custody>::restore(
                source, storage,
            ),
        )
    }
}

pub(crate) struct ResidentGetMapElementsHolderOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    kind: ResidentMapQueryKind,
    fail: Label,
    fail_ip: Option<usize>,
    source: ResidentMapUpdateOperandLocus,
    keys: Box<[ResidentMapUpdateOperandLocus]>,
    default: Option<ResidentMapUpdateOperandLocus>,
    resident_coordinates: Box<[Register]>,
    activated_values: Box<[ModuleValue]>,
    roots: Box<[ProcessWord]>,
    semantic_roots: Vec<ProcessWord>,
    semantic_root_admission: Option<usize>,
    candidate_semantics:
        crate::resident_owner_transfer::Flight<PreparedMapUpdateCandidateSemanticWorkspace>,
    destinations: Box<[(Register, ResidentOperandDestination)]>,
    next_pair: usize,
    selection: crate::resident_owner_transfer::Flight<Option<PreparedGetMapElementsSelectionBatch>>,
    missing: bool,
    result: ProcessWord,
    result_initialized: bool,
    result_complete: bool,
}

impl crate::resident_owner_transfer::Custody for ResidentGetMapElementsHolder {
    type Flight = ResidentGetMapElementsHolderOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<PreparedMapUpdateCandidateSemanticWorkspace>,
        crate::resident_owner_transfer::Forward<Option<PreparedGetMapElementsSelectionBatch>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<PreparedMapUpdateCandidateSemanticWorkspace>,
        crate::resident_owner_transfer::Inverse<Option<PreparedGetMapElementsSelectionBatch>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (candidate_semantics_forward, candidate_semantics_inverse) = <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::prepare(&self.candidate_semantics, scope, lease)?;
        let (selection_forward, selection_inverse) = <Option<
            PreparedGetMapElementsSelectionBatch,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.selection, scope, lease
        )?;
        Ok((
            (candidate_semantics_forward, selection_forward),
            (candidate_semantics_inverse, selection_inverse),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let candidate_semantics_storage = <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::prepare_restore(&source.candidate_semantics, scope, lease)?;
        let selection_storage = <Option<PreparedGetMapElementsSelectionBatch> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.selection, scope, lease)?;
        Ok((candidate_semantics_storage, selection_storage))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::validate_restore(&source.candidate_semantics, scope, lease)?;
        <Option<PreparedGetMapElementsSelectionBatch> as crate::resident_owner_transfer::Custody>::validate_restore(&source.selection, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (candidate_semantics_storage, selection_storage) = storage;
        let ResidentGetMapElementsHolder {
            generation,
            resume_ip,
            owner,
            kind,
            fail,
            fail_ip,
            source,
            keys,
            default,
            resident_coordinates,
            activated_values,
            roots,
            semantic_roots,
            semantic_root_admission,
            candidate_semantics,
            destinations,
            next_pair,
            selection,
            missing,
            result,
            result_initialized,
            result_complete,
        } = self;
        ResidentGetMapElementsHolderOwnerFlight { generation, resume_ip, owner, kind, fail, fail_ip, source, keys, default, resident_coordinates, activated_values, roots, semantic_roots, semantic_root_admission, candidate_semantics: <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::withdraw(candidate_semantics, candidate_semantics_storage), destinations, next_pair, selection: <Option<PreparedGetMapElementsSelectionBatch> as crate::resident_owner_transfer::Custody>::withdraw(selection, selection_storage), missing, result, result_initialized, result_complete }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (candidate_semantics_storage, selection_storage) = storage;
        let ResidentGetMapElementsHolderOwnerFlight {
            generation,
            resume_ip,
            owner,
            kind,
            fail,
            fail_ip,
            source,
            keys,
            default,
            resident_coordinates,
            activated_values,
            roots,
            semantic_roots,
            semantic_root_admission,
            candidate_semantics,
            destinations,
            next_pair,
            selection,
            missing,
            result,
            result_initialized,
            result_complete,
        } = source;
        ResidentGetMapElementsHolder { generation, resume_ip, owner, kind, fail, fail_ip, source, keys, default, resident_coordinates, activated_values, roots, semantic_roots, semantic_root_admission, candidate_semantics: <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::restore(candidate_semantics, candidate_semantics_storage), destinations, next_pair, selection: <Option<PreparedGetMapElementsSelectionBatch> as crate::resident_owner_transfer::Custody>::restore(selection, selection_storage), missing, result, result_initialized, result_complete }
    }
}

pub(crate) struct ResidentInitNotificationOwnerFlight {
    gate: Arc<InitStartedGate>,
    detach: crate::resident_owner_transfer::Flight<
        Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    >,
    source: Option<dreamvm_term::OwnedTerm>,
}

impl crate::resident_owner_transfer::Custody for ResidentInitNotification {
    type Flight = ResidentInitNotificationOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<
            Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
        >,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<
            Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
        >,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (detach_forward, detach_inverse) = <Option<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.detach, scope, lease
        )?;
        Ok(((detach_forward,), (detach_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let detach_storage = <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.detach, scope, lease)?;
        Ok((detach_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::validate_restore(&source.detach, scope, lease)?;
        Ok(())
    }

    fn withdraw(mut self, storage: Self::Forward) -> Self::Flight {
        let (detach_storage,) = storage;
        let gate = Arc::clone(&self.gate);
        let detach = self.detach.take();
        let source = self.source.take();
        ResidentInitNotificationOwnerFlight { gate, detach: <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::withdraw(detach, detach_storage), source }
    }

    fn restore(mut source: Self::Flight, storage: Self::Inverse) -> Self {
        let (detach_storage,) = storage;
        let gate = Arc::clone(&source.gate);
        let detach = source.detach.take();
        let source = source.source.take();
        ResidentInitNotification { gate, detach: <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::restore(detach, detach_storage), source }
    }
}

impl Drop for ResidentInitNotificationOwnerFlight {
    fn drop(&mut self) {
        contain_inline_owned_drop(self.source.take());
        contain_inline_owned_drop(self.detach.take());
    }
}

pub(crate) struct ResidentLexicalSemanticHolderInnerOwnerFlight {
    identity: Option<ResidentLexicalSemanticIdentity>,
    roots: Vec<ProcessWord>,
    semantic_root_admission: Option<usize>,
    semantics: crate::resident_owner_transfer::Flight<
        Option<Box<[PreparedMapUpdateCandidateSemanticWorkspace; 1]>>,
    >,
}

impl crate::resident_owner_transfer::Custody for ResidentLexicalSemanticHolderInner {
    type Flight = ResidentLexicalSemanticHolderInnerOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<
            Option<Box<[PreparedMapUpdateCandidateSemanticWorkspace; 1]>>,
        >,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<
            Option<Box<[PreparedMapUpdateCandidateSemanticWorkspace; 1]>>,
        >,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (semantics_forward, semantics_inverse) = <Option<
            Box<[PreparedMapUpdateCandidateSemanticWorkspace; 1]>,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.semantics.0, scope, lease
        )?;
        Ok(((semantics_forward,), (semantics_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let semantics_storage = <Option<
            Box<[PreparedMapUpdateCandidateSemanticWorkspace; 1]>,
        > as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.semantics, scope, lease
        )?;
        Ok((semantics_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<
            Box<[PreparedMapUpdateCandidateSemanticWorkspace; 1]>,
        > as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.semantics, scope, lease
        )?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (semantics_storage,) = storage;
        let ResidentLexicalSemanticHolderInner {
            identity,
            roots,
            semantic_root_admission,
            semantics,
        } = self;
        ResidentLexicalSemanticHolderInnerOwnerFlight {
            identity,
            roots,
            semantic_root_admission,
            semantics: <Option<
                Box<[PreparedMapUpdateCandidateSemanticWorkspace; 1]>,
            > as crate::resident_owner_transfer::Custody>::withdraw(
                semantics.0,
                semantics_storage,
            ),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (semantics_storage,) = storage;
        let ResidentLexicalSemanticHolderInnerOwnerFlight {
            identity,
            roots,
            semantic_root_admission,
            semantics,
        } = source;
        ResidentLexicalSemanticHolderInner {
            identity,
            roots,
            semantic_root_admission,
            semantics: ResidentLexicalSemanticWorkspaceSlot(<Option<
                Box<[PreparedMapUpdateCandidateSemanticWorkspace; 1]>,
            > as crate::resident_owner_transfer::Custody>::restore(
                semantics, semantics_storage
            )),
        }
    }
}

pub(crate) struct ResidentLexicalSemanticHolderOwnerFlight(
    crate::resident_owner_transfer::Flight<Option<Box<[ResidentLexicalSemanticHolderInner; 1]>>>,
);

impl crate::resident_owner_transfer::Custody for ResidentLexicalSemanticHolder {
    type Flight = ResidentLexicalSemanticHolderOwnerFlight;

    type Forward = crate::resident_owner_transfer::Forward<
        Option<Box<[ResidentLexicalSemanticHolderInner; 1]>>,
    >;

    type Inverse = crate::resident_owner_transfer::Inverse<
        Option<Box<[ResidentLexicalSemanticHolderInner; 1]>>,
    >;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Option<Box<[ResidentLexicalSemanticHolderInner; 1]>> as crate::resident_owner_transfer::Custody>::prepare(&self.0, scope, lease)
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<Box<[ResidentLexicalSemanticHolderInner; 1]>> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.0, scope, lease)
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<Box<[ResidentLexicalSemanticHolderInner; 1]>> as crate::resident_owner_transfer::Custody>::validate_restore(&source.0, scope, lease)
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        ResidentLexicalSemanticHolderOwnerFlight(<Option<
            Box<[ResidentLexicalSemanticHolderInner; 1]>,
        > as crate::resident_owner_transfer::Custody>::withdraw(
            self.0, storage
        ))
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        Self(
            <Option<Box<[ResidentLexicalSemanticHolderInner; 1]>> as crate::resident_owner_transfer::Custody>::restore(source.0, storage),
        )
    }
}

pub(crate) struct ResidentMapUpdateHolderOwnerFlight {
    completion: ResidentMapUpdateCompletion,
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    next_ip: usize,
    bif_tail: bool,
    owner: ExecutionModuleDispatchBorrow,
    operation: ResidentMapUpdateOperation,
    fail: Label,
    fail_ip: Option<usize>,
    destination: Register,
    dst: ResidentOperandDestination,
    live: usize,
    y_extent: usize,
    source: ResidentMapUpdateOperandLocus,
    resolved_source_role: Option<usize>,
    pairs: Box<[(ResidentMapUpdateOperandLocus, ResidentMapUpdateOperandLocus)]>,
    resident_coordinates: Box<[Register]>,
    activated_values: Box<[ModuleValue]>,
    resolved_activated_roles: Box<[Option<usize>]>,
    destination_root_ordinal: usize,
    roots: Box<[ProcessWord]>,
    semantic_roots: Vec<ProcessWord>,
    semantic_root_prefix: usize,
    semantic_root_admission: Option<usize>,
    result: ProcessWord,
    result_initialized: bool,
    pair_order: Box<[usize]>,
    pair_scratch: Box<[usize]>,
    selections: Vec<ResidentMapUpdateSelection>,
    direct_hamt_candidates: Option<PreparedDirectHamtPointCandidates>,
    source_kind: Option<PreparedMapUpdateSourceKind>,
    candidate_semantics:
        crate::resident_owner_transfer::Flight<PreparedMapUpdateCandidateSemanticWorkspace>,
    resident_candidate_root: Option<(usize, usize)>,
    flat_promotion_hashes: Vec<u64>,
    flat_promotion_roles: Vec<usize>,
    flat_promotion_order: Vec<usize>,
    current_result_semantic_ordinal: Option<usize>,
    pending_point: Option<dreamvm_gc::PreparedProcessRegionMapUpdatePoint>,
    prepared_action: Option<Result<MapUpdateSettlementProgress, MapUpdateSettlementFailure>>,
    stage: ResidentMapUpdateStage,
}

impl crate::resident_owner_transfer::Custody for ResidentMapUpdateHolder {
    type Flight = ResidentMapUpdateHolderOwnerFlight;

    type Forward =
        (crate::resident_owner_transfer::Forward<PreparedMapUpdateCandidateSemanticWorkspace>,);

    type Inverse =
        (crate::resident_owner_transfer::Inverse<PreparedMapUpdateCandidateSemanticWorkspace>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (candidate_semantics_forward, candidate_semantics_inverse) = <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::prepare(&self.candidate_semantics, scope, lease)?;
        Ok((
            (candidate_semantics_forward,),
            (candidate_semantics_inverse,),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let candidate_semantics_storage = <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::prepare_restore(&source.candidate_semantics, scope, lease)?;
        Ok((candidate_semantics_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::validate_restore(&source.candidate_semantics, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (candidate_semantics_storage,) = storage;
        let ResidentMapUpdateHolder {
            completion,
            generation,
            resume_ip,
            next_ip,
            bif_tail,
            owner,
            operation,
            fail,
            fail_ip,
            destination,
            dst,
            live,
            y_extent,
            source,
            resolved_source_role,
            pairs,
            resident_coordinates,
            activated_values,
            resolved_activated_roles,
            destination_root_ordinal,
            roots,
            semantic_roots,
            semantic_root_prefix,
            semantic_root_admission,
            result,
            result_initialized,
            pair_order,
            pair_scratch,
            selections,
            direct_hamt_candidates,
            source_kind,
            candidate_semantics,
            resident_candidate_root,
            flat_promotion_hashes,
            flat_promotion_roles,
            flat_promotion_order,
            current_result_semantic_ordinal,
            pending_point,
            prepared_action,
            stage,
        } = self;
        ResidentMapUpdateHolderOwnerFlight { completion, generation, resume_ip, next_ip, bif_tail, owner, operation, fail, fail_ip, destination, dst, live, y_extent, source, resolved_source_role, pairs, resident_coordinates, activated_values, resolved_activated_roles, destination_root_ordinal, roots, semantic_roots, semantic_root_prefix, semantic_root_admission, result, result_initialized, pair_order, pair_scratch, selections, direct_hamt_candidates, source_kind, candidate_semantics: <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::withdraw(candidate_semantics, candidate_semantics_storage), resident_candidate_root, flat_promotion_hashes, flat_promotion_roles, flat_promotion_order, current_result_semantic_ordinal, pending_point, prepared_action, stage }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (candidate_semantics_storage,) = storage;
        let ResidentMapUpdateHolderOwnerFlight {
            completion,
            generation,
            resume_ip,
            next_ip,
            bif_tail,
            owner,
            operation,
            fail,
            fail_ip,
            destination,
            dst,
            live,
            y_extent,
            source,
            resolved_source_role,
            pairs,
            resident_coordinates,
            activated_values,
            resolved_activated_roles,
            destination_root_ordinal,
            roots,
            semantic_roots,
            semantic_root_prefix,
            semantic_root_admission,
            result,
            result_initialized,
            pair_order,
            pair_scratch,
            selections,
            direct_hamt_candidates,
            source_kind,
            candidate_semantics,
            resident_candidate_root,
            flat_promotion_hashes,
            flat_promotion_roles,
            flat_promotion_order,
            current_result_semantic_ordinal,
            pending_point,
            prepared_action,
            stage,
        } = source;
        ResidentMapUpdateHolder { completion, generation, resume_ip, next_ip, bif_tail, owner, operation, fail, fail_ip, destination, dst, live, y_extent, source, resolved_source_role, pairs, resident_coordinates, activated_values, resolved_activated_roles, destination_root_ordinal, roots, semantic_roots, semantic_root_prefix, semantic_root_admission, result, result_initialized, pair_order, pair_scratch, selections, direct_hamt_candidates, source_kind, candidate_semantics: <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::restore(candidate_semantics, candidate_semantics_storage), resident_candidate_root, flat_promotion_hashes, flat_promotion_roles, flat_promotion_order, current_result_semantic_ordinal, pending_point, prepared_action, stage }
    }
}

pub(crate) struct ResidentNifInitHolderOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    site: ResidentStatelessBifSite,
    tail: bool,
    owner: ExecutionModuleDispatchBorrow,
    source: ProcessWord,
    attempt: Option<dreamvm_code_server::ModuleNifLoadAttempt>,
    code_server: std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    callback: Option<dreamvm_code_server::nif_interception::SelectedModuleNifLoadCallback>,
    stage: crate::resident_owner_transfer::Flight<Option<ResidentNifInitStage>>,
}

impl crate::resident_owner_transfer::Custody for ResidentNifInitHolderInner {
    type Flight = ResidentNifInitHolderOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<Option<ResidentNifInitStage>>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<Option<ResidentNifInitStage>>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (stage_forward, stage_inverse) =
            <Option<ResidentNifInitStage> as crate::resident_owner_transfer::Custody>::prepare(
                &self.stage,
                scope,
                lease,
            )?;
        Ok(((stage_forward,), (stage_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let stage_storage = <Option<ResidentNifInitStage> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.stage, scope, lease)?;
        Ok((stage_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ResidentNifInitStage> as crate::resident_owner_transfer::Custody>::validate_restore(&source.stage, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (stage_storage,) = storage;
        let ResidentNifInitHolderInner {
            generation,
            resume_ip,
            site,
            tail,
            owner,
            source,
            attempt,
            code_server,
            callback,
            stage,
        } = self;
        ResidentNifInitHolderOwnerFlight {
            generation,
            resume_ip,
            site,
            tail,
            owner,
            source,
            attempt,
            code_server,
            callback,
            stage:
                <Option<ResidentNifInitStage> as crate::resident_owner_transfer::Custody>::withdraw(
                    stage,
                    stage_storage,
                ),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (stage_storage,) = storage;
        let ResidentNifInitHolderOwnerFlight {
            generation,
            resume_ip,
            site,
            tail,
            owner,
            source,
            attempt,
            code_server,
            callback,
            stage,
        } = source;
        ResidentNifInitHolderInner {
            generation,
            resume_ip,
            site,
            tail,
            owner,
            source,
            attempt,
            code_server,
            callback,
            stage:
                <Option<ResidentNifInitStage> as crate::resident_owner_transfer::Custody>::restore(
                    stage,
                    stage_storage,
                ),
        }
    }
}

pub(crate) struct ResidentPersistentTermHolderOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    operation: ResidentPersistentTermOperation,
    destination: ResidentOperandDestination,
    sources: Option<ResidentPersistentTermReadySources>,
    stage: crate::resident_owner_transfer::Flight<ResidentPersistentTermStage>,
}

impl crate::resident_owner_transfer::Custody for ResidentPersistentTermHolderInner {
    type Flight = ResidentPersistentTermHolderOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<ResidentPersistentTermStage>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<ResidentPersistentTermStage>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (stage_forward, stage_inverse) =
            <ResidentPersistentTermStage as crate::resident_owner_transfer::Custody>::prepare(
                &self.stage,
                scope,
                lease,
            )?;
        Ok(((stage_forward,), (stage_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let stage_storage = <ResidentPersistentTermStage as crate::resident_owner_transfer::Custody>::prepare_restore(&source.stage, scope, lease)?;
        Ok((stage_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentPersistentTermStage as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.stage,
            scope,
            lease,
        )?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (stage_storage,) = storage;
        let ResidentPersistentTermHolderInner {
            generation,
            resume_ip,
            owner,
            operation,
            destination,
            sources,
            stage,
        } = self;
        ResidentPersistentTermHolderOwnerFlight {
            generation,
            resume_ip,
            owner,
            operation,
            destination,
            sources,
            stage:
                <ResidentPersistentTermStage as crate::resident_owner_transfer::Custody>::withdraw(
                    stage,
                    stage_storage,
                ),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (stage_storage,) = storage;
        let ResidentPersistentTermHolderOwnerFlight {
            generation,
            resume_ip,
            owner,
            operation,
            destination,
            sources,
            stage,
        } = source;
        ResidentPersistentTermHolderInner {
            generation,
            resume_ip,
            owner,
            operation,
            destination,
            sources,
            stage:
                <ResidentPersistentTermStage as crate::resident_owner_transfer::Custody>::restore(
                    stage,
                    stage_storage,
                ),
        }
    }
}

pub(crate) struct ResidentPortSettlementRequestOwnerFlight {
    resume_ip: usize,
    continuation_ip: Option<usize>,
    destination: Register,
    prepared_destination: ResidentOperandDestination,
    tail: bool,
    _retained_owner: ExecutionModuleDispatchBorrow,
    argument_count: usize,
    callee: (erly_symbols::Atom, erly_symbols::Atom),
    recipe: Box<Option<ResidentPortCallRecipe>>,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for ResidentPortSettlementRequest {
    type Flight = ResidentPortSettlementRequestOwnerFlight;

    type Forward = ();

    type Inverse = ();

    fn prepare(
        &self,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        Ok(((), ()))
    }

    fn prepare_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn validate_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let () = storage;
        let ResidentPortSettlementRequest {
            resume_ip,
            continuation_ip,
            destination,
            prepared_destination,
            tail,
            _retained_owner,
            argument_count,
            callee,
            recipe,
            _thread_bound,
        } = self;
        ResidentPortSettlementRequestOwnerFlight {
            resume_ip,
            continuation_ip,
            destination,
            prepared_destination,
            tail,
            _retained_owner,
            argument_count,
            callee,
            recipe,
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let () = storage;
        let ResidentPortSettlementRequestOwnerFlight {
            resume_ip,
            continuation_ip,
            destination,
            prepared_destination,
            tail,
            _retained_owner,
            argument_count,
            callee,
            recipe,
            _thread_bound,
        } = source;
        ResidentPortSettlementRequest {
            resume_ip,
            continuation_ip,
            destination,
            prepared_destination,
            tail,
            _retained_owner,
            argument_count,
            callee,
            recipe,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

pub(crate) struct ResidentPortSourceHolderOwnerFlight {
    resume_ip: usize,
    argument: usize,
    detach: crate::resident_owner_transfer::Flight<Option<ResidentPortSourceStage>>,
    source: Option<dreamvm_term::OwnedTerm>,
}

impl crate::resident_owner_transfer::Custody for ResidentPortSourceHolder {
    type Flight = ResidentPortSourceHolderOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<Option<ResidentPortSourceStage>>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<Option<ResidentPortSourceStage>>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (detach_forward, detach_inverse) =
            <Option<ResidentPortSourceStage> as crate::resident_owner_transfer::Custody>::prepare(
                &self.detach,
                scope,
                lease,
            )?;
        Ok(((detach_forward,), (detach_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let detach_storage = <Option<ResidentPortSourceStage> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.detach, scope, lease)?;
        Ok((detach_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ResidentPortSourceStage> as crate::resident_owner_transfer::Custody>::validate_restore(&source.detach, scope, lease)?;
        Ok(())
    }

    fn withdraw(mut self, storage: Self::Forward) -> Self::Flight {
        let (detach_storage,) = storage;
        let resume_ip = self.resume_ip;
        let argument = self.argument;
        let detach = self.detach.take();
        let source = self.source.take();
        ResidentPortSourceHolderOwnerFlight { resume_ip, argument, detach: <Option<ResidentPortSourceStage> as crate::resident_owner_transfer::Custody>::withdraw(detach, detach_storage), source }
    }

    fn restore(mut source: Self::Flight, storage: Self::Inverse) -> Self {
        let (detach_storage,) = storage;
        let resume_ip = source.resume_ip;
        let argument = source.argument;
        let detach = source.detach.take();
        let source = source.source.take();
        ResidentPortSourceHolder { resume_ip, argument, detach: <Option<ResidentPortSourceStage> as crate::resident_owner_transfer::Custody>::restore(detach, detach_storage), source }
    }
}

impl Drop for ResidentPortSourceHolderOwnerFlight {
    fn drop(&mut self) {
        contain_inline_owned_drop(self.source.take());
        contain_inline_owned_drop(self.detach.take());
    }
}

pub(crate) struct ResidentProcessBifCallOwnerFlight {
    bif: dreamvm_process::ProcessBifIndex,
    resume_ip: usize,
    continuation_ip: Option<usize>,
    failure_ip: Option<usize>,
    site: ResidentStatelessBifSite,
    destination: Register,
    prepared_destination: ResidentOperandDestination,
    fail: Label,
    tail: bool,
    owner: ExecutionModuleDispatchBorrow,
    argument_count: usize,
    materialized_target:
        crate::resident_owner_transfer::Flight<Option<PreparedResidentStatelessBifTarget>>,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for ResidentProcessBifCall {
    type Flight = ResidentProcessBifCallOwnerFlight;

    type Forward =
        (crate::resident_owner_transfer::Forward<Option<PreparedResidentStatelessBifTarget>>,);

    type Inverse =
        (crate::resident_owner_transfer::Inverse<Option<PreparedResidentStatelessBifTarget>>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (materialized_target_forward, materialized_target_inverse) = <Option<PreparedResidentStatelessBifTarget> as crate::resident_owner_transfer::Custody>::prepare(&self.materialized_target, scope, lease)?;
        Ok((
            (materialized_target_forward,),
            (materialized_target_inverse,),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let materialized_target_storage = <Option<PreparedResidentStatelessBifTarget> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.materialized_target, scope, lease)?;
        Ok((materialized_target_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<PreparedResidentStatelessBifTarget> as crate::resident_owner_transfer::Custody>::validate_restore(&source.materialized_target, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (materialized_target_storage,) = storage;
        let ResidentProcessBifCall {
            bif,
            resume_ip,
            continuation_ip,
            failure_ip,
            site,
            destination,
            prepared_destination,
            fail,
            tail,
            owner,
            argument_count,
            materialized_target,
            _thread_bound,
        } = self;
        ResidentProcessBifCallOwnerFlight { bif, resume_ip, continuation_ip, failure_ip, site, destination, prepared_destination, fail, tail, owner, argument_count, materialized_target: <Option<PreparedResidentStatelessBifTarget> as crate::resident_owner_transfer::Custody>::withdraw(materialized_target, materialized_target_storage), _thread_bound: () }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (materialized_target_storage,) = storage;
        let ResidentProcessBifCallOwnerFlight {
            bif,
            resume_ip,
            continuation_ip,
            failure_ip,
            site,
            destination,
            prepared_destination,
            fail,
            tail,
            owner,
            argument_count,
            materialized_target,
            _thread_bound,
        } = source;
        ResidentProcessBifCall { bif, resume_ip, continuation_ip, failure_ip, site, destination, prepared_destination, fail, tail, owner, argument_count, materialized_target: <Option<PreparedResidentStatelessBifTarget> as crate::resident_owner_transfer::Custody>::restore(materialized_target, materialized_target_storage), _thread_bound: core::marker::PhantomData }
    }
}

pub(crate) struct ResidentStatelessBifCohortOwnerFlight {
    trace_session_retirement: Vec<dreamvm_trace::registry::SelectedTraceSessionRetirementSource>,
    retirement_incident: Option<Box<dyn core::any::Any + Send>>,
    retirement: crate::resident_owner_transfer::Flight<Option<StatelessRetirement>>,
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    target: ResidentBifTarget,
    site: ResidentStatelessBifSite,
    destination: Register,
    fail: Label,
    tail: bool,
    owner: ExecutionModuleDispatchBorrow,
    arguments: Box<[ProcessWord]>,
    saved_otp_argument_register_count_on_trap: Option<usize>,
    literals_ready: bool,
    opcode_paid: bool,
    prebody_request: Option<resident::stateless_bif::PublishedStatelessBifRequest>,
    init_get_argument: Option<InitGetArgumentAnswer>,
    config_fd:
        crate::resident_owner_transfer::Flight<Option<selected_config_fd::ConfigFdCallOwner>>,
    code_atomic_load:
        crate::resident_owner_transfer::Flight<Option<selected_atomic_load::AtomicLoadCallOwner>>,
    remote_flag: crate::resident_owner_transfer::Flight<
        Option<selected_process_flag::RemoteFlagInputsOwner>,
    >,
    system_info_sequential_tracer: Option<SystemInfoSequentialTracerAnswer>,
    system_logger_next: Option<dreamvm_bif_erlang::vm_registries::SystemLoggerDestination>,
    net_kernel_result: Option<NetKernelResultAnswer>,
    compatibility_build: Option<ResidentCompatibilityBuildAnswer>,
    init_notification: crate::resident_owner_transfer::Flight<Option<ResidentInitNotification>>,
    runtime_debugger_notify: Option<RuntimeDebuggerNotifyAnswer>,
    make_fun3: Option<ResidentMakeFun3Answer>,
    data_construction: Option<ResidentDataConstructionAnswer>,
    binary_match: Option<ResidentBinaryMatchAnswer>,
    erl_debugger_breakpoint: Option<ErlDebuggerBreakpointVerdict>,
    result: ProcessWord,
    exception: Option<ResidentException>,
    terminal: crate::resident_owner_transfer::Flight<Option<ResidentStatelessBifTerminal>>,
    once_terminal: crate::resident_owner_transfer::Flight<Option<ResidentStatelessBifOnceTerminal>>,
}

impl crate::resident_owner_transfer::Custody for ResidentStatelessBifCohort {
    type Flight = ResidentStatelessBifCohortOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<StatelessRetirement>>,
        crate::resident_owner_transfer::Forward<Option<selected_config_fd::ConfigFdCallOwner>>,
        crate::resident_owner_transfer::Forward<Option<selected_atomic_load::AtomicLoadCallOwner>>,
        crate::resident_owner_transfer::Forward<
            Option<selected_process_flag::RemoteFlagInputsOwner>,
        >,
        crate::resident_owner_transfer::Forward<Option<ResidentInitNotification>>,
        crate::resident_owner_transfer::Forward<Option<ResidentStatelessBifTerminal>>,
        crate::resident_owner_transfer::Forward<Option<ResidentStatelessBifOnceTerminal>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<StatelessRetirement>>,
        crate::resident_owner_transfer::Inverse<Option<selected_config_fd::ConfigFdCallOwner>>,
        crate::resident_owner_transfer::Inverse<Option<selected_atomic_load::AtomicLoadCallOwner>>,
        crate::resident_owner_transfer::Inverse<
            Option<selected_process_flag::RemoteFlagInputsOwner>,
        >,
        crate::resident_owner_transfer::Inverse<Option<ResidentInitNotification>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentStatelessBifTerminal>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentStatelessBifOnceTerminal>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (retirement_forward, retirement_inverse) =
            <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::prepare(
                &self.retirement,
                scope,
                lease,
            )?;
        let (config_fd_forward, config_fd_inverse) = <Option<
            selected_config_fd::ConfigFdCallOwner,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.config_fd, scope, lease
        )?;
        let (code_atomic_load_forward, code_atomic_load_inverse) = <Option<
            selected_atomic_load::AtomicLoadCallOwner,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.code_atomic_load,
            scope,
            lease,
        )?;
        let (remote_flag_forward, remote_flag_inverse) = <Option<
            selected_process_flag::RemoteFlagInputsOwner,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.remote_flag, scope, lease
        )?;
        let (init_notification_forward, init_notification_inverse) =
            <Option<ResidentInitNotification> as crate::resident_owner_transfer::Custody>::prepare(
                &self.init_notification,
                scope,
                lease,
            )?;
        let (terminal_forward, terminal_inverse) = <Option<ResidentStatelessBifTerminal> as crate::resident_owner_transfer::Custody>::prepare(&self.terminal, scope, lease)?;
        let (once_terminal_forward, once_terminal_inverse) = <Option<
            ResidentStatelessBifOnceTerminal,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.once_terminal, scope, lease
        )?;
        Ok((
            (
                retirement_forward,
                config_fd_forward,
                code_atomic_load_forward,
                remote_flag_forward,
                init_notification_forward,
                terminal_forward,
                once_terminal_forward,
            ),
            (
                retirement_inverse,
                config_fd_inverse,
                code_atomic_load_inverse,
                remote_flag_inverse,
                init_notification_inverse,
                terminal_inverse,
                once_terminal_inverse,
            ),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let retirement_storage = <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.retirement, scope, lease)?;
        let config_fd_storage = <Option<selected_config_fd::ConfigFdCallOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.config_fd, scope, lease)?;
        let code_atomic_load_storage = <Option<selected_atomic_load::AtomicLoadCallOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.code_atomic_load, scope, lease)?;
        let remote_flag_storage = <Option<selected_process_flag::RemoteFlagInputsOwner> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.remote_flag, scope, lease)?;
        let init_notification_storage = <Option<ResidentInitNotification> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.init_notification, scope, lease)?;
        let terminal_storage = <Option<ResidentStatelessBifTerminal> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.terminal, scope, lease)?;
        let once_terminal_storage = <Option<ResidentStatelessBifOnceTerminal> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.once_terminal, scope, lease)?;
        Ok((
            retirement_storage,
            config_fd_storage,
            code_atomic_load_storage,
            remote_flag_storage,
            init_notification_storage,
            terminal_storage,
            once_terminal_storage,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.retirement,
            scope,
            lease,
        )?;
        <Option<selected_config_fd::ConfigFdCallOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.config_fd, scope, lease)?;
        <Option<selected_atomic_load::AtomicLoadCallOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.code_atomic_load, scope, lease)?;
        <Option<selected_process_flag::RemoteFlagInputsOwner> as crate::resident_owner_transfer::Custody>::validate_restore(&source.remote_flag, scope, lease)?;
        <Option<ResidentInitNotification> as crate::resident_owner_transfer::Custody>::validate_restore(&source.init_notification, scope, lease)?;
        <Option<ResidentStatelessBifTerminal> as crate::resident_owner_transfer::Custody>::validate_restore(&source.terminal, scope, lease)?;
        <Option<ResidentStatelessBifOnceTerminal> as crate::resident_owner_transfer::Custody>::validate_restore(&source.once_terminal, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (
            retirement_storage,
            config_fd_storage,
            code_atomic_load_storage,
            remote_flag_storage,
            init_notification_storage,
            terminal_storage,
            once_terminal_storage,
        ) = storage;
        let ResidentStatelessBifCohort {
            trace_session_retirement,
            retirement_incident,
            retirement,
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            arguments,
            saved_otp_argument_register_count_on_trap,
            literals_ready,
            opcode_paid,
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
            data_construction,
            binary_match,
            erl_debugger_breakpoint,
            result,
            exception,
            terminal,
            once_terminal,
        } = self;
        ResidentStatelessBifCohortOwnerFlight { trace_session_retirement, retirement_incident, retirement: <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::withdraw(retirement, retirement_storage), generation, resume_ip, target, site, destination, fail, tail, owner, arguments, saved_otp_argument_register_count_on_trap, literals_ready, opcode_paid, prebody_request, init_get_argument, config_fd: <Option<selected_config_fd::ConfigFdCallOwner> as crate::resident_owner_transfer::Custody>::withdraw(config_fd, config_fd_storage), code_atomic_load: <Option<selected_atomic_load::AtomicLoadCallOwner> as crate::resident_owner_transfer::Custody>::withdraw(code_atomic_load, code_atomic_load_storage), remote_flag: <Option<selected_process_flag::RemoteFlagInputsOwner> as crate::resident_owner_transfer::Custody>::withdraw(remote_flag, remote_flag_storage), system_info_sequential_tracer, system_logger_next, net_kernel_result, compatibility_build, init_notification: <Option<ResidentInitNotification> as crate::resident_owner_transfer::Custody>::withdraw(init_notification, init_notification_storage), runtime_debugger_notify, make_fun3, data_construction, binary_match, erl_debugger_breakpoint, result, exception, terminal: <Option<ResidentStatelessBifTerminal> as crate::resident_owner_transfer::Custody>::withdraw(terminal, terminal_storage), once_terminal: <Option<ResidentStatelessBifOnceTerminal> as crate::resident_owner_transfer::Custody>::withdraw(once_terminal, once_terminal_storage) }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (
            retirement_storage,
            config_fd_storage,
            code_atomic_load_storage,
            remote_flag_storage,
            init_notification_storage,
            terminal_storage,
            once_terminal_storage,
        ) = storage;
        let ResidentStatelessBifCohortOwnerFlight {
            trace_session_retirement,
            retirement_incident,
            retirement,
            generation,
            resume_ip,
            target,
            site,
            destination,
            fail,
            tail,
            owner,
            arguments,
            saved_otp_argument_register_count_on_trap,
            literals_ready,
            opcode_paid,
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
            data_construction,
            binary_match,
            erl_debugger_breakpoint,
            result,
            exception,
            terminal,
            once_terminal,
        } = source;
        ResidentStatelessBifCohort { trace_session_retirement, retirement_incident, retirement: <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::restore(retirement, retirement_storage), generation, resume_ip, target, site, destination, fail, tail, owner, arguments, saved_otp_argument_register_count_on_trap, literals_ready, opcode_paid, prebody_request, init_get_argument, config_fd: <Option<selected_config_fd::ConfigFdCallOwner> as crate::resident_owner_transfer::Custody>::restore(config_fd, config_fd_storage), code_atomic_load: <Option<selected_atomic_load::AtomicLoadCallOwner> as crate::resident_owner_transfer::Custody>::restore(code_atomic_load, code_atomic_load_storage), remote_flag: <Option<selected_process_flag::RemoteFlagInputsOwner> as crate::resident_owner_transfer::Custody>::restore(remote_flag, remote_flag_storage), system_info_sequential_tracer, system_logger_next, net_kernel_result, compatibility_build, init_notification: <Option<ResidentInitNotification> as crate::resident_owner_transfer::Custody>::restore(init_notification, init_notification_storage), runtime_debugger_notify, make_fun3, data_construction, binary_match, erl_debugger_breakpoint, result, exception, terminal: <Option<ResidentStatelessBifTerminal> as crate::resident_owner_transfer::Custody>::restore(terminal, terminal_storage), once_terminal: <Option<ResidentStatelessBifOnceTerminal> as crate::resident_owner_transfer::Custody>::restore(once_terminal, once_terminal_storage) }
    }
}

pub(crate) struct ResidentTraceRetirementOwnerFlight {
    stateless: crate::resident_owner_transfer::Flight<Option<StatelessRetirement>>,
    port_sources: Option<dreamvm_port::SelectedPortRetirement>,
    send_delivery: Option<
        Vec<(
            dreamvm_process::PreparedResidentSignalDelivery,
            Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
        )>,
    >,
    send_payload: Option<Vec<dreamvm_process::ResidentOwnedSendPayload>>,
    send_observation: Option<Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>>,
    detach_cancellation: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    send_source: Option<Vec<dreamvm_process::ResidentSendSourceRetirement>>,
    // Canceled sources are inert Drop owners, never destination root inputs.
    deferred_monitor_messages: Option<dreamvm_process::DeferredMonitorFlushRetirement>,
    admissions: [Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>; 2],
    source: Option<ResidentTraceSource>,
    incident: Option<Box<dyn std::any::Any + Send>>,
    notification: Option<ResidentInitNotificationRetirement>,
    meta_callback: Option<Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>>,
    call_routes: Option<Vec<dreamvm_trace::registry::SelectedCallTraceRoute>>,
    call_holder: crate::resident_owner_transfer::Flight<Option<SelectedCallTraceRetirement>>,
    meta_pattern: Option<dreamvm_trace::registry::MetaPattern>,
    meta_tracer: Option<dreamvm_trace::registry::MetaTracer>,
    owned_trace_pattern:
        crate::resident_owner_transfer::Flight<Option<OwnedTracePatternStateRetirement>>,
    owned_build_recipe:
        crate::resident_owner_transfer::Flight<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
    yielding_continuation: Option<Box<dyn dreamvm_error::YieldingBifContinuation>>,
    permission: Option<dreamvm_code_server::CodePermission>,
    attempt: Option<(
        dreamvm_code_server::ModuleNifLoadAttempt,
        Option<Arc<Mutex<dreamvm_code_server::CodeServer>>>,
    )>,
}

impl crate::resident_owner_transfer::Custody for ResidentTraceRetirement {
    type Flight = ResidentTraceRetirementOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<StatelessRetirement>>,
        crate::resident_owner_transfer::Forward<Option<SelectedCallTraceRetirement>>,
        crate::resident_owner_transfer::Forward<Option<OwnedTracePatternStateRetirement>>,
        crate::resident_owner_transfer::Forward<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<StatelessRetirement>>,
        crate::resident_owner_transfer::Inverse<Option<SelectedCallTraceRetirement>>,
        crate::resident_owner_transfer::Inverse<Option<OwnedTracePatternStateRetirement>>,
        crate::resident_owner_transfer::Inverse<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (stateless_forward, stateless_inverse) =
            <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::prepare(
                &self.stateless,
                scope,
                lease,
            )?;
        let (call_holder_forward, call_holder_inverse) = <Option<SelectedCallTraceRetirement> as crate::resident_owner_transfer::Custody>::prepare(&self.call_holder, scope, lease)?;
        let (owned_trace_pattern_forward, owned_trace_pattern_inverse) = <Option<OwnedTracePatternStateRetirement> as crate::resident_owner_transfer::Custody>::prepare(&self.owned_trace_pattern, scope, lease)?;
        let (owned_build_recipe_forward, owned_build_recipe_inverse) = <Option<(
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
        )> as crate::resident_owner_transfer::Custody>::prepare(
            &self.owned_build_recipe,
            scope,
            lease,
        )?;
        Ok((
            (
                stateless_forward,
                call_holder_forward,
                owned_trace_pattern_forward,
                owned_build_recipe_forward,
            ),
            (
                stateless_inverse,
                call_holder_inverse,
                owned_trace_pattern_inverse,
                owned_build_recipe_inverse,
            ),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let stateless_storage = <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.stateless, scope, lease)?;
        let call_holder_storage = <Option<SelectedCallTraceRetirement> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.call_holder, scope, lease)?;
        let owned_trace_pattern_storage = <Option<OwnedTracePatternStateRetirement> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.owned_trace_pattern, scope, lease)?;
        let owned_build_recipe_storage = <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.owned_build_recipe, scope, lease)?;
        Ok((
            stateless_storage,
            call_holder_storage,
            owned_trace_pattern_storage,
            owned_build_recipe_storage,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.stateless,
            scope,
            lease,
        )?;
        <Option<SelectedCallTraceRetirement> as crate::resident_owner_transfer::Custody>::validate_restore(&source.call_holder, scope, lease)?;
        <Option<OwnedTracePatternStateRetirement> as crate::resident_owner_transfer::Custody>::validate_restore(&source.owned_trace_pattern, scope, lease)?;
        <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::validate_restore(&source.owned_build_recipe, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (
            stateless_storage,
            call_holder_storage,
            owned_trace_pattern_storage,
            owned_build_recipe_storage,
        ) = storage;
        let ResidentTraceRetirement {
            stateless,
            port_sources,
            send_delivery,
            send_payload,
            send_observation,
            detach_cancellation,
            send_source,
            deferred_monitor_messages,
            admissions,
            source,
            incident,
            notification,
            meta_callback,
            call_routes,
            call_holder,
            meta_pattern,
            meta_tracer,
            owned_trace_pattern,
            owned_build_recipe,
            yielding_continuation,
            permission,
            attempt,
        } = self;
        ResidentTraceRetirementOwnerFlight { stateless: <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::withdraw(stateless, stateless_storage), port_sources, send_delivery, send_payload, send_observation, detach_cancellation, send_source, deferred_monitor_messages, admissions, source, incident, notification, meta_callback, call_routes, call_holder: <Option<SelectedCallTraceRetirement> as crate::resident_owner_transfer::Custody>::withdraw(call_holder, call_holder_storage), meta_pattern, meta_tracer, owned_trace_pattern: <Option<OwnedTracePatternStateRetirement> as crate::resident_owner_transfer::Custody>::withdraw(owned_trace_pattern, owned_trace_pattern_storage), owned_build_recipe: <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::withdraw(owned_build_recipe, owned_build_recipe_storage), yielding_continuation, permission, attempt }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (
            stateless_storage,
            call_holder_storage,
            owned_trace_pattern_storage,
            owned_build_recipe_storage,
        ) = storage;
        let ResidentTraceRetirementOwnerFlight {
            stateless,
            port_sources,
            send_delivery,
            send_payload,
            send_observation,
            detach_cancellation,
            send_source,
            deferred_monitor_messages,
            admissions,
            source,
            incident,
            notification,
            meta_callback,
            call_routes,
            call_holder,
            meta_pattern,
            meta_tracer,
            owned_trace_pattern,
            owned_build_recipe,
            yielding_continuation,
            permission,
            attempt,
        } = source;
        ResidentTraceRetirement { stateless: <Option<StatelessRetirement> as crate::resident_owner_transfer::Custody>::restore(stateless, stateless_storage), port_sources, send_delivery, send_payload, send_observation, detach_cancellation, send_source, deferred_monitor_messages, admissions, source, incident, notification, meta_callback, call_routes, call_holder: <Option<SelectedCallTraceRetirement> as crate::resident_owner_transfer::Custody>::restore(call_holder, call_holder_storage), meta_pattern, meta_tracer, owned_trace_pattern: <Option<OwnedTracePatternStateRetirement> as crate::resident_owner_transfer::Custody>::restore(owned_trace_pattern, owned_trace_pattern_storage), owned_build_recipe: <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::restore(owned_build_recipe, owned_build_recipe_storage), yielding_continuation, permission, attempt }
    }
}

pub(crate) struct ResidentYieldingBifOwnerFlight {
    encode_fence: Option<dreamvm_gc::ProcessHeapEncodeFence>,
    continuation: Option<Box<dyn dreamvm_error::YieldingBifContinuation>>,
    roots: ResidentYieldingRootSlab,
    origin: Option<ResidentYieldingBifOrigin>,
    trace_origin: Option<(core::num::NonZeroU64, usize)>,
    match_spec_origin: Option<(core::num::NonZeroU64, usize)>,
    match_spec_diagnostic_origin: Option<(core::num::NonZeroU64, usize, usize)>,
    map_snapshots: crate::resident_owner_transfer::Flight<ResidentYieldingMapSnapshotSlab>,
    semantic_pair: crate::resident_owner_transfer::Flight<ResidentYieldingSemanticPair>,
    portable_hash: crate::resident_owner_transfer::Flight<ResidentYieldingPortableHash>,
    trace_change: crate::resident_owner_transfer::Flight<Option<ResidentYieldingTraceChange>>,
    trace_admission: Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
    trace_admission_retry: Option<dreamvm_code_server::CodePermissionRetry>,
    parked_purpose: crate::resident_owner_transfer::Flight<Option<ResidentYieldingParkedPurpose>>,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for ResidentYieldingBifInner {
    type Flight = ResidentYieldingBifOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<ResidentYieldingMapSnapshotSlab>,
        crate::resident_owner_transfer::Forward<ResidentYieldingSemanticPair>,
        crate::resident_owner_transfer::Forward<ResidentYieldingPortableHash>,
        crate::resident_owner_transfer::Forward<Option<ResidentYieldingTraceChange>>,
        crate::resident_owner_transfer::Forward<Option<ResidentYieldingParkedPurpose>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<ResidentYieldingMapSnapshotSlab>,
        crate::resident_owner_transfer::Inverse<ResidentYieldingSemanticPair>,
        crate::resident_owner_transfer::Inverse<ResidentYieldingPortableHash>,
        crate::resident_owner_transfer::Inverse<Option<ResidentYieldingTraceChange>>,
        crate::resident_owner_transfer::Inverse<Option<ResidentYieldingParkedPurpose>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        if let Some(claim) = self.encode_fence.as_ref() {
            scope
                .validate_encode_fence(lease, self.roots.wrapper_generation(), claim)
                .map_err(|_| {
                    dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Root(
                        dreamvm_term::RegionRootValidationRejection::OwnerStorageMalformed,
                    )
                })?;
        }
        let (map_snapshots_forward, map_snapshots_inverse) =
            <ResidentYieldingMapSnapshotSlab as crate::resident_owner_transfer::Custody>::prepare(
                &self.map_snapshots,
                scope,
                lease,
            )?;
        let (semantic_pair_forward, semantic_pair_inverse) =
            <ResidentYieldingSemanticPair as crate::resident_owner_transfer::Custody>::prepare(
                &self.semantic_pair,
                scope,
                lease,
            )?;
        let (portable_hash_forward, portable_hash_inverse) =
            <ResidentYieldingPortableHash as crate::resident_owner_transfer::Custody>::prepare(
                &self.portable_hash,
                scope,
                lease,
            )?;
        let (trace_change_forward, trace_change_inverse) = <Option<ResidentYieldingTraceChange> as crate::resident_owner_transfer::Custody>::prepare(&self.trace_change, scope, lease)?;
        let (parked_purpose_forward, parked_purpose_inverse) = <Option<
            ResidentYieldingParkedPurpose,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.parked_purpose,
            scope,
            lease,
        )?;
        Ok((
            (
                map_snapshots_forward,
                semantic_pair_forward,
                portable_hash_forward,
                trace_change_forward,
                parked_purpose_forward,
            ),
            (
                map_snapshots_inverse,
                semantic_pair_inverse,
                portable_hash_inverse,
                trace_change_inverse,
                parked_purpose_inverse,
            ),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(claim) = source.encode_fence.as_ref() {
            scope
                .validate_encode_fence(lease, source.roots.wrapper_generation(), claim)
                .map_err(|_| {
                    dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Root(
                        dreamvm_term::RegionRootValidationRejection::OwnerStorageMalformed,
                    )
                })?;
        }
        let map_snapshots_storage = <ResidentYieldingMapSnapshotSlab as crate::resident_owner_transfer::Custody>::prepare_restore(&source.map_snapshots, scope, lease)?;
        let semantic_pair_storage = <ResidentYieldingSemanticPair as crate::resident_owner_transfer::Custody>::prepare_restore(&source.semantic_pair, scope, lease)?;
        let portable_hash_storage = <ResidentYieldingPortableHash as crate::resident_owner_transfer::Custody>::prepare_restore(&source.portable_hash, scope, lease)?;
        let trace_change_storage = <Option<ResidentYieldingTraceChange> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.trace_change, scope, lease)?;
        let parked_purpose_storage = <Option<ResidentYieldingParkedPurpose> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.parked_purpose, scope, lease)?;
        Ok((
            map_snapshots_storage,
            semantic_pair_storage,
            portable_hash_storage,
            trace_change_storage,
            parked_purpose_storage,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(claim) = source.encode_fence.as_ref() {
            scope
                .validate_encode_fence(lease, source.roots.wrapper_generation(), claim)
                .map_err(|_| {
                    dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Root(
                        dreamvm_term::RegionRootValidationRejection::OwnerStorageMalformed,
                    )
                })?;
        }
        <ResidentYieldingMapSnapshotSlab as crate::resident_owner_transfer::Custody>::validate_restore(&source.map_snapshots, scope, lease)?;
        <ResidentYieldingSemanticPair as crate::resident_owner_transfer::Custody>::validate_restore(&source.semantic_pair, scope, lease)?;
        <ResidentYieldingPortableHash as crate::resident_owner_transfer::Custody>::validate_restore(&source.portable_hash, scope, lease)?;
        <Option<ResidentYieldingTraceChange> as crate::resident_owner_transfer::Custody>::validate_restore(&source.trace_change, scope, lease)?;
        <Option<ResidentYieldingParkedPurpose> as crate::resident_owner_transfer::Custody>::validate_restore(&source.parked_purpose, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (
            map_snapshots_storage,
            semantic_pair_storage,
            portable_hash_storage,
            trace_change_storage,
            parked_purpose_storage,
        ) = storage;
        let ResidentYieldingBifInner {
            encode_fence,
            continuation,
            roots,
            origin,
            trace_origin,
            match_spec_origin,
            match_spec_diagnostic_origin,
            map_snapshots,
            semantic_pair,
            portable_hash,
            trace_change,
            trace_admission,
            trace_admission_retry,
            parked_purpose,
            _thread_bound,
        } = self;
        ResidentYieldingBifOwnerFlight { encode_fence, continuation, roots, origin, trace_origin, match_spec_origin, match_spec_diagnostic_origin, map_snapshots: <ResidentYieldingMapSnapshotSlab as crate::resident_owner_transfer::Custody>::withdraw(map_snapshots, map_snapshots_storage), semantic_pair: <ResidentYieldingSemanticPair as crate::resident_owner_transfer::Custody>::withdraw(semantic_pair, semantic_pair_storage), portable_hash: <ResidentYieldingPortableHash as crate::resident_owner_transfer::Custody>::withdraw(portable_hash, portable_hash_storage), trace_change: <Option<ResidentYieldingTraceChange> as crate::resident_owner_transfer::Custody>::withdraw(trace_change, trace_change_storage), trace_admission, trace_admission_retry, parked_purpose: <Option<ResidentYieldingParkedPurpose> as crate::resident_owner_transfer::Custody>::withdraw(parked_purpose, parked_purpose_storage), _thread_bound: () }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (
            map_snapshots_storage,
            semantic_pair_storage,
            portable_hash_storage,
            trace_change_storage,
            parked_purpose_storage,
        ) = storage;
        let ResidentYieldingBifOwnerFlight {
            encode_fence,
            continuation,
            roots,
            origin,
            trace_origin,
            match_spec_origin,
            match_spec_diagnostic_origin,
            map_snapshots,
            semantic_pair,
            portable_hash,
            trace_change,
            trace_admission,
            trace_admission_retry,
            parked_purpose,
            _thread_bound,
        } = source;
        ResidentYieldingBifInner { encode_fence, continuation, roots, origin, trace_origin, match_spec_origin, match_spec_diagnostic_origin, map_snapshots: <ResidentYieldingMapSnapshotSlab as crate::resident_owner_transfer::Custody>::restore(map_snapshots, map_snapshots_storage), semantic_pair: <ResidentYieldingSemanticPair as crate::resident_owner_transfer::Custody>::restore(semantic_pair, semantic_pair_storage), portable_hash: <ResidentYieldingPortableHash as crate::resident_owner_transfer::Custody>::restore(portable_hash, portable_hash_storage), trace_change: <Option<ResidentYieldingTraceChange> as crate::resident_owner_transfer::Custody>::restore(trace_change, trace_change_storage), trace_admission, trace_admission_retry, parked_purpose: <Option<ResidentYieldingParkedPurpose> as crate::resident_owner_transfer::Custody>::restore(parked_purpose, parked_purpose_storage), _thread_bound: core::marker::PhantomData }
    }
}

pub(crate) struct ResidentYieldingMapSnapshotSlabOwnerFlight {
    wrapper_generation: core::num::NonZeroU64,
    slots: crate::resident_owner_transfer::Flight<Vec<ResidentYieldingMapSnapshotSlot>>,
}

impl crate::resident_owner_transfer::Custody for ResidentYieldingMapSnapshotSlab {
    type Flight = ResidentYieldingMapSnapshotSlabOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<Vec<ResidentYieldingMapSnapshotSlot>>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<Vec<ResidentYieldingMapSnapshotSlot>>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (slots_forward, slots_inverse) = <Vec<ResidentYieldingMapSnapshotSlot> as crate::resident_owner_transfer::Custody>::prepare(&self.slots, scope, lease)?;
        Ok(((slots_forward,), (slots_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let slots_storage = <Vec<ResidentYieldingMapSnapshotSlot> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.slots, scope, lease)?;
        Ok((slots_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Vec<ResidentYieldingMapSnapshotSlot> as crate::resident_owner_transfer::Custody>::validate_restore(&source.slots, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (slots_storage,) = storage;
        let ResidentYieldingMapSnapshotSlab {
            wrapper_generation,
            slots,
        } = self;
        ResidentYieldingMapSnapshotSlabOwnerFlight { wrapper_generation, slots: <Vec<ResidentYieldingMapSnapshotSlot> as crate::resident_owner_transfer::Custody>::withdraw(slots, slots_storage) }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (slots_storage,) = storage;
        let ResidentYieldingMapSnapshotSlabOwnerFlight {
            wrapper_generation,
            slots,
        } = source;
        ResidentYieldingMapSnapshotSlab { wrapper_generation, slots: <Vec<ResidentYieldingMapSnapshotSlot> as crate::resident_owner_transfer::Custody>::restore(slots, slots_storage) }
    }
}

pub(crate) struct ResidentYieldingMapSnapshotSlotOwnerFlight {
    generation: core::num::NonZeroU64,
    map: Option<dreamvm_error::YieldingRootId>,
    direction: dreamvm_error::YieldingMapSnapshotDirection,
    role: dreamvm_error::YieldingMapSnapshotRole,
    position: usize,
    order: dreamvm_term::PreparedResidentMapSnapshotOrder,
    semantic_roots: Vec<ProcessWord>,
    semantic_root_admission: Option<usize>,
    semantics: crate::resident_owner_transfer::Flight<PreparedMapUpdateCandidateSemanticWorkspace>,
    ready_entry: Option<dreamvm_term::PreparedResidentMapSnapshotEntry>,
    ready_has_more: Option<bool>,
    postcollection_source_category_ordinal: Option<usize>,
}

impl crate::resident_owner_transfer::Custody for ResidentYieldingMapSnapshotSlot {
    type Flight = ResidentYieldingMapSnapshotSlotOwnerFlight;

    type Forward =
        (crate::resident_owner_transfer::Forward<PreparedMapUpdateCandidateSemanticWorkspace>,);

    type Inverse =
        (crate::resident_owner_transfer::Inverse<PreparedMapUpdateCandidateSemanticWorkspace>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (semantics_forward, semantics_inverse) = <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::prepare(&self.semantics, scope, lease)?;
        Ok(((semantics_forward,), (semantics_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let semantics_storage = <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::prepare_restore(&source.semantics, scope, lease)?;
        Ok((semantics_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::validate_restore(&source.semantics, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (semantics_storage,) = storage;
        let ResidentYieldingMapSnapshotSlot {
            generation,
            map,
            direction,
            role,
            position,
            order,
            semantic_roots,
            semantic_root_admission,
            semantics,
            ready_entry,
            ready_has_more,
            postcollection_source_category_ordinal,
        } = self;
        ResidentYieldingMapSnapshotSlotOwnerFlight { generation, map, direction, role, position, order, semantic_roots, semantic_root_admission, semantics: <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::withdraw(semantics, semantics_storage), ready_entry, ready_has_more, postcollection_source_category_ordinal }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (semantics_storage,) = storage;
        let ResidentYieldingMapSnapshotSlotOwnerFlight {
            generation,
            map,
            direction,
            role,
            position,
            order,
            semantic_roots,
            semantic_root_admission,
            semantics,
            ready_entry,
            ready_has_more,
            postcollection_source_category_ordinal,
        } = source;
        ResidentYieldingMapSnapshotSlot { generation, map, direction, role, position, order, semantic_roots, semantic_root_admission, semantics: <PreparedMapUpdateCandidateSemanticWorkspace as crate::resident_owner_transfer::Custody>::restore(semantics, semantics_storage), ready_entry, ready_has_more, postcollection_source_category_ordinal }
    }
}

pub(crate) struct ResidentYieldingPortableHashOwnerFlight {
    identity: Option<(
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingPortableHashAlgorithm,
    )>,
    session:
        crate::resident_owner_transfer::Flight<Option<dreamvm_term::RegionSetPortableHashSession>>,
    semantic_root_admission: bool,
}

impl crate::resident_owner_transfer::Custody for ResidentYieldingPortableHash {
    type Flight = ResidentYieldingPortableHashOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<dreamvm_term::RegionSetPortableHashSession>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<dreamvm_term::RegionSetPortableHashSession>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (session_forward, session_inverse) = <Option<
            dreamvm_term::RegionSetPortableHashSession,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.session, scope, lease
        )?;
        Ok(((session_forward,), (session_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let session_storage = <Option<dreamvm_term::RegionSetPortableHashSession> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.session, scope, lease)?;
        Ok((session_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<dreamvm_term::RegionSetPortableHashSession> as crate::resident_owner_transfer::Custody>::validate_restore(&source.session, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (session_storage,) = storage;
        let ResidentYieldingPortableHash {
            identity,
            session,
            semantic_root_admission,
        } = self;
        ResidentYieldingPortableHashOwnerFlight { identity, session: <Option<dreamvm_term::RegionSetPortableHashSession> as crate::resident_owner_transfer::Custody>::withdraw(session, session_storage), semantic_root_admission }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (session_storage,) = storage;
        let ResidentYieldingPortableHashOwnerFlight {
            identity,
            session,
            semantic_root_admission,
        } = source;
        ResidentYieldingPortableHash { identity, session: <Option<dreamvm_term::RegionSetPortableHashSession> as crate::resident_owner_transfer::Custody>::restore(session, session_storage), semantic_root_admission }
    }
}

pub(crate) type ResidentYieldingSemanticPairOwnerFlight =
    dreamvm_process::yielding_roots::ResidentYieldingSemanticPairOwnerFlight;

impl crate::resident_owner_transfer::Custody for ResidentYieldingSemanticPair {
    type Flight = ResidentYieldingSemanticPairOwnerFlight;

    type Forward = (dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,);

    type Inverse = (dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (forward, inverse) = self.prepare_owner_transfer_storage(scope, lease)?;
        Ok(((forward,), (inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok((source.prepare_owner_restore_storage(scope, lease)?,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(scope, lease)
    }

    fn withdraw(self, (storage,): Self::Forward) -> Self::Flight {
        self.into_prepared_owner_transfer(storage)
    }

    fn restore(source: Self::Flight, (storage,): Self::Inverse) -> Self {
        source.into_prepared_owner_restore(storage)
    }
}

pub(crate) struct ResidentYieldingTraceChangeOwnerFlight {
    target: crate::resident_owner_transfer::Flight<PreparedYieldingBuildTarget>,
    returned: dreamvm_error::YieldingRootId,
    unchanged: Option<dreamvm_error::YieldingRootId>,
    continuation: ResidentYieldingTraceChangePurpose,
}

impl crate::resident_owner_transfer::Custody for ResidentYieldingTraceChange {
    type Flight = ResidentYieldingTraceChangeOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<PreparedYieldingBuildTarget>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<PreparedYieldingBuildTarget>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (target_forward, target_inverse) =
            <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::prepare(
                &self.target,
                scope,
                lease,
            )?;
        Ok(((target_forward,), (target_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.target,
            scope,
            lease,
        )?;
        Ok(((),))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.target,
            scope,
            lease,
        )?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (target_storage,) = storage;
        let ResidentYieldingTraceChange {
            target,
            returned,
            unchanged,
            continuation,
        } = self;
        ResidentYieldingTraceChangeOwnerFlight {
            target:
                <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::withdraw(
                    target,
                    target_storage,
                ),
            returned,
            unchanged,
            continuation,
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (target_storage,) = storage;
        let ResidentYieldingTraceChangeOwnerFlight {
            target,
            returned,
            unchanged,
            continuation,
        } = source;
        ResidentYieldingTraceChange {
            target:
                <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::restore(
                    target,
                    target_storage,
                ),
            returned,
            unchanged,
            continuation,
        }
    }
}

pub(crate) struct SelectedCallTraceEvaluationHolderOwnerFlight {
    purpose: SelectedCallTracePurpose,
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    provider_generation: u64,
    tracee: Pid,
    module: Atom,
    function: Atom,
    arity: u32,
    routes: Vec<dreamvm_trace::registry::SelectedCallTraceRoute>,
    supports_exception_trace: bool,
    include_global: bool,
    tail_call: bool,
    caller_mfa: Option<(Atom, Atom, u32)>,
    process_dump: Vec<u8>,
    caller_line: Option<ResidentStacktraceFrame>,
    stack_frames: Vec<ResidentStacktraceFrame>,
    next_route: usize,
    workspace: Option<SelectedTraceMatchEvaluationWorkspace>,
    pending_emission: Option<SelectedCallTracePendingEmission>,
    meta_callback: Option<Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>>,
    meta_probe_accepted: bool,
    armed_return_trace: Option<ReturnAttachmentBox>,
    arguments_source: crate::resident_owner_transfer::Flight<Option<SelectedCallTraceSource>>,
    exact_inputs:
        crate::resident_owner_transfer::Flight<Option<selected_call_trace::SourceRequest>>,
    source_cache: selected_call_trace::SourceCache,
    expression_result: Option<dreamvm_term::OwnedTerm>,
    primitive: crate::resident_owner_transfer::Flight<Option<SelectedCallTracePrimitive>>,
}

impl crate::resident_owner_transfer::Custody for SelectedCallTraceEvaluationHolder {
    type Flight = SelectedCallTraceEvaluationHolderOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<SelectedCallTraceSource>>,
        crate::resident_owner_transfer::Forward<Option<selected_call_trace::SourceRequest>>,
        crate::resident_owner_transfer::Forward<Option<SelectedCallTracePrimitive>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<SelectedCallTraceSource>>,
        crate::resident_owner_transfer::Inverse<Option<selected_call_trace::SourceRequest>>,
        crate::resident_owner_transfer::Inverse<Option<SelectedCallTracePrimitive>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (arguments_source_forward, arguments_source_inverse) =
            <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::prepare(
                &self.arguments_source,
                scope,
                lease,
            )?;
        let (exact_inputs_forward, exact_inputs_inverse) = <Option<
            selected_call_trace::SourceRequest,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.exact_inputs, scope, lease
        )?;
        let (primitive_forward, primitive_inverse) = <Option<SelectedCallTracePrimitive> as crate::resident_owner_transfer::Custody>::prepare(&self.primitive, scope, lease)?;
        Ok((
            (
                arguments_source_forward,
                exact_inputs_forward,
                primitive_forward,
            ),
            (
                arguments_source_inverse,
                exact_inputs_inverse,
                primitive_inverse,
            ),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let arguments_source_storage = <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.arguments_source, scope, lease)?;
        let exact_inputs_storage = <Option<selected_call_trace::SourceRequest> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.exact_inputs, scope, lease)?;
        let primitive_storage = <Option<SelectedCallTracePrimitive> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.primitive, scope, lease)?;
        Ok((
            arguments_source_storage,
            exact_inputs_storage,
            primitive_storage,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::validate_restore(&source.arguments_source, scope, lease)?;
        <Option<selected_call_trace::SourceRequest> as crate::resident_owner_transfer::Custody>::validate_restore(&source.exact_inputs, scope, lease)?;
        <Option<SelectedCallTracePrimitive> as crate::resident_owner_transfer::Custody>::validate_restore(&source.primitive, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (arguments_source_storage, exact_inputs_storage, primitive_storage) = storage;
        let SelectedCallTraceEvaluationHolder {
            purpose,
            generation,
            resume_ip,
            provider_generation,
            tracee,
            module,
            function,
            arity,
            routes,
            supports_exception_trace,
            include_global,
            tail_call,
            caller_mfa,
            process_dump,
            caller_line,
            stack_frames,
            next_route,
            workspace,
            pending_emission,
            meta_callback,
            meta_probe_accepted,
            armed_return_trace,
            arguments_source,
            exact_inputs,
            source_cache,
            expression_result,
            primitive,
        } = self;
        SelectedCallTraceEvaluationHolderOwnerFlight { purpose, generation, resume_ip, provider_generation, tracee, module, function, arity, routes, supports_exception_trace, include_global, tail_call, caller_mfa, process_dump, caller_line, stack_frames, next_route, workspace, pending_emission, meta_callback, meta_probe_accepted, armed_return_trace, arguments_source: <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::withdraw(arguments_source, arguments_source_storage), exact_inputs: <Option<selected_call_trace::SourceRequest> as crate::resident_owner_transfer::Custody>::withdraw(exact_inputs, exact_inputs_storage), source_cache, expression_result, primitive: <Option<SelectedCallTracePrimitive> as crate::resident_owner_transfer::Custody>::withdraw(primitive, primitive_storage) }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (arguments_source_storage, exact_inputs_storage, primitive_storage) = storage;
        let SelectedCallTraceEvaluationHolderOwnerFlight {
            purpose,
            generation,
            resume_ip,
            provider_generation,
            tracee,
            module,
            function,
            arity,
            routes,
            supports_exception_trace,
            include_global,
            tail_call,
            caller_mfa,
            process_dump,
            caller_line,
            stack_frames,
            next_route,
            workspace,
            pending_emission,
            meta_callback,
            meta_probe_accepted,
            armed_return_trace,
            arguments_source,
            exact_inputs,
            source_cache,
            expression_result,
            primitive,
        } = source;
        SelectedCallTraceEvaluationHolder { purpose, generation, resume_ip, provider_generation, tracee, module, function, arity, routes, supports_exception_trace, include_global, tail_call, caller_mfa, process_dump, caller_line, stack_frames, next_route, workspace, pending_emission, meta_callback, meta_probe_accepted, armed_return_trace, arguments_source: <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::restore(arguments_source, arguments_source_storage), exact_inputs: <Option<selected_call_trace::SourceRequest> as crate::resident_owner_transfer::Custody>::restore(exact_inputs, exact_inputs_storage), source_cache, expression_result, primitive: <Option<SelectedCallTracePrimitive> as crate::resident_owner_transfer::Custody>::restore(primitive, primitive_storage) }
    }
}

pub(crate) struct SelectedCallTraceEvaluationOwnerOwnerFlight(
    crate::resident_owner_transfer::Flight<Vec<SelectedCallTraceEvaluationHolder>>,
);

impl crate::resident_owner_transfer::Custody for SelectedCallTraceEvaluationOwner {
    type Flight = SelectedCallTraceEvaluationOwnerOwnerFlight;

    type Forward =
        (crate::resident_owner_transfer::Forward<Vec<SelectedCallTraceEvaluationHolder>>,);

    type Inverse =
        (crate::resident_owner_transfer::Inverse<Vec<SelectedCallTraceEvaluationHolder>>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (f0_forward, f0_inverse) = <Vec<SelectedCallTraceEvaluationHolder> as crate::resident_owner_transfer::Custody>::prepare(&self.0, scope, lease)?;
        Ok(((f0_forward,), (f0_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let f0_storage = <Vec<SelectedCallTraceEvaluationHolder> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.0, scope, lease)?;
        Ok((f0_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Vec<SelectedCallTraceEvaluationHolder> as crate::resident_owner_transfer::Custody>::validate_restore(&source.0, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (f0_storage,) = storage;
        let SelectedCallTraceEvaluationOwner(f0) = self;
        SelectedCallTraceEvaluationOwnerOwnerFlight(<Vec<SelectedCallTraceEvaluationHolder> as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (f0_storage,) = storage;
        let SelectedCallTraceEvaluationOwnerOwnerFlight(f0) = source;
        SelectedCallTraceEvaluationOwner(<Vec<SelectedCallTraceEvaluationHolder> as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
    }
}

pub(crate) struct SelectedCallTracePrimitiveOwnerFlight {
    opcode: dreamvm_ets::SelectedTraceCallOpcode,
    sources: Vec<dreamvm_term::OwnedTerm>,
    arguments: Vec<ProcessWord>,
    next: usize,
    invoked: bool,
    once_plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    scalar_result: Option<SelectedCallTraceScalarResult>,
    result: crate::resident_owner_transfer::Flight<Option<SelectedCallTraceSource>>,
}

impl crate::resident_owner_transfer::Custody for SelectedCallTracePrimitive {
    type Flight = SelectedCallTracePrimitiveOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
        crate::resident_owner_transfer::Forward<Option<SelectedCallTraceSource>>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
        crate::resident_owner_transfer::Inverse<Option<SelectedCallTraceSource>>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (once_plan_forward, once_plan_inverse) =
            <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(
                &self.once_plan,
                scope,
                lease,
            )?;
        let (result_forward, result_inverse) =
            <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::prepare(
                &self.result,
                scope,
                lease,
            )?;
        Ok((
            (once_plan_forward, result_forward),
            (once_plan_inverse, result_inverse),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let once_plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.once_plan, scope, lease)?;
        let result_storage = <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.result, scope, lease)?;
        Ok((once_plan_storage, result_storage))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.once_plan, scope, lease)?;
        <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::validate_restore(&source.result, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (once_plan_storage, result_storage) = storage;
        let SelectedCallTracePrimitive {
            opcode,
            sources,
            arguments,
            next,
            invoked,
            once_plan,
            scalar_result,
            result,
        } = self;
        SelectedCallTracePrimitiveOwnerFlight { opcode, sources, arguments, next, invoked, once_plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(once_plan, once_plan_storage), scalar_result, result: <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::withdraw(result, result_storage) }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (once_plan_storage, result_storage) = storage;
        let SelectedCallTracePrimitiveOwnerFlight {
            opcode,
            sources,
            arguments,
            next,
            invoked,
            once_plan,
            scalar_result,
            result,
        } = source;
        SelectedCallTracePrimitive { opcode, sources, arguments, next, invoked, once_plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(once_plan, once_plan_storage), scalar_result, result: <Option<SelectedCallTraceSource> as crate::resident_owner_transfer::Custody>::restore(result, result_storage) }
    }
}

pub(crate) struct SelectedCallTraceRetirementOwnerFlight(
    crate::resident_owner_transfer::Flight<SelectedCallTraceEvaluationOwner>,
);

impl crate::resident_owner_transfer::Custody for SelectedCallTraceRetirement {
    type Flight = SelectedCallTraceRetirementOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<SelectedCallTraceEvaluationOwner>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<SelectedCallTraceEvaluationOwner>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (f0_forward, f0_inverse) =
            <SelectedCallTraceEvaluationOwner as crate::resident_owner_transfer::Custody>::prepare(
                &self.0, scope, lease,
            )?;
        Ok(((f0_forward,), (f0_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let f0_storage = <SelectedCallTraceEvaluationOwner as crate::resident_owner_transfer::Custody>::prepare_restore(&source.0, scope, lease)?;
        Ok((f0_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <SelectedCallTraceEvaluationOwner as crate::resident_owner_transfer::Custody>::validate_restore(&source.0, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (f0_storage,) = storage;
        let SelectedCallTraceRetirement(f0) = self;
        SelectedCallTraceRetirementOwnerFlight(
            <SelectedCallTraceEvaluationOwner as crate::resident_owner_transfer::Custody>::withdraw(
                f0, f0_storage,
            ),
        )
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (f0_storage,) = storage;
        let SelectedCallTraceRetirementOwnerFlight(f0) = source;
        SelectedCallTraceRetirement(
            <SelectedCallTraceEvaluationOwner as crate::resident_owner_transfer::Custody>::restore(
                f0, f0_storage,
            ),
        )
    }
}

pub(crate) struct SelectedSendHolderOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    site: SelectedSendSite,
    target: SelectedSendTarget,
    routes: Vec<dreamvm_trace::registry::SelectedMessageTraceRoute>,
    detach: crate::resident_owner_transfer::Flight<
        Option<dreamvm_process::ResidentSendSourceDetachSession>,
    >,
    owned_send_preparation: crate::resident_owner_transfer::Flight<
        Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation>,
    >,
    badarg_prepared: bool,
    copy_settled: bool,
    copy_acceptance: Option<dreamvm_process::PreparedResidentSendCopyAcceptance>,
    copy_token_accepted: bool,
    saved_call_recorded: bool,
    copy_retirement: Vec<(
        dreamvm_process::PreparedResidentSignalDelivery,
        Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    )>,
    policy: SelectedSendPolicy,
}

impl crate::resident_owner_transfer::Custody for SelectedSendHolderInner {
    type Flight = SelectedSendHolderOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<
            Option<dreamvm_process::ResidentSendSourceDetachSession>,
        >,
        crate::resident_owner_transfer::Forward<
            Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation>,
        >,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<
            Option<dreamvm_process::ResidentSendSourceDetachSession>,
        >,
        crate::resident_owner_transfer::Inverse<
            Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation>,
        >,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (detach_forward, detach_inverse) = <Option<
            dreamvm_process::ResidentSendSourceDetachSession,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.detach, scope, lease
        )?;
        let (owned_forward, owned_inverse) = <Option<
            dreamvm_gc::ProcessSelectedOwnedSendPreparation,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.owned_send_preparation,
            scope,
            lease,
        )?;
        Ok((
            (detach_forward, owned_forward),
            (detach_inverse, owned_inverse),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let detach_storage = <Option<dreamvm_process::ResidentSendSourceDetachSession> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.detach, scope, lease)?;
        let owned_storage = <Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.owned_send_preparation, scope, lease)?;
        Ok((detach_storage, owned_storage))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<dreamvm_process::ResidentSendSourceDetachSession> as crate::resident_owner_transfer::Custody>::validate_restore(&source.detach, scope, lease)?;
        <Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation> as crate::resident_owner_transfer::Custody>::validate_restore(&source.owned_send_preparation, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (detach_storage, owned_storage) = storage;
        let SelectedSendHolderInner {
            generation,
            resume_ip,
            site,
            target,
            routes,
            detach,
            owned_send_preparation,
            badarg_prepared,
            copy_settled,
            copy_acceptance,
            copy_token_accepted,
            saved_call_recorded,
            copy_retirement,
            policy,
        } = self;
        SelectedSendHolderOwnerFlight { generation, resume_ip, site, target, routes, detach: <Option<dreamvm_process::ResidentSendSourceDetachSession> as crate::resident_owner_transfer::Custody>::withdraw(detach, detach_storage), owned_send_preparation: <Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation> as crate::resident_owner_transfer::Custody>::withdraw(owned_send_preparation, owned_storage), badarg_prepared, copy_settled, copy_acceptance, copy_token_accepted, saved_call_recorded, copy_retirement, policy }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (detach_storage, owned_storage) = storage;
        let SelectedSendHolderOwnerFlight {
            generation,
            resume_ip,
            site,
            target,
            routes,
            detach,
            owned_send_preparation,
            badarg_prepared,
            copy_settled,
            copy_acceptance,
            copy_token_accepted,
            saved_call_recorded,
            copy_retirement,
            policy,
        } = source;
        SelectedSendHolderInner { generation, resume_ip, site, target, routes, detach: <Option<dreamvm_process::ResidentSendSourceDetachSession> as crate::resident_owner_transfer::Custody>::restore(detach, detach_storage), owned_send_preparation: <Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation> as crate::resident_owner_transfer::Custody>::restore(owned_send_preparation, owned_storage), badarg_prepared, copy_settled, copy_acceptance, copy_token_accepted, saved_call_recorded, copy_retirement, policy }
    }
}

pub(crate) struct SelectedTracePatternCompileHolderOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    plan: SelectedTracePatternPlan,
    call_cost_paid: bool,
    state: crate::resident_owner_transfer::Flight<SelectedTracePatternCompileState>,
}

impl crate::resident_owner_transfer::Custody for SelectedTracePatternCompileHolder {
    type Flight = SelectedTracePatternCompileHolderOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<SelectedTracePatternCompileState>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<SelectedTracePatternCompileState>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (state_forward, state_inverse) =
            <SelectedTracePatternCompileState as crate::resident_owner_transfer::Custody>::prepare(
                &self.state,
                scope,
                lease,
            )?;
        Ok(((state_forward,), (state_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let state_storage = <SelectedTracePatternCompileState as crate::resident_owner_transfer::Custody>::prepare_restore(&source.state, scope, lease)?;
        Ok((state_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <SelectedTracePatternCompileState as crate::resident_owner_transfer::Custody>::validate_restore(&source.state, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (state_storage,) = storage;
        let SelectedTracePatternCompileHolder {
            generation,
            resume_ip,
            plan,
            call_cost_paid,
            state,
        } = self;
        SelectedTracePatternCompileHolderOwnerFlight { generation, resume_ip, plan, call_cost_paid, state: <SelectedTracePatternCompileState as crate::resident_owner_transfer::Custody>::withdraw(state, state_storage) }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (state_storage,) = storage;
        let SelectedTracePatternCompileHolderOwnerFlight {
            generation,
            resume_ip,
            plan,
            call_cost_paid,
            state,
        } = source;
        SelectedTracePatternCompileHolder { generation, resume_ip, plan, call_cost_paid, state: <SelectedTracePatternCompileState as crate::resident_owner_transfer::Custody>::restore(state, state_storage) }
    }
}

pub(crate) struct SelectedTracePatternCompileOwnerOwnerFlight {
    live: crate::resident_owner_transfer::Flight<Vec<SelectedTracePatternCompileHolder>>,
}

impl crate::resident_owner_transfer::Custody for SelectedTracePatternCompileOwner {
    type Flight = SelectedTracePatternCompileOwnerOwnerFlight;

    type Forward = crate::resident_owner_transfer::Forward<Vec<SelectedTracePatternCompileHolder>>;

    type Inverse = crate::resident_owner_transfer::Inverse<Vec<SelectedTracePatternCompileHolder>>;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Vec<SelectedTracePatternCompileHolder> as crate::resident_owner_transfer::Custody>::prepare(
            &self.live, scope, lease,
        )
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Vec<SelectedTracePatternCompileHolder> as crate::resident_owner_transfer::Custody>::prepare_restore(
            &source.live, scope, lease,
        )
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Vec<SelectedTracePatternCompileHolder> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.live, scope, lease,
        )
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let SelectedTracePatternCompileOwner { live } = self;
        SelectedTracePatternCompileOwnerOwnerFlight {
            live: <Vec<SelectedTracePatternCompileHolder> as crate::resident_owner_transfer::Custody>::withdraw(live, storage),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let SelectedTracePatternCompileOwnerOwnerFlight { live } = source;
        SelectedTracePatternCompileOwner {
            live: <Vec<SelectedTracePatternCompileHolder> as crate::resident_owner_transfer::Custody>::restore(live, storage),
        }
    }
}

pub(crate) enum OwnedTracePatternStateRetirementOwnerFlight {
    Holder(crate::resident_owner_transfer::Flight<SelectedTracePatternCompileOwner>),
}

pub(crate) enum OwnedTracePatternStateRetirementOwnerForwardStorage {
    Holder {
        f0: crate::resident_owner_transfer::Forward<SelectedTracePatternCompileOwner>,
    },
}

pub(crate) enum OwnedTracePatternStateRetirementOwnerInverseStorage {
    Holder {
        f0: crate::resident_owner_transfer::Inverse<SelectedTracePatternCompileOwner>,
    },
}

impl crate::resident_owner_transfer::Custody for OwnedTracePatternStateRetirement {
    type Flight = OwnedTracePatternStateRetirementOwnerFlight;

    type Forward = OwnedTracePatternStateRetirementOwnerForwardStorage;

    type Inverse = OwnedTracePatternStateRetirementOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            OwnedTracePatternStateRetirement::Holder(f0) => {
                let (f0_forward, f0_inverse) = <SelectedTracePatternCompileOwner as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    OwnedTracePatternStateRetirementOwnerForwardStorage::Holder { f0: f0_forward },
                    OwnedTracePatternStateRetirementOwnerInverseStorage::Holder { f0: f0_inverse },
                ))
            }
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            OwnedTracePatternStateRetirementOwnerFlight::Holder(f0) => {
                let f0_storage = <SelectedTracePatternCompileOwner as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(OwnedTracePatternStateRetirementOwnerInverseStorage::Holder { f0: f0_storage })
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            OwnedTracePatternStateRetirementOwnerFlight::Holder(f0) => {
                <SelectedTracePatternCompileOwner as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (OwnedTracePatternStateRetirement::Holder(f0), OwnedTracePatternStateRetirementOwnerForwardStorage::Holder { f0: f0_storage }) => {
                OwnedTracePatternStateRetirementOwnerFlight::Holder(<SelectedTracePatternCompileOwner as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (OwnedTracePatternStateRetirementOwnerFlight::Holder(f0), OwnedTracePatternStateRetirementOwnerInverseStorage::Holder { f0: f0_storage }) => {
                OwnedTracePatternStateRetirement::Holder(<SelectedTracePatternCompileOwner as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum ResidentCodeMutationRetirementOwnerFlight {
    Stateless(crate::resident_owner_transfer::Flight<StatelessRetirement>),
    PortSources(dreamvm_port::SelectedPortRetirement),
    SendDelivery(
        Vec<(
            dreamvm_process::PreparedResidentSignalDelivery,
            Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
        )>,
    ),
    SendPayload(Vec<dreamvm_process::ResidentOwnedSendPayload>),
    SendObservation(Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>),
    DetachCancellation(dreamvm_gc::ProcessOwnedTermCohortDetachCancellation),
    SendSource(Vec<dreamvm_process::ResidentSendSourceRetirement>),
    TraceAdmission(Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>),
    TraceCleanup(crate::resident_owner_transfer::Flight<ResidentTraceRetirement>),
    MetaCallback(Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>),
    CallTraceRoutes(Vec<dreamvm_trace::registry::SelectedCallTraceRoute>),
    CallTraceHolder(crate::resident_owner_transfer::Flight<SelectedCallTraceRetirement>),
    MetaPattern(dreamvm_trace::registry::MetaPattern),
    MetaTracer(dreamvm_trace::registry::MetaTracer),
    OwnedBuildRecipe(
        Vec<OwnedTerm>,
        crate::resident_owner_transfer::Flight<PreparedTermBuildPlan>,
    ),
    OwnedTracePatternState(
        crate::resident_owner_transfer::Flight<OwnedTracePatternStateRetirement>,
    ),
    InitNotification(ResidentInitNotificationRetirement),
    Incident(Box<dyn std::any::Any + Send>),
    Permission(dreamvm_code_server::CodePermission),
    Attempt {
        attempt: dreamvm_code_server::ModuleNifLoadAttempt,
        rollback: Option<std::sync::Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>>,
    },
}

pub(crate) enum ResidentCodeMutationRetirementOwnerForwardStorage {
    Stateless {
        f0: crate::resident_owner_transfer::Forward<StatelessRetirement>,
    },
    PortSources {},
    SendDelivery {},
    SendPayload {},
    SendObservation {},
    DetachCancellation {},
    SendSource {},
    TraceAdmission {},
    TraceCleanup {
        f0: crate::resident_owner_transfer::Forward<ResidentTraceRetirement>,
    },
    MetaCallback {},
    CallTraceRoutes {},
    CallTraceHolder {
        f0: crate::resident_owner_transfer::Forward<SelectedCallTraceRetirement>,
    },
    MetaPattern {},
    MetaTracer {},
    OwnedBuildRecipe {
        f1: crate::resident_owner_transfer::Forward<PreparedTermBuildPlan>,
    },
    OwnedTracePatternState {
        f0: crate::resident_owner_transfer::Forward<OwnedTracePatternStateRetirement>,
    },
    InitNotification {},
    Incident {},
    Permission {},
    Attempt {},
}

pub(crate) enum ResidentCodeMutationRetirementOwnerInverseStorage {
    Stateless {
        f0: crate::resident_owner_transfer::Inverse<StatelessRetirement>,
    },
    PortSources {},
    SendDelivery {},
    SendPayload {},
    SendObservation {},
    DetachCancellation {},
    SendSource {},
    TraceAdmission {},
    TraceCleanup {
        f0: crate::resident_owner_transfer::Inverse<ResidentTraceRetirement>,
    },
    MetaCallback {},
    CallTraceRoutes {},
    CallTraceHolder {
        f0: crate::resident_owner_transfer::Inverse<SelectedCallTraceRetirement>,
    },
    MetaPattern {},
    MetaTracer {},
    OwnedBuildRecipe {
        f1: crate::resident_owner_transfer::Inverse<PreparedTermBuildPlan>,
    },
    OwnedTracePatternState {
        f0: crate::resident_owner_transfer::Inverse<OwnedTracePatternStateRetirement>,
    },
    InitNotification {},
    Incident {},
    Permission {},
    Attempt {},
}

impl crate::resident_owner_transfer::Custody for ResidentCodeMutationRetirement {
    type Flight = ResidentCodeMutationRetirementOwnerFlight;

    type Forward = ResidentCodeMutationRetirementOwnerForwardStorage;

    type Inverse = ResidentCodeMutationRetirementOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentCodeMutationRetirement::Stateless(f0) => {
                let (f0_forward, f0_inverse) =
                    <StatelessRetirement as crate::resident_owner_transfer::Custody>::prepare(
                        f0, scope, lease,
                    )?;
                Ok((
                    ResidentCodeMutationRetirementOwnerForwardStorage::Stateless { f0: f0_forward },
                    ResidentCodeMutationRetirementOwnerInverseStorage::Stateless { f0: f0_inverse },
                ))
            }
            ResidentCodeMutationRetirement::PortSources(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::PortSources {},
                ResidentCodeMutationRetirementOwnerInverseStorage::PortSources {},
            )),
            ResidentCodeMutationRetirement::SendObservation(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::SendObservation {},
                ResidentCodeMutationRetirementOwnerInverseStorage::SendObservation {},
            )),
            ResidentCodeMutationRetirement::SendPayload(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::SendPayload {},
                ResidentCodeMutationRetirementOwnerInverseStorage::SendPayload {},
            )),
            ResidentCodeMutationRetirement::SendDelivery(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::SendDelivery {},
                ResidentCodeMutationRetirementOwnerInverseStorage::SendDelivery {},
            )),
            ResidentCodeMutationRetirement::SendSource(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::SendSource {},
                ResidentCodeMutationRetirementOwnerInverseStorage::SendSource {},
            )),
            ResidentCodeMutationRetirement::DetachCancellation(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::DetachCancellation {},
                ResidentCodeMutationRetirementOwnerInverseStorage::DetachCancellation {},
            )),
            ResidentCodeMutationRetirement::TraceAdmission(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::TraceAdmission {},
                ResidentCodeMutationRetirementOwnerInverseStorage::TraceAdmission {},
            )),
            ResidentCodeMutationRetirement::TraceCleanup(f0) => {
                let (f0_forward, f0_inverse) =
                    <ResidentTraceRetirement as crate::resident_owner_transfer::Custody>::prepare(
                        f0, scope, lease,
                    )?;
                Ok((
                    ResidentCodeMutationRetirementOwnerForwardStorage::TraceCleanup {
                        f0: f0_forward,
                    },
                    ResidentCodeMutationRetirementOwnerInverseStorage::TraceCleanup {
                        f0: f0_inverse,
                    },
                ))
            }
            ResidentCodeMutationRetirement::MetaCallback(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::MetaCallback {},
                ResidentCodeMutationRetirementOwnerInverseStorage::MetaCallback {},
            )),
            ResidentCodeMutationRetirement::CallTraceRoutes(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::CallTraceRoutes {},
                ResidentCodeMutationRetirementOwnerInverseStorage::CallTraceRoutes {},
            )),
            ResidentCodeMutationRetirement::CallTraceHolder(f0) => {
                let (f0_forward, f0_inverse) = <SelectedCallTraceRetirement as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    ResidentCodeMutationRetirementOwnerForwardStorage::CallTraceHolder {
                        f0: f0_forward,
                    },
                    ResidentCodeMutationRetirementOwnerInverseStorage::CallTraceHolder {
                        f0: f0_inverse,
                    },
                ))
            }
            ResidentCodeMutationRetirement::MetaPattern(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::MetaPattern {},
                ResidentCodeMutationRetirementOwnerInverseStorage::MetaPattern {},
            )),
            ResidentCodeMutationRetirement::MetaTracer(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::MetaTracer {},
                ResidentCodeMutationRetirementOwnerInverseStorage::MetaTracer {},
            )),
            ResidentCodeMutationRetirement::OwnedBuildRecipe(_, f1) => {
                let (f1_forward, f1_inverse) =
                    <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::prepare(
                        f1, scope, lease,
                    )?;
                Ok((
                    ResidentCodeMutationRetirementOwnerForwardStorage::OwnedBuildRecipe {
                        f1: f1_forward,
                    },
                    ResidentCodeMutationRetirementOwnerInverseStorage::OwnedBuildRecipe {
                        f1: f1_inverse,
                    },
                ))
            }
            ResidentCodeMutationRetirement::OwnedTracePatternState(f0) => {
                let (f0_forward, f0_inverse) = <OwnedTracePatternStateRetirement as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    ResidentCodeMutationRetirementOwnerForwardStorage::OwnedTracePatternState {
                        f0: f0_forward,
                    },
                    ResidentCodeMutationRetirementOwnerInverseStorage::OwnedTracePatternState {
                        f0: f0_inverse,
                    },
                ))
            }
            ResidentCodeMutationRetirement::InitNotification(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::InitNotification {},
                ResidentCodeMutationRetirementOwnerInverseStorage::InitNotification {},
            )),
            ResidentCodeMutationRetirement::Incident(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::Incident {},
                ResidentCodeMutationRetirementOwnerInverseStorage::Incident {},
            )),
            ResidentCodeMutationRetirement::Permission(_) => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::Permission {},
                ResidentCodeMutationRetirementOwnerInverseStorage::Permission {},
            )),
            ResidentCodeMutationRetirement::Attempt { .. } => Ok((
                ResidentCodeMutationRetirementOwnerForwardStorage::Attempt {},
                ResidentCodeMutationRetirementOwnerInverseStorage::Attempt {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentCodeMutationRetirementOwnerFlight::Stateless(f0) => {
                let f0_storage = <StatelessRetirement as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::Stateless { f0: f0_storage })
            }
            ResidentCodeMutationRetirementOwnerFlight::PortSources(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::PortSources {})
            }
            ResidentCodeMutationRetirementOwnerFlight::SendObservation(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::SendObservation {})
            }
            ResidentCodeMutationRetirementOwnerFlight::SendPayload(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::SendPayload {})
            }
            ResidentCodeMutationRetirementOwnerFlight::SendDelivery(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::SendDelivery {})
            }
            ResidentCodeMutationRetirementOwnerFlight::DetachCancellation(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::DetachCancellation {})
            }
            ResidentCodeMutationRetirementOwnerFlight::SendSource(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::SendSource {})
            }
            ResidentCodeMutationRetirementOwnerFlight::TraceAdmission(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::TraceAdmission {})
            }
            ResidentCodeMutationRetirementOwnerFlight::TraceCleanup(f0) => {
                let f0_storage = <ResidentTraceRetirement as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(
                    ResidentCodeMutationRetirementOwnerInverseStorage::TraceCleanup {
                        f0: f0_storage,
                    },
                )
            }
            ResidentCodeMutationRetirementOwnerFlight::MetaCallback(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::MetaCallback {})
            }
            ResidentCodeMutationRetirementOwnerFlight::CallTraceRoutes(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::CallTraceRoutes {})
            }
            ResidentCodeMutationRetirementOwnerFlight::CallTraceHolder(f0) => {
                let f0_storage = <SelectedCallTraceRetirement as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(
                    ResidentCodeMutationRetirementOwnerInverseStorage::CallTraceHolder {
                        f0: f0_storage,
                    },
                )
            }
            ResidentCodeMutationRetirementOwnerFlight::MetaPattern(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::MetaPattern {})
            }
            ResidentCodeMutationRetirementOwnerFlight::MetaTracer(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::MetaTracer {})
            }
            ResidentCodeMutationRetirementOwnerFlight::OwnedBuildRecipe(_, f1) => {
                <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::prepare_restore(f1, scope, lease)?;
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::OwnedBuildRecipe { f1: () })
            }
            ResidentCodeMutationRetirementOwnerFlight::OwnedTracePatternState(f0) => {
                let f0_storage = <OwnedTracePatternStateRetirement as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(
                    ResidentCodeMutationRetirementOwnerInverseStorage::OwnedTracePatternState {
                        f0: f0_storage,
                    },
                )
            }
            ResidentCodeMutationRetirementOwnerFlight::InitNotification(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::InitNotification {})
            }
            ResidentCodeMutationRetirementOwnerFlight::Incident(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::Incident {})
            }
            ResidentCodeMutationRetirementOwnerFlight::Permission(_) => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::Permission {})
            }
            ResidentCodeMutationRetirementOwnerFlight::Attempt { .. } => {
                Ok(ResidentCodeMutationRetirementOwnerInverseStorage::Attempt {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentCodeMutationRetirementOwnerFlight::Stateless(f0) => {
                <StatelessRetirement as crate::resident_owner_transfer::Custody>::validate_restore(
                    f0, scope, lease,
                )?;
                Ok(())
            }
            ResidentCodeMutationRetirementOwnerFlight::PortSources(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::SendObservation(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::SendPayload(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::SendDelivery(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::DetachCancellation(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::SendSource(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::TraceAdmission(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::TraceCleanup(f0) => {
                <ResidentTraceRetirement as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentCodeMutationRetirementOwnerFlight::MetaCallback(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::CallTraceRoutes(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::CallTraceHolder(f0) => {
                <SelectedCallTraceRetirement as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentCodeMutationRetirementOwnerFlight::MetaPattern(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::MetaTracer(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::OwnedBuildRecipe(_, f1) => {
                <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::validate_restore(f1, scope, lease)?;
                Ok(())
            }
            ResidentCodeMutationRetirementOwnerFlight::OwnedTracePatternState(f0) => {
                <OwnedTracePatternStateRetirement as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentCodeMutationRetirementOwnerFlight::InitNotification(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::Incident(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::Permission(_) => Ok(()),
            ResidentCodeMutationRetirementOwnerFlight::Attempt { .. } => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentCodeMutationRetirement::Stateless(f0), ResidentCodeMutationRetirementOwnerForwardStorage::Stateless { f0: f0_storage }) => {
                ResidentCodeMutationRetirementOwnerFlight::Stateless(<StatelessRetirement as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentCodeMutationRetirement::PortSources(f0), ResidentCodeMutationRetirementOwnerForwardStorage::PortSources {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::PortSources(f0)
            }
            (ResidentCodeMutationRetirement::SendObservation(f0), ResidentCodeMutationRetirementOwnerForwardStorage::SendObservation { }) => {
                ResidentCodeMutationRetirementOwnerFlight::SendObservation(f0)
            }
            (ResidentCodeMutationRetirement::SendPayload(f0), ResidentCodeMutationRetirementOwnerForwardStorage::SendPayload { }) => {
                ResidentCodeMutationRetirementOwnerFlight::SendPayload(f0)
            }
            (ResidentCodeMutationRetirement::SendDelivery(f0), ResidentCodeMutationRetirementOwnerForwardStorage::SendDelivery { }) => {
                ResidentCodeMutationRetirementOwnerFlight::SendDelivery(f0)
            }
            (ResidentCodeMutationRetirement::SendSource(f0), ResidentCodeMutationRetirementOwnerForwardStorage::SendSource { }) => {
                ResidentCodeMutationRetirementOwnerFlight::SendSource(f0)
            }
            (ResidentCodeMutationRetirement::DetachCancellation(f0), ResidentCodeMutationRetirementOwnerForwardStorage::DetachCancellation {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::DetachCancellation(f0)
            }
            (ResidentCodeMutationRetirement::TraceAdmission(f0), ResidentCodeMutationRetirementOwnerForwardStorage::TraceAdmission {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::TraceAdmission(f0)
            }
            (ResidentCodeMutationRetirement::TraceCleanup(f0), ResidentCodeMutationRetirementOwnerForwardStorage::TraceCleanup { f0: f0_storage }) => {
                ResidentCodeMutationRetirementOwnerFlight::TraceCleanup(<ResidentTraceRetirement as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentCodeMutationRetirement::MetaCallback(f0), ResidentCodeMutationRetirementOwnerForwardStorage::MetaCallback {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::MetaCallback(f0)
            }
            (ResidentCodeMutationRetirement::CallTraceRoutes(f0), ResidentCodeMutationRetirementOwnerForwardStorage::CallTraceRoutes {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::CallTraceRoutes(f0)
            }
            (ResidentCodeMutationRetirement::CallTraceHolder(f0), ResidentCodeMutationRetirementOwnerForwardStorage::CallTraceHolder { f0: f0_storage }) => {
                ResidentCodeMutationRetirementOwnerFlight::CallTraceHolder(<SelectedCallTraceRetirement as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentCodeMutationRetirement::MetaPattern(f0), ResidentCodeMutationRetirementOwnerForwardStorage::MetaPattern {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::MetaPattern(f0)
            }
            (ResidentCodeMutationRetirement::MetaTracer(f0), ResidentCodeMutationRetirementOwnerForwardStorage::MetaTracer {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::MetaTracer(f0)
            }
            (ResidentCodeMutationRetirement::OwnedBuildRecipe(f0, f1), ResidentCodeMutationRetirementOwnerForwardStorage::OwnedBuildRecipe { f1: f1_storage }) => {
                ResidentCodeMutationRetirementOwnerFlight::OwnedBuildRecipe(f0, <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::withdraw(f1, f1_storage))
            }
            (ResidentCodeMutationRetirement::OwnedTracePatternState(f0), ResidentCodeMutationRetirementOwnerForwardStorage::OwnedTracePatternState { f0: f0_storage }) => {
                ResidentCodeMutationRetirementOwnerFlight::OwnedTracePatternState(<OwnedTracePatternStateRetirement as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentCodeMutationRetirement::InitNotification(f0), ResidentCodeMutationRetirementOwnerForwardStorage::InitNotification {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::InitNotification(f0)
            }
            (ResidentCodeMutationRetirement::Incident(f0), ResidentCodeMutationRetirementOwnerForwardStorage::Incident {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::Incident(f0)
            }
            (ResidentCodeMutationRetirement::Permission(f0), ResidentCodeMutationRetirementOwnerForwardStorage::Permission {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::Permission(f0)
            }
            (ResidentCodeMutationRetirement::Attempt { attempt, rollback }, ResidentCodeMutationRetirementOwnerForwardStorage::Attempt {  }) => {
                ResidentCodeMutationRetirementOwnerFlight::Attempt { attempt, rollback }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentCodeMutationRetirementOwnerFlight::Stateless(f0), ResidentCodeMutationRetirementOwnerInverseStorage::Stateless { f0: f0_storage }) => {
                ResidentCodeMutationRetirement::Stateless(<StatelessRetirement as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentCodeMutationRetirementOwnerFlight::PortSources(f0), ResidentCodeMutationRetirementOwnerInverseStorage::PortSources {  }) => {
                ResidentCodeMutationRetirement::PortSources(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::SendObservation(f0), ResidentCodeMutationRetirementOwnerInverseStorage::SendObservation { }) => {
                ResidentCodeMutationRetirement::SendObservation(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::SendPayload(f0), ResidentCodeMutationRetirementOwnerInverseStorage::SendPayload { }) => {
                ResidentCodeMutationRetirement::SendPayload(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::SendDelivery(f0), ResidentCodeMutationRetirementOwnerInverseStorage::SendDelivery { }) => {
                ResidentCodeMutationRetirement::SendDelivery(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::SendSource(f0), ResidentCodeMutationRetirementOwnerInverseStorage::SendSource { }) => {
                ResidentCodeMutationRetirement::SendSource(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::DetachCancellation(f0), ResidentCodeMutationRetirementOwnerInverseStorage::DetachCancellation {  }) => {
                ResidentCodeMutationRetirement::DetachCancellation(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::TraceAdmission(f0), ResidentCodeMutationRetirementOwnerInverseStorage::TraceAdmission {  }) => {
                ResidentCodeMutationRetirement::TraceAdmission(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::TraceCleanup(f0), ResidentCodeMutationRetirementOwnerInverseStorage::TraceCleanup { f0: f0_storage }) => {
                ResidentCodeMutationRetirement::TraceCleanup(<ResidentTraceRetirement as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentCodeMutationRetirementOwnerFlight::MetaCallback(f0), ResidentCodeMutationRetirementOwnerInverseStorage::MetaCallback {  }) => {
                ResidentCodeMutationRetirement::MetaCallback(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::CallTraceRoutes(f0), ResidentCodeMutationRetirementOwnerInverseStorage::CallTraceRoutes {  }) => {
                ResidentCodeMutationRetirement::CallTraceRoutes(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::CallTraceHolder(f0), ResidentCodeMutationRetirementOwnerInverseStorage::CallTraceHolder { f0: f0_storage }) => {
                ResidentCodeMutationRetirement::CallTraceHolder(<SelectedCallTraceRetirement as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentCodeMutationRetirementOwnerFlight::MetaPattern(f0), ResidentCodeMutationRetirementOwnerInverseStorage::MetaPattern {  }) => {
                ResidentCodeMutationRetirement::MetaPattern(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::MetaTracer(f0), ResidentCodeMutationRetirementOwnerInverseStorage::MetaTracer {  }) => {
                ResidentCodeMutationRetirement::MetaTracer(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::OwnedBuildRecipe(f0, f1), ResidentCodeMutationRetirementOwnerInverseStorage::OwnedBuildRecipe { f1: f1_storage }) => {
                ResidentCodeMutationRetirement::OwnedBuildRecipe(f0, <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::restore(f1, f1_storage))
            }
            (ResidentCodeMutationRetirementOwnerFlight::OwnedTracePatternState(f0), ResidentCodeMutationRetirementOwnerInverseStorage::OwnedTracePatternState { f0: f0_storage }) => {
                ResidentCodeMutationRetirement::OwnedTracePatternState(<OwnedTracePatternStateRetirement as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentCodeMutationRetirementOwnerFlight::InitNotification(f0), ResidentCodeMutationRetirementOwnerInverseStorage::InitNotification {  }) => {
                ResidentCodeMutationRetirement::InitNotification(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::Incident(f0), ResidentCodeMutationRetirementOwnerInverseStorage::Incident {  }) => {
                ResidentCodeMutationRetirement::Incident(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::Permission(f0), ResidentCodeMutationRetirementOwnerInverseStorage::Permission {  }) => {
                ResidentCodeMutationRetirement::Permission(f0)
            }
            (ResidentCodeMutationRetirementOwnerFlight::Attempt { attempt, rollback }, ResidentCodeMutationRetirementOwnerInverseStorage::Attempt {  }) => {
                ResidentCodeMutationRetirement::Attempt { attempt, rollback }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum ResidentEtsStageOwnerFlight {
    DeleteObjectValidate {
        table: Arc<ResidentEtsTable>,
    },
    DeleteObjectDetach {
        table: Arc<ResidentEtsTable>,
    },
    ResolveTable,
    RawStart {
        table: Arc<ResidentEtsTable>,
    },
    RawKeys {
        cursor: ResidentEtsRawKeyCursor,
        ordered: bool,
        seen_anchor: bool,
        candidate_live: bool,
    },
    RawLookup {
        cursor: ResidentEtsRawKeyCursor,
        objects: dreamvm_ets::ResidentEtsRawLookupCursor,
        owned: Vec<OwnedTerm>,
    },
    SlotLookup {
        cursor: dreamvm_ets::ResidentEtsSlotCursor,
        owned: Vec<OwnedTerm>,
        complete: bool,
    },
    RawEnd,
    AllStart {
        request_identity: Option<(dreamvm_term::Ref, usize)>,
    },
    AllBuild {
        snapshot: ResidentEtsDirectorySnapshot,
        next: usize,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
        replies: Option<(usize, bool)>,
    },
    InfoBuild {
        value: ResidentEtsInfoValue,
    },
    InfoFixationStart {
        table: Arc<ResidentEtsTable>,
        monotonic: bool,
    },
    InfoFixation {
        observation: dreamvm_ets::ResidentEtsFixationObservation,
        monotonic: bool,
        phase: selected_ets_fixation::InfoPhase,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    FixationBuild {
        receipt: dreamvm_ets::ResidentEtsPreparedFixation,
        displaced: Option<dreamvm_ets::ResidentEtsClearRetirement>,
        ready: bool,
    },
    RenameBuild {
        receipt: dreamvm_ets::ResidentEtsPreparedRename,
        value: ResidentEtsInfoValue,
    },
    SetOptions {
        source: ResidentEtsSetOptionsSource,
        phase: ResidentEtsSetOptionsPhase,
    },
    GiveAway {
        receipt: dreamvm_ets::ResidentEtsPreparedGiveAway,
        recipient_qualified: bool,
    },
    SetOptionsBuild {
        receipt: dreamvm_ets::ResidentEtsPreparedSetOptions,
        value: ResidentEtsInfoValue,
    },
    InfoBinaryStart {
        source: ResidentEtsBinaryInfoStart,
    },
    InfoBinaryScan {
        cursor: ResidentEtsBinaryInfoCursor,
        descriptors: Vec<dreamvm_term::BinaryRefcInfo>,
        pending: Option<(dreamvm_term::BinaryRefcInfo, usize)>,
    },
    InfoBinaryBuild {
        descriptors: Vec<dreamvm_term::BinaryRefcInfo>,
        next: usize,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    NewProjectHeirData {
        option_ordinal: usize,
        name: Option<Atom>,
        options: Option<ResidentEtsCreateOptions>,
    },
    NewDetachHeirData {
        name: Option<Atom>,
        options: Option<ResidentEtsCreateOptions>,
    },
    NewPrepare {
        name: Option<Atom>,
        options: Option<ResidentEtsCreateOptions>,
    },
    NewBuildResult {
        prepared: Option<ResidentEtsPreparedCreate>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    NewCommit {
        prepared: Option<ResidentEtsPreparedCreate>,
    },
    DeleteTable {
        receipt: Option<ResidentEtsDeleteReceipt>,
    },
    ClearBuildCount {
        receipt: Option<dreamvm_ets::ResidentEtsPreparedClear>,
    },
    ClearCommit {
        receipt: Option<dreamvm_ets::ResidentEtsPreparedClear>,
    },
    FoldStart {
        table: Arc<ResidentEtsTable>,
    },
    FoldCursor {
        cursor: ResidentEtsFoldCursor,
    },
    FoldCallback {
        cursor: ResidentEtsFoldCursor,
    },
    MatchPatternDetach {
        table: Option<Arc<ResidentEtsTable>>,
    },
    MatchPatternCompile {
        table: Option<Arc<ResidentEtsTable>>,
    },
    PageBoundsCompare {
        table: Arc<ResidentEtsTable>,
    },
    CompiledMatchSpecResult,
    PageResumeProject {
        table: Arc<ResidentEtsTable>,
    },
    PageRefreshTable,
    PageCompare {
        cursor: ResidentEtsFoldCursor,
    },
    PageResult {
        cursor: ResidentEtsFoldCursor,
        session: crate::resident_owner_transfer::Flight<dreamvm_term::SelectedTermBuildSession>,
        next: usize,
    },
    RunNext,
    RunCandidateDetach,
    RunCallback,
    RunAttachNext,
    RunAttachBuild,
    SelectDeleteDrive,
    SelectDeleteCount,
    SelectCountResult {
        cursor: ResidentEtsFoldCursor,
    },
    Hash {
        table: Arc<ResidentEtsTable>,
    },
    HashCandidates {
        table: Arc<ResidentEtsTable>,
        route: ResidentEtsHashTableQueryRoute,
        candidate: usize,
        collision_insertion: usize,
    },
    OrderedCandidates {
        table: Arc<ResidentEtsTable>,
        step: ResidentEtsOrderedTableQueryStep,
    },
    SelectedHash {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsHashTableSelectedRoute,
    },
    SelectedOrdered {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsOrderedTableQueryStep,
    },
    ProjectInsertKey {
        table: Arc<ResidentEtsTable>,
    },
    LookupHash {
        cursor: dreamvm_term::ResidentEtsObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
    },
    LookupOrdered {
        cursor: dreamvm_ets::ResidentEtsOrderedObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
    },
    TakeHash {
        cursor: dreamvm_term::ResidentEtsObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
        route: Option<ResidentEtsDeleteRoute>,
    },
    TakeOrdered {
        cursor: dreamvm_ets::ResidentEtsOrderedObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
        route: Option<ResidentEtsDeleteRoute>,
    },
    LookupElementHash {
        cursor: dreamvm_term::ResidentEtsObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
        pending: Option<ResidentEtsElementProjection>,
        remaining: usize,
        bag: bool,
    },
    LookupElementOrdered {
        cursor: dreamvm_ets::ResidentEtsOrderedObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
        pending: Option<ResidentEtsElementProjection>,
        remaining: usize,
        bag: bool,
    },
    BagObjects {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsHashTableSelectedRoute,
        cursor: dreamvm_term::ResidentEtsObjectCursor,
        objects: Vec<dreamvm_term::OwnedTerm>,
    },
    BagCandidates {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsHashTableSelectedRoute,
        objects: Vec<dreamvm_term::OwnedTerm>,
        candidate: usize,
    },
    Missing {
        _retained_table: Arc<ResidentEtsTable>,
    },
    MissingHashInsert {
        table: Arc<ResidentEtsTable>,
        route: ResidentEtsHashTableQueryRoute,
        collision_insertion: usize,
    },
    MissingOrderedInsert {
        table: Arc<ResidentEtsTable>,
        step: ResidentEtsOrderedTableQueryStep,
    },
    InsertSources {
        route: Option<ResidentEtsInsertRoute>,
        key: Option<dreamvm_term::OwnedTerm>,
        object: Option<dreamvm_term::OwnedTerm>,
    },
    Delete {
        route: Option<ResidentEtsDeleteRoute>,
    },
    CandidateImport {
        continuation: Option<ResidentEtsCandidateContinuation>,
        owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    ResultImport {
        owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    TakeResultImport {
        owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
        route: Option<ResidentEtsDeleteRoute>,
    },
    MatchResultPlan {
        session: crate::resident_owner_transfer::Flight<dreamvm_term::SelectedTermBuildSession>,
        next: usize,
    },
    InsertNoop,
    Ready,
    Badarg,
    SystemLimit,
}

pub(crate) enum ResidentEtsStageOwnerForwardStorage {
    DeleteObjectValidate {},
    DeleteObjectDetach {},
    ResolveTable {},
    RawStart {},
    RawKeys {},
    RawLookup {},
    SlotLookup {},
    RawEnd {},
    AllStart {},
    AllBuild {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    InfoBuild {},
    InfoFixationStart {},
    InfoFixation {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    FixationBuild {},
    RenameBuild {},
    SetOptions {},
    GiveAway {},
    SetOptionsBuild {},
    InfoBinaryStart {},
    InfoBinaryScan {},
    InfoBinaryBuild {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    NewProjectHeirData {},
    NewDetachHeirData {},
    NewPrepare {},
    NewBuildResult {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    NewCommit {},
    DeleteTable {},
    ClearBuildCount {},
    ClearCommit {},
    FoldStart {},
    FoldCursor {},
    FoldCallback {},
    MatchPatternDetach {},
    MatchPatternCompile {},
    PageBoundsCompare {},
    CompiledMatchSpecResult {},
    PageResumeProject {},
    PageRefreshTable {},
    PageCompare {},
    PageResult {
        session: crate::resident_owner_transfer::Forward<dreamvm_term::SelectedTermBuildSession>,
    },
    RunNext {},
    RunCandidateDetach {},
    RunCallback {},
    RunAttachNext {},
    RunAttachBuild {},
    SelectDeleteDrive {},
    SelectDeleteCount {},
    SelectCountResult {},
    Hash {},
    HashCandidates {},
    OrderedCandidates {},
    SelectedHash {},
    SelectedOrdered {},
    ProjectInsertKey {},
    LookupHash {},
    LookupOrdered {},
    TakeHash {},
    TakeOrdered {},
    LookupElementHash {},
    LookupElementOrdered {},
    BagObjects {},
    BagCandidates {},
    Missing {},
    MissingHashInsert {},
    MissingOrderedInsert {},
    InsertSources {},
    Delete {},
    CandidateImport {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    ResultImport {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    TakeResultImport {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    MatchResultPlan {
        session: crate::resident_owner_transfer::Forward<dreamvm_term::SelectedTermBuildSession>,
    },
    InsertNoop {},
    Ready {},
    Badarg {},
    SystemLimit {},
}

pub(crate) enum ResidentEtsStageOwnerInverseStorage {
    DeleteObjectValidate {},
    DeleteObjectDetach {},
    ResolveTable {},
    RawStart {},
    RawKeys {},
    RawLookup {},
    SlotLookup {},
    RawEnd {},
    AllStart {},
    AllBuild {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    InfoBuild {},
    InfoFixationStart {},
    InfoFixation {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    FixationBuild {},
    RenameBuild {},
    SetOptions {},
    GiveAway {},
    SetOptionsBuild {},
    InfoBinaryStart {},
    InfoBinaryScan {},
    InfoBinaryBuild {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    NewProjectHeirData {},
    NewDetachHeirData {},
    NewPrepare {},
    NewBuildResult {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    NewCommit {},
    DeleteTable {},
    ClearBuildCount {},
    ClearCommit {},
    FoldStart {},
    FoldCursor {},
    FoldCallback {},
    MatchPatternDetach {},
    MatchPatternCompile {},
    PageBoundsCompare {},
    CompiledMatchSpecResult {},
    PageResumeProject {},
    PageRefreshTable {},
    PageCompare {},
    PageResult {
        session: crate::resident_owner_transfer::Inverse<dreamvm_term::SelectedTermBuildSession>,
    },
    RunNext {},
    RunCandidateDetach {},
    RunCallback {},
    RunAttachNext {},
    RunAttachBuild {},
    SelectDeleteDrive {},
    SelectDeleteCount {},
    SelectCountResult {},
    Hash {},
    HashCandidates {},
    OrderedCandidates {},
    SelectedHash {},
    SelectedOrdered {},
    ProjectInsertKey {},
    LookupHash {},
    LookupOrdered {},
    TakeHash {},
    TakeOrdered {},
    LookupElementHash {},
    LookupElementOrdered {},
    BagObjects {},
    BagCandidates {},
    Missing {},
    MissingHashInsert {},
    MissingOrderedInsert {},
    InsertSources {},
    Delete {},
    CandidateImport {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    ResultImport {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    TakeResultImport {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    MatchResultPlan {
        session: crate::resident_owner_transfer::Inverse<dreamvm_term::SelectedTermBuildSession>,
    },
    InsertNoop {},
    Ready {},
    Badarg {},
    SystemLimit {},
}

impl crate::resident_owner_transfer::Custody for ResidentEtsStage {
    type Flight = ResidentEtsStageOwnerFlight;

    type Forward = ResidentEtsStageOwnerForwardStorage;

    type Inverse = ResidentEtsStageOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentEtsStage::DeleteObjectValidate { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::DeleteObjectValidate {},
                ResidentEtsStageOwnerInverseStorage::DeleteObjectValidate {},
            )),
            ResidentEtsStage::DeleteObjectDetach { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::DeleteObjectDetach {},
                ResidentEtsStageOwnerInverseStorage::DeleteObjectDetach {},
            )),
            ResidentEtsStage::ResolveTable => Ok((
                ResidentEtsStageOwnerForwardStorage::ResolveTable {},
                ResidentEtsStageOwnerInverseStorage::ResolveTable {},
            )),
            ResidentEtsStage::RawStart { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::RawStart {},
                ResidentEtsStageOwnerInverseStorage::RawStart {},
            )),
            ResidentEtsStage::RawKeys { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::RawKeys {},
                ResidentEtsStageOwnerInverseStorage::RawKeys {},
            )),
            ResidentEtsStage::RawLookup { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::RawLookup {},
                ResidentEtsStageOwnerInverseStorage::RawLookup {},
            )),
            ResidentEtsStage::SlotLookup { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::SlotLookup {},
                ResidentEtsStageOwnerInverseStorage::SlotLookup {},
            )),
            ResidentEtsStage::RawEnd => Ok((
                ResidentEtsStageOwnerForwardStorage::RawEnd {},
                ResidentEtsStageOwnerInverseStorage::RawEnd {},
            )),
            ResidentEtsStage::AllStart { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::AllStart {},
                ResidentEtsStageOwnerInverseStorage::AllStart {},
            )),
            ResidentEtsStage::AllBuild { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::AllBuild { plan: plan_forward },
                    ResidentEtsStageOwnerInverseStorage::AllBuild { plan: plan_inverse },
                ))
            }
            ResidentEtsStage::InfoBuild { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::InfoBuild {},
                ResidentEtsStageOwnerInverseStorage::InfoBuild {},
            )),
            ResidentEtsStage::InfoFixationStart { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::InfoFixationStart {},
                ResidentEtsStageOwnerInverseStorage::InfoFixationStart {},
            )),
            ResidentEtsStage::InfoFixation { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::InfoFixation { plan: plan_forward },
                    ResidentEtsStageOwnerInverseStorage::InfoFixation { plan: plan_inverse },
                ))
            }
            ResidentEtsStage::FixationBuild { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::FixationBuild {},
                ResidentEtsStageOwnerInverseStorage::FixationBuild {},
            )),
            ResidentEtsStage::RenameBuild { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::RenameBuild {},
                ResidentEtsStageOwnerInverseStorage::RenameBuild {},
            )),
            ResidentEtsStage::SetOptions { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::SetOptions {},
                ResidentEtsStageOwnerInverseStorage::SetOptions {},
            )),
            ResidentEtsStage::GiveAway { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::GiveAway {},
                ResidentEtsStageOwnerInverseStorage::GiveAway {},
            )),
            ResidentEtsStage::SetOptionsBuild { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::SetOptionsBuild {},
                ResidentEtsStageOwnerInverseStorage::SetOptionsBuild {},
            )),
            ResidentEtsStage::InfoBinaryStart { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::InfoBinaryStart {},
                ResidentEtsStageOwnerInverseStorage::InfoBinaryStart {},
            )),
            ResidentEtsStage::InfoBinaryScan { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::InfoBinaryScan {},
                ResidentEtsStageOwnerInverseStorage::InfoBinaryScan {},
            )),
            ResidentEtsStage::InfoBinaryBuild { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::InfoBinaryBuild { plan: plan_forward },
                    ResidentEtsStageOwnerInverseStorage::InfoBinaryBuild { plan: plan_inverse },
                ))
            }
            ResidentEtsStage::NewProjectHeirData { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::NewProjectHeirData {},
                ResidentEtsStageOwnerInverseStorage::NewProjectHeirData {},
            )),
            ResidentEtsStage::NewDetachHeirData { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::NewDetachHeirData {},
                ResidentEtsStageOwnerInverseStorage::NewDetachHeirData {},
            )),
            ResidentEtsStage::NewPrepare { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::NewPrepare {},
                ResidentEtsStageOwnerInverseStorage::NewPrepare {},
            )),
            ResidentEtsStage::NewBuildResult { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::NewBuildResult { plan: plan_forward },
                    ResidentEtsStageOwnerInverseStorage::NewBuildResult { plan: plan_inverse },
                ))
            }
            ResidentEtsStage::NewCommit { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::NewCommit {},
                ResidentEtsStageOwnerInverseStorage::NewCommit {},
            )),
            ResidentEtsStage::DeleteTable { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::DeleteTable {},
                ResidentEtsStageOwnerInverseStorage::DeleteTable {},
            )),
            ResidentEtsStage::ClearBuildCount { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::ClearBuildCount {},
                ResidentEtsStageOwnerInverseStorage::ClearBuildCount {},
            )),
            ResidentEtsStage::ClearCommit { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::ClearCommit {},
                ResidentEtsStageOwnerInverseStorage::ClearCommit {},
            )),
            ResidentEtsStage::FoldStart { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::FoldStart {},
                ResidentEtsStageOwnerInverseStorage::FoldStart {},
            )),
            ResidentEtsStage::FoldCursor { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::FoldCursor {},
                ResidentEtsStageOwnerInverseStorage::FoldCursor {},
            )),
            ResidentEtsStage::FoldCallback { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::FoldCallback {},
                ResidentEtsStageOwnerInverseStorage::FoldCallback {},
            )),
            ResidentEtsStage::MatchPatternDetach { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::MatchPatternDetach {},
                ResidentEtsStageOwnerInverseStorage::MatchPatternDetach {},
            )),
            ResidentEtsStage::MatchPatternCompile { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::MatchPatternCompile {},
                ResidentEtsStageOwnerInverseStorage::MatchPatternCompile {},
            )),
            ResidentEtsStage::PageBoundsCompare { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::PageBoundsCompare {},
                ResidentEtsStageOwnerInverseStorage::PageBoundsCompare {},
            )),
            ResidentEtsStage::CompiledMatchSpecResult => Ok((
                ResidentEtsStageOwnerForwardStorage::CompiledMatchSpecResult {},
                ResidentEtsStageOwnerInverseStorage::CompiledMatchSpecResult {},
            )),
            ResidentEtsStage::PageResumeProject { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::PageResumeProject {},
                ResidentEtsStageOwnerInverseStorage::PageResumeProject {},
            )),
            ResidentEtsStage::PageRefreshTable => Ok((
                ResidentEtsStageOwnerForwardStorage::PageRefreshTable {},
                ResidentEtsStageOwnerInverseStorage::PageRefreshTable {},
            )),
            ResidentEtsStage::PageCompare { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::PageCompare {},
                ResidentEtsStageOwnerInverseStorage::PageCompare {},
            )),
            ResidentEtsStage::PageResult { session, .. } => {
                let (session_forward, session_inverse) = <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare(session, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::PageResult {
                        session: session_forward,
                    },
                    ResidentEtsStageOwnerInverseStorage::PageResult {
                        session: session_inverse,
                    },
                ))
            }
            ResidentEtsStage::RunNext => Ok((
                ResidentEtsStageOwnerForwardStorage::RunNext {},
                ResidentEtsStageOwnerInverseStorage::RunNext {},
            )),
            ResidentEtsStage::RunCandidateDetach => Ok((
                ResidentEtsStageOwnerForwardStorage::RunCandidateDetach {},
                ResidentEtsStageOwnerInverseStorage::RunCandidateDetach {},
            )),
            ResidentEtsStage::RunCallback => Ok((
                ResidentEtsStageOwnerForwardStorage::RunCallback {},
                ResidentEtsStageOwnerInverseStorage::RunCallback {},
            )),
            ResidentEtsStage::RunAttachNext => Ok((
                ResidentEtsStageOwnerForwardStorage::RunAttachNext {},
                ResidentEtsStageOwnerInverseStorage::RunAttachNext {},
            )),
            ResidentEtsStage::RunAttachBuild => Ok((
                ResidentEtsStageOwnerForwardStorage::RunAttachBuild {},
                ResidentEtsStageOwnerInverseStorage::RunAttachBuild {},
            )),
            ResidentEtsStage::SelectDeleteDrive => Ok((
                ResidentEtsStageOwnerForwardStorage::SelectDeleteDrive {},
                ResidentEtsStageOwnerInverseStorage::SelectDeleteDrive {},
            )),
            ResidentEtsStage::SelectDeleteCount => Ok((
                ResidentEtsStageOwnerForwardStorage::SelectDeleteCount {},
                ResidentEtsStageOwnerInverseStorage::SelectDeleteCount {},
            )),
            ResidentEtsStage::SelectCountResult { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::SelectCountResult {},
                ResidentEtsStageOwnerInverseStorage::SelectCountResult {},
            )),
            ResidentEtsStage::Hash { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::Hash {},
                ResidentEtsStageOwnerInverseStorage::Hash {},
            )),
            ResidentEtsStage::HashCandidates { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::HashCandidates {},
                ResidentEtsStageOwnerInverseStorage::HashCandidates {},
            )),
            ResidentEtsStage::OrderedCandidates { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::OrderedCandidates {},
                ResidentEtsStageOwnerInverseStorage::OrderedCandidates {},
            )),
            ResidentEtsStage::SelectedHash { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::SelectedHash {},
                ResidentEtsStageOwnerInverseStorage::SelectedHash {},
            )),
            ResidentEtsStage::SelectedOrdered { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::SelectedOrdered {},
                ResidentEtsStageOwnerInverseStorage::SelectedOrdered {},
            )),
            ResidentEtsStage::ProjectInsertKey { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::ProjectInsertKey {},
                ResidentEtsStageOwnerInverseStorage::ProjectInsertKey {},
            )),
            ResidentEtsStage::LookupHash { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::LookupHash {},
                ResidentEtsStageOwnerInverseStorage::LookupHash {},
            )),
            ResidentEtsStage::LookupOrdered { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::LookupOrdered {},
                ResidentEtsStageOwnerInverseStorage::LookupOrdered {},
            )),
            ResidentEtsStage::TakeHash { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::TakeHash {},
                ResidentEtsStageOwnerInverseStorage::TakeHash {},
            )),
            ResidentEtsStage::TakeOrdered { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::TakeOrdered {},
                ResidentEtsStageOwnerInverseStorage::TakeOrdered {},
            )),
            ResidentEtsStage::LookupElementHash { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::LookupElementHash {},
                ResidentEtsStageOwnerInverseStorage::LookupElementHash {},
            )),
            ResidentEtsStage::LookupElementOrdered { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::LookupElementOrdered {},
                ResidentEtsStageOwnerInverseStorage::LookupElementOrdered {},
            )),
            ResidentEtsStage::BagObjects { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::BagObjects {},
                ResidentEtsStageOwnerInverseStorage::BagObjects {},
            )),
            ResidentEtsStage::BagCandidates { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::BagCandidates {},
                ResidentEtsStageOwnerInverseStorage::BagCandidates {},
            )),
            ResidentEtsStage::Missing { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::Missing {},
                ResidentEtsStageOwnerInverseStorage::Missing {},
            )),
            ResidentEtsStage::MissingHashInsert { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::MissingHashInsert {},
                ResidentEtsStageOwnerInverseStorage::MissingHashInsert {},
            )),
            ResidentEtsStage::MissingOrderedInsert { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::MissingOrderedInsert {},
                ResidentEtsStageOwnerInverseStorage::MissingOrderedInsert {},
            )),
            ResidentEtsStage::InsertSources { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::InsertSources {},
                ResidentEtsStageOwnerInverseStorage::InsertSources {},
            )),
            ResidentEtsStage::Delete { .. } => Ok((
                ResidentEtsStageOwnerForwardStorage::Delete {},
                ResidentEtsStageOwnerInverseStorage::Delete {},
            )),
            ResidentEtsStage::CandidateImport { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::CandidateImport { plan: plan_forward },
                    ResidentEtsStageOwnerInverseStorage::CandidateImport { plan: plan_inverse },
                ))
            }
            ResidentEtsStage::ResultImport { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::ResultImport { plan: plan_forward },
                    ResidentEtsStageOwnerInverseStorage::ResultImport { plan: plan_inverse },
                ))
            }
            ResidentEtsStage::TakeResultImport { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::TakeResultImport { plan: plan_forward },
                    ResidentEtsStageOwnerInverseStorage::TakeResultImport { plan: plan_inverse },
                ))
            }
            ResidentEtsStage::MatchResultPlan { session, .. } => {
                let (session_forward, session_inverse) = <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare(session, scope, lease)?;
                Ok((
                    ResidentEtsStageOwnerForwardStorage::MatchResultPlan {
                        session: session_forward,
                    },
                    ResidentEtsStageOwnerInverseStorage::MatchResultPlan {
                        session: session_inverse,
                    },
                ))
            }
            ResidentEtsStage::InsertNoop => Ok((
                ResidentEtsStageOwnerForwardStorage::InsertNoop {},
                ResidentEtsStageOwnerInverseStorage::InsertNoop {},
            )),
            ResidentEtsStage::Ready => Ok((
                ResidentEtsStageOwnerForwardStorage::Ready {},
                ResidentEtsStageOwnerInverseStorage::Ready {},
            )),
            ResidentEtsStage::Badarg => Ok((
                ResidentEtsStageOwnerForwardStorage::Badarg {},
                ResidentEtsStageOwnerInverseStorage::Badarg {},
            )),
            ResidentEtsStage::SystemLimit => Ok((
                ResidentEtsStageOwnerForwardStorage::SystemLimit {},
                ResidentEtsStageOwnerInverseStorage::SystemLimit {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentEtsStageOwnerFlight::DeleteObjectValidate { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::DeleteObjectValidate {})
            }
            ResidentEtsStageOwnerFlight::DeleteObjectDetach { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::DeleteObjectDetach {})
            }
            ResidentEtsStageOwnerFlight::ResolveTable => {
                Ok(ResidentEtsStageOwnerInverseStorage::ResolveTable {})
            }
            ResidentEtsStageOwnerFlight::RawStart { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::RawStart {})
            }
            ResidentEtsStageOwnerFlight::RawKeys { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::RawKeys {})
            }
            ResidentEtsStageOwnerFlight::RawLookup { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::RawLookup {})
            }
            ResidentEtsStageOwnerFlight::SlotLookup { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::SlotLookup {})
            }
            ResidentEtsStageOwnerFlight::RawEnd => {
                Ok(ResidentEtsStageOwnerInverseStorage::RawEnd {})
            }
            ResidentEtsStageOwnerFlight::AllStart { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::AllStart {})
            }
            ResidentEtsStageOwnerFlight::AllBuild { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::AllBuild { plan: plan_storage })
            }
            ResidentEtsStageOwnerFlight::InfoBuild { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::InfoBuild {})
            }
            ResidentEtsStageOwnerFlight::InfoFixationStart { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::InfoFixationStart {})
            }
            ResidentEtsStageOwnerFlight::InfoFixation { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::InfoFixation { plan: plan_storage })
            }
            ResidentEtsStageOwnerFlight::FixationBuild { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::FixationBuild {})
            }
            ResidentEtsStageOwnerFlight::RenameBuild { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::RenameBuild {})
            }
            ResidentEtsStageOwnerFlight::SetOptions { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::SetOptions {})
            }
            ResidentEtsStageOwnerFlight::GiveAway { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::GiveAway {})
            }
            ResidentEtsStageOwnerFlight::SetOptionsBuild { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::SetOptionsBuild {})
            }
            ResidentEtsStageOwnerFlight::InfoBinaryStart { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::InfoBinaryStart {})
            }
            ResidentEtsStageOwnerFlight::InfoBinaryScan { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::InfoBinaryScan {})
            }
            ResidentEtsStageOwnerFlight::InfoBinaryBuild { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::InfoBinaryBuild { plan: plan_storage })
            }
            ResidentEtsStageOwnerFlight::NewProjectHeirData { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::NewProjectHeirData {})
            }
            ResidentEtsStageOwnerFlight::NewDetachHeirData { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::NewDetachHeirData {})
            }
            ResidentEtsStageOwnerFlight::NewPrepare { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::NewPrepare {})
            }
            ResidentEtsStageOwnerFlight::NewBuildResult { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::NewBuildResult { plan: plan_storage })
            }
            ResidentEtsStageOwnerFlight::NewCommit { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::NewCommit {})
            }
            ResidentEtsStageOwnerFlight::DeleteTable { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::DeleteTable {})
            }
            ResidentEtsStageOwnerFlight::ClearBuildCount { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::ClearBuildCount {})
            }
            ResidentEtsStageOwnerFlight::ClearCommit { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::ClearCommit {})
            }
            ResidentEtsStageOwnerFlight::FoldStart { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::FoldStart {})
            }
            ResidentEtsStageOwnerFlight::FoldCursor { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::FoldCursor {})
            }
            ResidentEtsStageOwnerFlight::FoldCallback { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::FoldCallback {})
            }
            ResidentEtsStageOwnerFlight::MatchPatternDetach { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::MatchPatternDetach {})
            }
            ResidentEtsStageOwnerFlight::MatchPatternCompile { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::MatchPatternCompile {})
            }
            ResidentEtsStageOwnerFlight::PageBoundsCompare { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::PageBoundsCompare {})
            }
            ResidentEtsStageOwnerFlight::CompiledMatchSpecResult => {
                Ok(ResidentEtsStageOwnerInverseStorage::CompiledMatchSpecResult {})
            }
            ResidentEtsStageOwnerFlight::PageResumeProject { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::PageResumeProject {})
            }
            ResidentEtsStageOwnerFlight::PageRefreshTable => {
                Ok(ResidentEtsStageOwnerInverseStorage::PageRefreshTable {})
            }
            ResidentEtsStageOwnerFlight::PageCompare { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::PageCompare {})
            }
            ResidentEtsStageOwnerFlight::PageResult { session, .. } => {
                <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare_restore(session, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::PageResult { session: () })
            }
            ResidentEtsStageOwnerFlight::RunNext => {
                Ok(ResidentEtsStageOwnerInverseStorage::RunNext {})
            }
            ResidentEtsStageOwnerFlight::RunCandidateDetach => {
                Ok(ResidentEtsStageOwnerInverseStorage::RunCandidateDetach {})
            }
            ResidentEtsStageOwnerFlight::RunCallback => {
                Ok(ResidentEtsStageOwnerInverseStorage::RunCallback {})
            }
            ResidentEtsStageOwnerFlight::RunAttachNext => {
                Ok(ResidentEtsStageOwnerInverseStorage::RunAttachNext {})
            }
            ResidentEtsStageOwnerFlight::RunAttachBuild => {
                Ok(ResidentEtsStageOwnerInverseStorage::RunAttachBuild {})
            }
            ResidentEtsStageOwnerFlight::SelectDeleteDrive => {
                Ok(ResidentEtsStageOwnerInverseStorage::SelectDeleteDrive {})
            }
            ResidentEtsStageOwnerFlight::SelectDeleteCount => {
                Ok(ResidentEtsStageOwnerInverseStorage::SelectDeleteCount {})
            }
            ResidentEtsStageOwnerFlight::SelectCountResult { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::SelectCountResult {})
            }
            ResidentEtsStageOwnerFlight::Hash { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::Hash {})
            }
            ResidentEtsStageOwnerFlight::HashCandidates { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::HashCandidates {})
            }
            ResidentEtsStageOwnerFlight::OrderedCandidates { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::OrderedCandidates {})
            }
            ResidentEtsStageOwnerFlight::SelectedHash { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::SelectedHash {})
            }
            ResidentEtsStageOwnerFlight::SelectedOrdered { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::SelectedOrdered {})
            }
            ResidentEtsStageOwnerFlight::ProjectInsertKey { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::ProjectInsertKey {})
            }
            ResidentEtsStageOwnerFlight::LookupHash { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::LookupHash {})
            }
            ResidentEtsStageOwnerFlight::LookupOrdered { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::LookupOrdered {})
            }
            ResidentEtsStageOwnerFlight::TakeHash { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::TakeHash {})
            }
            ResidentEtsStageOwnerFlight::TakeOrdered { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::TakeOrdered {})
            }
            ResidentEtsStageOwnerFlight::LookupElementHash { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::LookupElementHash {})
            }
            ResidentEtsStageOwnerFlight::LookupElementOrdered { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::LookupElementOrdered {})
            }
            ResidentEtsStageOwnerFlight::BagObjects { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::BagObjects {})
            }
            ResidentEtsStageOwnerFlight::BagCandidates { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::BagCandidates {})
            }
            ResidentEtsStageOwnerFlight::Missing { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::Missing {})
            }
            ResidentEtsStageOwnerFlight::MissingHashInsert { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::MissingHashInsert {})
            }
            ResidentEtsStageOwnerFlight::MissingOrderedInsert { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::MissingOrderedInsert {})
            }
            ResidentEtsStageOwnerFlight::InsertSources { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::InsertSources {})
            }
            ResidentEtsStageOwnerFlight::Delete { .. } => {
                Ok(ResidentEtsStageOwnerInverseStorage::Delete {})
            }
            ResidentEtsStageOwnerFlight::CandidateImport { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::CandidateImport { plan: plan_storage })
            }
            ResidentEtsStageOwnerFlight::ResultImport { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::ResultImport { plan: plan_storage })
            }
            ResidentEtsStageOwnerFlight::TakeResultImport { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::TakeResultImport { plan: plan_storage })
            }
            ResidentEtsStageOwnerFlight::MatchResultPlan { session, .. } => {
                <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::prepare_restore(session, scope, lease)?;
                Ok(ResidentEtsStageOwnerInverseStorage::MatchResultPlan { session: () })
            }
            ResidentEtsStageOwnerFlight::InsertNoop => {
                Ok(ResidentEtsStageOwnerInverseStorage::InsertNoop {})
            }
            ResidentEtsStageOwnerFlight::Ready => Ok(ResidentEtsStageOwnerInverseStorage::Ready {}),
            ResidentEtsStageOwnerFlight::Badarg => {
                Ok(ResidentEtsStageOwnerInverseStorage::Badarg {})
            }
            ResidentEtsStageOwnerFlight::SystemLimit => {
                Ok(ResidentEtsStageOwnerInverseStorage::SystemLimit {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentEtsStageOwnerFlight::DeleteObjectValidate { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::DeleteObjectDetach { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::ResolveTable => Ok(()),
            ResidentEtsStageOwnerFlight::RawStart { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::RawKeys { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::RawLookup { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::SlotLookup { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::RawEnd => Ok(()),
            ResidentEtsStageOwnerFlight::AllStart { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::AllBuild { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::InfoBuild { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::InfoFixationStart { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::InfoFixation { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::FixationBuild { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::RenameBuild { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::SetOptions { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::GiveAway { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::SetOptionsBuild { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::InfoBinaryStart { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::InfoBinaryScan { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::InfoBinaryBuild { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::NewProjectHeirData { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::NewDetachHeirData { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::NewPrepare { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::NewBuildResult { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::NewCommit { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::DeleteTable { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::ClearBuildCount { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::ClearCommit { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::FoldStart { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::FoldCursor { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::FoldCallback { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::MatchPatternDetach { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::MatchPatternCompile { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::PageBoundsCompare { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::CompiledMatchSpecResult => Ok(()),
            ResidentEtsStageOwnerFlight::PageResumeProject { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::PageRefreshTable => Ok(()),
            ResidentEtsStageOwnerFlight::PageCompare { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::PageResult { session, .. } => {
                <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::validate_restore(session, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::RunNext => Ok(()),
            ResidentEtsStageOwnerFlight::RunCandidateDetach => Ok(()),
            ResidentEtsStageOwnerFlight::RunCallback => Ok(()),
            ResidentEtsStageOwnerFlight::RunAttachNext => Ok(()),
            ResidentEtsStageOwnerFlight::RunAttachBuild => Ok(()),
            ResidentEtsStageOwnerFlight::SelectDeleteDrive => Ok(()),
            ResidentEtsStageOwnerFlight::SelectDeleteCount => Ok(()),
            ResidentEtsStageOwnerFlight::SelectCountResult { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::Hash { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::HashCandidates { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::OrderedCandidates { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::SelectedHash { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::SelectedOrdered { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::ProjectInsertKey { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::LookupHash { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::LookupOrdered { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::TakeHash { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::TakeOrdered { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::LookupElementHash { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::LookupElementOrdered { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::BagObjects { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::BagCandidates { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::Missing { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::MissingHashInsert { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::MissingOrderedInsert { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::InsertSources { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::Delete { .. } => Ok(()),
            ResidentEtsStageOwnerFlight::CandidateImport { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::ResultImport { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::TakeResultImport { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::MatchResultPlan { session, .. } => {
                <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::validate_restore(session, scope, lease)?;
                Ok(())
            }
            ResidentEtsStageOwnerFlight::InsertNoop => Ok(()),
            ResidentEtsStageOwnerFlight::Ready => Ok(()),
            ResidentEtsStageOwnerFlight::Badarg => Ok(()),
            ResidentEtsStageOwnerFlight::SystemLimit => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentEtsStage::DeleteObjectValidate { table }, ResidentEtsStageOwnerForwardStorage::DeleteObjectValidate {  }) => {
                ResidentEtsStageOwnerFlight::DeleteObjectValidate { table }
            }
            (ResidentEtsStage::DeleteObjectDetach { table }, ResidentEtsStageOwnerForwardStorage::DeleteObjectDetach {  }) => {
                ResidentEtsStageOwnerFlight::DeleteObjectDetach { table }
            }
            (ResidentEtsStage::ResolveTable, ResidentEtsStageOwnerForwardStorage::ResolveTable {  }) => {
                ResidentEtsStageOwnerFlight::ResolveTable
            }
            (ResidentEtsStage::RawStart { table }, ResidentEtsStageOwnerForwardStorage::RawStart {  }) => {
                ResidentEtsStageOwnerFlight::RawStart { table }
            }
            (ResidentEtsStage::RawKeys { cursor, ordered, seen_anchor, candidate_live }, ResidentEtsStageOwnerForwardStorage::RawKeys {  }) => {
                ResidentEtsStageOwnerFlight::RawKeys { cursor, ordered, seen_anchor, candidate_live }
            }
            (ResidentEtsStage::RawLookup { cursor, objects, owned }, ResidentEtsStageOwnerForwardStorage::RawLookup {  }) => {
                ResidentEtsStageOwnerFlight::RawLookup { cursor, objects, owned }
            }
            (ResidentEtsStage::SlotLookup { cursor, owned, complete }, ResidentEtsStageOwnerForwardStorage::SlotLookup {  }) => {
                ResidentEtsStageOwnerFlight::SlotLookup { cursor, owned, complete }
            }
            (ResidentEtsStage::RawEnd, ResidentEtsStageOwnerForwardStorage::RawEnd {  }) => {
                ResidentEtsStageOwnerFlight::RawEnd
            }
            (ResidentEtsStage::AllStart { request_identity }, ResidentEtsStageOwnerForwardStorage::AllStart {  }) => {
                ResidentEtsStageOwnerFlight::AllStart { request_identity }
            }
            (ResidentEtsStage::AllBuild { snapshot, next, plan, replies }, ResidentEtsStageOwnerForwardStorage::AllBuild { plan: plan_storage }) => {
                ResidentEtsStageOwnerFlight::AllBuild { snapshot, next, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage), replies }
            }
            (ResidentEtsStage::InfoBuild { value }, ResidentEtsStageOwnerForwardStorage::InfoBuild {  }) => {
                ResidentEtsStageOwnerFlight::InfoBuild { value }
            }
            (ResidentEtsStage::InfoFixationStart { table, monotonic }, ResidentEtsStageOwnerForwardStorage::InfoFixationStart {  }) => {
                ResidentEtsStageOwnerFlight::InfoFixationStart { table, monotonic }
            }
            (ResidentEtsStage::InfoFixation { observation, monotonic, phase, plan }, ResidentEtsStageOwnerForwardStorage::InfoFixation { plan: plan_storage }) => {
                ResidentEtsStageOwnerFlight::InfoFixation { observation, monotonic, phase, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (ResidentEtsStage::FixationBuild { receipt, displaced, ready }, ResidentEtsStageOwnerForwardStorage::FixationBuild {  }) => {
                ResidentEtsStageOwnerFlight::FixationBuild { receipt, displaced, ready }
            }
            (ResidentEtsStage::RenameBuild { receipt, value }, ResidentEtsStageOwnerForwardStorage::RenameBuild {  }) => {
                ResidentEtsStageOwnerFlight::RenameBuild { receipt, value }
            }
            (ResidentEtsStage::SetOptions { source, phase }, ResidentEtsStageOwnerForwardStorage::SetOptions {  }) => {
                ResidentEtsStageOwnerFlight::SetOptions { source, phase }
            }
            (ResidentEtsStage::GiveAway { receipt, recipient_qualified }, ResidentEtsStageOwnerForwardStorage::GiveAway {  }) => {
                ResidentEtsStageOwnerFlight::GiveAway { receipt, recipient_qualified }
            }
            (ResidentEtsStage::SetOptionsBuild { receipt, value }, ResidentEtsStageOwnerForwardStorage::SetOptionsBuild {  }) => {
                ResidentEtsStageOwnerFlight::SetOptionsBuild { receipt, value }
            }
            (ResidentEtsStage::InfoBinaryStart { source }, ResidentEtsStageOwnerForwardStorage::InfoBinaryStart {  }) => {
                ResidentEtsStageOwnerFlight::InfoBinaryStart { source }
            }
            (ResidentEtsStage::InfoBinaryScan { cursor, descriptors, pending }, ResidentEtsStageOwnerForwardStorage::InfoBinaryScan {  }) => {
                ResidentEtsStageOwnerFlight::InfoBinaryScan { cursor, descriptors, pending }
            }
            (ResidentEtsStage::InfoBinaryBuild { descriptors, next, plan }, ResidentEtsStageOwnerForwardStorage::InfoBinaryBuild { plan: plan_storage }) => {
                ResidentEtsStageOwnerFlight::InfoBinaryBuild { descriptors, next, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (ResidentEtsStage::NewProjectHeirData { option_ordinal, name, options }, ResidentEtsStageOwnerForwardStorage::NewProjectHeirData {  }) => {
                ResidentEtsStageOwnerFlight::NewProjectHeirData { option_ordinal, name, options }
            }
            (ResidentEtsStage::NewDetachHeirData { name, options }, ResidentEtsStageOwnerForwardStorage::NewDetachHeirData {  }) => {
                ResidentEtsStageOwnerFlight::NewDetachHeirData { name, options }
            }
            (ResidentEtsStage::NewPrepare { name, options }, ResidentEtsStageOwnerForwardStorage::NewPrepare {  }) => {
                ResidentEtsStageOwnerFlight::NewPrepare { name, options }
            }
            (ResidentEtsStage::NewBuildResult { prepared, plan }, ResidentEtsStageOwnerForwardStorage::NewBuildResult { plan: plan_storage }) => {
                ResidentEtsStageOwnerFlight::NewBuildResult { prepared, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (ResidentEtsStage::NewCommit { prepared }, ResidentEtsStageOwnerForwardStorage::NewCommit {  }) => {
                ResidentEtsStageOwnerFlight::NewCommit { prepared }
            }
            (ResidentEtsStage::DeleteTable { receipt }, ResidentEtsStageOwnerForwardStorage::DeleteTable {  }) => {
                ResidentEtsStageOwnerFlight::DeleteTable { receipt }
            }
            (ResidentEtsStage::ClearBuildCount { receipt }, ResidentEtsStageOwnerForwardStorage::ClearBuildCount {  }) => {
                ResidentEtsStageOwnerFlight::ClearBuildCount { receipt }
            }
            (ResidentEtsStage::ClearCommit { receipt }, ResidentEtsStageOwnerForwardStorage::ClearCommit {  }) => {
                ResidentEtsStageOwnerFlight::ClearCommit { receipt }
            }
            (ResidentEtsStage::FoldStart { table }, ResidentEtsStageOwnerForwardStorage::FoldStart {  }) => {
                ResidentEtsStageOwnerFlight::FoldStart { table }
            }
            (ResidentEtsStage::FoldCursor { cursor }, ResidentEtsStageOwnerForwardStorage::FoldCursor {  }) => {
                ResidentEtsStageOwnerFlight::FoldCursor { cursor }
            }
            (ResidentEtsStage::FoldCallback { cursor }, ResidentEtsStageOwnerForwardStorage::FoldCallback {  }) => {
                ResidentEtsStageOwnerFlight::FoldCallback { cursor }
            }
            (ResidentEtsStage::MatchPatternDetach { table }, ResidentEtsStageOwnerForwardStorage::MatchPatternDetach {  }) => {
                ResidentEtsStageOwnerFlight::MatchPatternDetach { table }
            }
            (ResidentEtsStage::MatchPatternCompile { table }, ResidentEtsStageOwnerForwardStorage::MatchPatternCompile {  }) => {
                ResidentEtsStageOwnerFlight::MatchPatternCompile { table }
            }
            (ResidentEtsStage::PageBoundsCompare { table }, ResidentEtsStageOwnerForwardStorage::PageBoundsCompare {  }) => {
                ResidentEtsStageOwnerFlight::PageBoundsCompare { table }
            }
            (ResidentEtsStage::CompiledMatchSpecResult, ResidentEtsStageOwnerForwardStorage::CompiledMatchSpecResult {  }) => {
                ResidentEtsStageOwnerFlight::CompiledMatchSpecResult
            }
            (ResidentEtsStage::PageResumeProject { table }, ResidentEtsStageOwnerForwardStorage::PageResumeProject {  }) => {
                ResidentEtsStageOwnerFlight::PageResumeProject { table }
            }
            (ResidentEtsStage::PageRefreshTable, ResidentEtsStageOwnerForwardStorage::PageRefreshTable {  }) => {
                ResidentEtsStageOwnerFlight::PageRefreshTable
            }
            (ResidentEtsStage::PageCompare { cursor }, ResidentEtsStageOwnerForwardStorage::PageCompare {  }) => {
                ResidentEtsStageOwnerFlight::PageCompare { cursor }
            }
            (ResidentEtsStage::PageResult { cursor, session, next }, ResidentEtsStageOwnerForwardStorage::PageResult { session: session_storage }) => {
                ResidentEtsStageOwnerFlight::PageResult { cursor, session: <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::withdraw(session, session_storage), next }
            }
            (ResidentEtsStage::RunNext, ResidentEtsStageOwnerForwardStorage::RunNext {  }) => {
                ResidentEtsStageOwnerFlight::RunNext
            }
            (ResidentEtsStage::RunCandidateDetach, ResidentEtsStageOwnerForwardStorage::RunCandidateDetach {  }) => {
                ResidentEtsStageOwnerFlight::RunCandidateDetach
            }
            (ResidentEtsStage::RunCallback, ResidentEtsStageOwnerForwardStorage::RunCallback {  }) => {
                ResidentEtsStageOwnerFlight::RunCallback
            }
            (ResidentEtsStage::RunAttachNext, ResidentEtsStageOwnerForwardStorage::RunAttachNext {  }) => {
                ResidentEtsStageOwnerFlight::RunAttachNext
            }
            (ResidentEtsStage::RunAttachBuild, ResidentEtsStageOwnerForwardStorage::RunAttachBuild {  }) => {
                ResidentEtsStageOwnerFlight::RunAttachBuild
            }
            (ResidentEtsStage::SelectDeleteDrive, ResidentEtsStageOwnerForwardStorage::SelectDeleteDrive {  }) => {
                ResidentEtsStageOwnerFlight::SelectDeleteDrive
            }
            (ResidentEtsStage::SelectDeleteCount, ResidentEtsStageOwnerForwardStorage::SelectDeleteCount {  }) => {
                ResidentEtsStageOwnerFlight::SelectDeleteCount
            }
            (ResidentEtsStage::SelectCountResult { cursor }, ResidentEtsStageOwnerForwardStorage::SelectCountResult {  }) => {
                ResidentEtsStageOwnerFlight::SelectCountResult { cursor }
            }
            (ResidentEtsStage::Hash { table }, ResidentEtsStageOwnerForwardStorage::Hash {  }) => {
                ResidentEtsStageOwnerFlight::Hash { table }
            }
            (ResidentEtsStage::HashCandidates { table, route, candidate, collision_insertion }, ResidentEtsStageOwnerForwardStorage::HashCandidates {  }) => {
                ResidentEtsStageOwnerFlight::HashCandidates { table, route, candidate, collision_insertion }
            }
            (ResidentEtsStage::OrderedCandidates { table, step }, ResidentEtsStageOwnerForwardStorage::OrderedCandidates {  }) => {
                ResidentEtsStageOwnerFlight::OrderedCandidates { table, step }
            }
            (ResidentEtsStage::SelectedHash { table, selected }, ResidentEtsStageOwnerForwardStorage::SelectedHash {  }) => {
                ResidentEtsStageOwnerFlight::SelectedHash { table, selected }
            }
            (ResidentEtsStage::SelectedOrdered { table, selected }, ResidentEtsStageOwnerForwardStorage::SelectedOrdered {  }) => {
                ResidentEtsStageOwnerFlight::SelectedOrdered { table, selected }
            }
            (ResidentEtsStage::ProjectInsertKey { table }, ResidentEtsStageOwnerForwardStorage::ProjectInsertKey {  }) => {
                ResidentEtsStageOwnerFlight::ProjectInsertKey { table }
            }
            (ResidentEtsStage::LookupHash { cursor, owned }, ResidentEtsStageOwnerForwardStorage::LookupHash {  }) => {
                ResidentEtsStageOwnerFlight::LookupHash { cursor, owned }
            }
            (ResidentEtsStage::LookupOrdered { cursor, owned }, ResidentEtsStageOwnerForwardStorage::LookupOrdered {  }) => {
                ResidentEtsStageOwnerFlight::LookupOrdered { cursor, owned }
            }
            (ResidentEtsStage::TakeHash { cursor, owned, route }, ResidentEtsStageOwnerForwardStorage::TakeHash {  }) => {
                ResidentEtsStageOwnerFlight::TakeHash { cursor, owned, route }
            }
            (ResidentEtsStage::TakeOrdered { cursor, owned, route }, ResidentEtsStageOwnerForwardStorage::TakeOrdered {  }) => {
                ResidentEtsStageOwnerFlight::TakeOrdered { cursor, owned, route }
            }
            (ResidentEtsStage::LookupElementHash { cursor, owned, pending, remaining, bag }, ResidentEtsStageOwnerForwardStorage::LookupElementHash {  }) => {
                ResidentEtsStageOwnerFlight::LookupElementHash { cursor, owned, pending, remaining, bag }
            }
            (ResidentEtsStage::LookupElementOrdered { cursor, owned, pending, remaining, bag }, ResidentEtsStageOwnerForwardStorage::LookupElementOrdered {  }) => {
                ResidentEtsStageOwnerFlight::LookupElementOrdered { cursor, owned, pending, remaining, bag }
            }
            (ResidentEtsStage::BagObjects { table, selected, cursor, objects }, ResidentEtsStageOwnerForwardStorage::BagObjects {  }) => {
                ResidentEtsStageOwnerFlight::BagObjects { table, selected, cursor, objects }
            }
            (ResidentEtsStage::BagCandidates { table, selected, objects, candidate }, ResidentEtsStageOwnerForwardStorage::BagCandidates {  }) => {
                ResidentEtsStageOwnerFlight::BagCandidates { table, selected, objects, candidate }
            }
            (ResidentEtsStage::Missing { _retained_table }, ResidentEtsStageOwnerForwardStorage::Missing {  }) => {
                ResidentEtsStageOwnerFlight::Missing { _retained_table }
            }
            (ResidentEtsStage::MissingHashInsert { table, route, collision_insertion }, ResidentEtsStageOwnerForwardStorage::MissingHashInsert {  }) => {
                ResidentEtsStageOwnerFlight::MissingHashInsert { table, route, collision_insertion }
            }
            (ResidentEtsStage::MissingOrderedInsert { table, step }, ResidentEtsStageOwnerForwardStorage::MissingOrderedInsert {  }) => {
                ResidentEtsStageOwnerFlight::MissingOrderedInsert { table, step }
            }
            (ResidentEtsStage::InsertSources { route, key, object }, ResidentEtsStageOwnerForwardStorage::InsertSources {  }) => {
                ResidentEtsStageOwnerFlight::InsertSources { route, key, object }
            }
            (ResidentEtsStage::Delete { route }, ResidentEtsStageOwnerForwardStorage::Delete {  }) => {
                ResidentEtsStageOwnerFlight::Delete { route }
            }
            (ResidentEtsStage::CandidateImport { continuation, owned, plan }, ResidentEtsStageOwnerForwardStorage::CandidateImport { plan: plan_storage }) => {
                ResidentEtsStageOwnerFlight::CandidateImport { continuation, owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (ResidentEtsStage::ResultImport { owned, plan }, ResidentEtsStageOwnerForwardStorage::ResultImport { plan: plan_storage }) => {
                ResidentEtsStageOwnerFlight::ResultImport { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (ResidentEtsStage::TakeResultImport { owned, plan, route }, ResidentEtsStageOwnerForwardStorage::TakeResultImport { plan: plan_storage }) => {
                ResidentEtsStageOwnerFlight::TakeResultImport { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage), route }
            }
            (ResidentEtsStage::MatchResultPlan { session, next }, ResidentEtsStageOwnerForwardStorage::MatchResultPlan { session: session_storage }) => {
                ResidentEtsStageOwnerFlight::MatchResultPlan { session: <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::withdraw(session, session_storage), next }
            }
            (ResidentEtsStage::InsertNoop, ResidentEtsStageOwnerForwardStorage::InsertNoop {  }) => {
                ResidentEtsStageOwnerFlight::InsertNoop
            }
            (ResidentEtsStage::Ready, ResidentEtsStageOwnerForwardStorage::Ready {  }) => {
                ResidentEtsStageOwnerFlight::Ready
            }
            (ResidentEtsStage::Badarg, ResidentEtsStageOwnerForwardStorage::Badarg {  }) => {
                ResidentEtsStageOwnerFlight::Badarg
            }
            (ResidentEtsStage::SystemLimit, ResidentEtsStageOwnerForwardStorage::SystemLimit {  }) => {
                ResidentEtsStageOwnerFlight::SystemLimit
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentEtsStageOwnerFlight::DeleteObjectValidate { table }, ResidentEtsStageOwnerInverseStorage::DeleteObjectValidate {  }) => {
                ResidentEtsStage::DeleteObjectValidate { table }
            }
            (ResidentEtsStageOwnerFlight::DeleteObjectDetach { table }, ResidentEtsStageOwnerInverseStorage::DeleteObjectDetach {  }) => {
                ResidentEtsStage::DeleteObjectDetach { table }
            }
            (ResidentEtsStageOwnerFlight::ResolveTable, ResidentEtsStageOwnerInverseStorage::ResolveTable {  }) => {
                ResidentEtsStage::ResolveTable
            }
            (ResidentEtsStageOwnerFlight::RawStart { table }, ResidentEtsStageOwnerInverseStorage::RawStart {  }) => {
                ResidentEtsStage::RawStart { table }
            }
            (ResidentEtsStageOwnerFlight::RawKeys { cursor, ordered, seen_anchor, candidate_live }, ResidentEtsStageOwnerInverseStorage::RawKeys {  }) => {
                ResidentEtsStage::RawKeys { cursor, ordered, seen_anchor, candidate_live }
            }
            (ResidentEtsStageOwnerFlight::RawLookup { cursor, objects, owned }, ResidentEtsStageOwnerInverseStorage::RawLookup {  }) => {
                ResidentEtsStage::RawLookup { cursor, objects, owned }
            }
            (ResidentEtsStageOwnerFlight::SlotLookup { cursor, owned, complete }, ResidentEtsStageOwnerInverseStorage::SlotLookup {  }) => {
                ResidentEtsStage::SlotLookup { cursor, owned, complete }
            }
            (ResidentEtsStageOwnerFlight::RawEnd, ResidentEtsStageOwnerInverseStorage::RawEnd {  }) => {
                ResidentEtsStage::RawEnd
            }
            (ResidentEtsStageOwnerFlight::AllStart { request_identity }, ResidentEtsStageOwnerInverseStorage::AllStart {  }) => {
                ResidentEtsStage::AllStart { request_identity }
            }
            (ResidentEtsStageOwnerFlight::AllBuild { snapshot, next, plan, replies }, ResidentEtsStageOwnerInverseStorage::AllBuild { plan: plan_storage }) => {
                ResidentEtsStage::AllBuild { snapshot, next, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage), replies }
            }
            (ResidentEtsStageOwnerFlight::InfoBuild { value }, ResidentEtsStageOwnerInverseStorage::InfoBuild {  }) => {
                ResidentEtsStage::InfoBuild { value }
            }
            (ResidentEtsStageOwnerFlight::InfoFixationStart { table, monotonic }, ResidentEtsStageOwnerInverseStorage::InfoFixationStart {  }) => {
                ResidentEtsStage::InfoFixationStart { table, monotonic }
            }
            (ResidentEtsStageOwnerFlight::InfoFixation { observation, monotonic, phase, plan }, ResidentEtsStageOwnerInverseStorage::InfoFixation { plan: plan_storage }) => {
                ResidentEtsStage::InfoFixation { observation, monotonic, phase, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (ResidentEtsStageOwnerFlight::FixationBuild { receipt, displaced, ready }, ResidentEtsStageOwnerInverseStorage::FixationBuild {  }) => {
                ResidentEtsStage::FixationBuild { receipt, displaced, ready }
            }
            (ResidentEtsStageOwnerFlight::RenameBuild { receipt, value }, ResidentEtsStageOwnerInverseStorage::RenameBuild {  }) => {
                ResidentEtsStage::RenameBuild { receipt, value }
            }
            (ResidentEtsStageOwnerFlight::SetOptions { source, phase }, ResidentEtsStageOwnerInverseStorage::SetOptions {  }) => {
                ResidentEtsStage::SetOptions { source, phase }
            }
            (ResidentEtsStageOwnerFlight::GiveAway { receipt, recipient_qualified }, ResidentEtsStageOwnerInverseStorage::GiveAway {  }) => {
                ResidentEtsStage::GiveAway { receipt, recipient_qualified }
            }
            (ResidentEtsStageOwnerFlight::SetOptionsBuild { receipt, value }, ResidentEtsStageOwnerInverseStorage::SetOptionsBuild {  }) => {
                ResidentEtsStage::SetOptionsBuild { receipt, value }
            }
            (ResidentEtsStageOwnerFlight::InfoBinaryStart { source }, ResidentEtsStageOwnerInverseStorage::InfoBinaryStart {  }) => {
                ResidentEtsStage::InfoBinaryStart { source }
            }
            (ResidentEtsStageOwnerFlight::InfoBinaryScan { cursor, descriptors, pending }, ResidentEtsStageOwnerInverseStorage::InfoBinaryScan {  }) => {
                ResidentEtsStage::InfoBinaryScan { cursor, descriptors, pending }
            }
            (ResidentEtsStageOwnerFlight::InfoBinaryBuild { descriptors, next, plan }, ResidentEtsStageOwnerInverseStorage::InfoBinaryBuild { plan: plan_storage }) => {
                ResidentEtsStage::InfoBinaryBuild { descriptors, next, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (ResidentEtsStageOwnerFlight::NewProjectHeirData { option_ordinal, name, options }, ResidentEtsStageOwnerInverseStorage::NewProjectHeirData {  }) => {
                ResidentEtsStage::NewProjectHeirData { option_ordinal, name, options }
            }
            (ResidentEtsStageOwnerFlight::NewDetachHeirData { name, options }, ResidentEtsStageOwnerInverseStorage::NewDetachHeirData {  }) => {
                ResidentEtsStage::NewDetachHeirData { name, options }
            }
            (ResidentEtsStageOwnerFlight::NewPrepare { name, options }, ResidentEtsStageOwnerInverseStorage::NewPrepare {  }) => {
                ResidentEtsStage::NewPrepare { name, options }
            }
            (ResidentEtsStageOwnerFlight::NewBuildResult { prepared, plan }, ResidentEtsStageOwnerInverseStorage::NewBuildResult { plan: plan_storage }) => {
                ResidentEtsStage::NewBuildResult { prepared, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (ResidentEtsStageOwnerFlight::NewCommit { prepared }, ResidentEtsStageOwnerInverseStorage::NewCommit {  }) => {
                ResidentEtsStage::NewCommit { prepared }
            }
            (ResidentEtsStageOwnerFlight::DeleteTable { receipt }, ResidentEtsStageOwnerInverseStorage::DeleteTable {  }) => {
                ResidentEtsStage::DeleteTable { receipt }
            }
            (ResidentEtsStageOwnerFlight::ClearBuildCount { receipt }, ResidentEtsStageOwnerInverseStorage::ClearBuildCount {  }) => {
                ResidentEtsStage::ClearBuildCount { receipt }
            }
            (ResidentEtsStageOwnerFlight::ClearCommit { receipt }, ResidentEtsStageOwnerInverseStorage::ClearCommit {  }) => {
                ResidentEtsStage::ClearCommit { receipt }
            }
            (ResidentEtsStageOwnerFlight::FoldStart { table }, ResidentEtsStageOwnerInverseStorage::FoldStart {  }) => {
                ResidentEtsStage::FoldStart { table }
            }
            (ResidentEtsStageOwnerFlight::FoldCursor { cursor }, ResidentEtsStageOwnerInverseStorage::FoldCursor {  }) => {
                ResidentEtsStage::FoldCursor { cursor }
            }
            (ResidentEtsStageOwnerFlight::FoldCallback { cursor }, ResidentEtsStageOwnerInverseStorage::FoldCallback {  }) => {
                ResidentEtsStage::FoldCallback { cursor }
            }
            (ResidentEtsStageOwnerFlight::MatchPatternDetach { table }, ResidentEtsStageOwnerInverseStorage::MatchPatternDetach {  }) => {
                ResidentEtsStage::MatchPatternDetach { table }
            }
            (ResidentEtsStageOwnerFlight::MatchPatternCompile { table }, ResidentEtsStageOwnerInverseStorage::MatchPatternCompile {  }) => {
                ResidentEtsStage::MatchPatternCompile { table }
            }
            (ResidentEtsStageOwnerFlight::PageBoundsCompare { table }, ResidentEtsStageOwnerInverseStorage::PageBoundsCompare {  }) => {
                ResidentEtsStage::PageBoundsCompare { table }
            }
            (ResidentEtsStageOwnerFlight::CompiledMatchSpecResult, ResidentEtsStageOwnerInverseStorage::CompiledMatchSpecResult {  }) => {
                ResidentEtsStage::CompiledMatchSpecResult
            }
            (ResidentEtsStageOwnerFlight::PageResumeProject { table }, ResidentEtsStageOwnerInverseStorage::PageResumeProject {  }) => {
                ResidentEtsStage::PageResumeProject { table }
            }
            (ResidentEtsStageOwnerFlight::PageRefreshTable, ResidentEtsStageOwnerInverseStorage::PageRefreshTable {  }) => {
                ResidentEtsStage::PageRefreshTable
            }
            (ResidentEtsStageOwnerFlight::PageCompare { cursor }, ResidentEtsStageOwnerInverseStorage::PageCompare {  }) => {
                ResidentEtsStage::PageCompare { cursor }
            }
            (ResidentEtsStageOwnerFlight::PageResult { cursor, session, next }, ResidentEtsStageOwnerInverseStorage::PageResult { session: session_storage }) => {
                ResidentEtsStage::PageResult { cursor, session: <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::restore(session, session_storage), next }
            }
            (ResidentEtsStageOwnerFlight::RunNext, ResidentEtsStageOwnerInverseStorage::RunNext {  }) => {
                ResidentEtsStage::RunNext
            }
            (ResidentEtsStageOwnerFlight::RunCandidateDetach, ResidentEtsStageOwnerInverseStorage::RunCandidateDetach {  }) => {
                ResidentEtsStage::RunCandidateDetach
            }
            (ResidentEtsStageOwnerFlight::RunCallback, ResidentEtsStageOwnerInverseStorage::RunCallback {  }) => {
                ResidentEtsStage::RunCallback
            }
            (ResidentEtsStageOwnerFlight::RunAttachNext, ResidentEtsStageOwnerInverseStorage::RunAttachNext {  }) => {
                ResidentEtsStage::RunAttachNext
            }
            (ResidentEtsStageOwnerFlight::RunAttachBuild, ResidentEtsStageOwnerInverseStorage::RunAttachBuild {  }) => {
                ResidentEtsStage::RunAttachBuild
            }
            (ResidentEtsStageOwnerFlight::SelectDeleteDrive, ResidentEtsStageOwnerInverseStorage::SelectDeleteDrive {  }) => {
                ResidentEtsStage::SelectDeleteDrive
            }
            (ResidentEtsStageOwnerFlight::SelectDeleteCount, ResidentEtsStageOwnerInverseStorage::SelectDeleteCount {  }) => {
                ResidentEtsStage::SelectDeleteCount
            }
            (ResidentEtsStageOwnerFlight::SelectCountResult { cursor }, ResidentEtsStageOwnerInverseStorage::SelectCountResult {  }) => {
                ResidentEtsStage::SelectCountResult { cursor }
            }
            (ResidentEtsStageOwnerFlight::Hash { table }, ResidentEtsStageOwnerInverseStorage::Hash {  }) => {
                ResidentEtsStage::Hash { table }
            }
            (ResidentEtsStageOwnerFlight::HashCandidates { table, route, candidate, collision_insertion }, ResidentEtsStageOwnerInverseStorage::HashCandidates {  }) => {
                ResidentEtsStage::HashCandidates { table, route, candidate, collision_insertion }
            }
            (ResidentEtsStageOwnerFlight::OrderedCandidates { table, step }, ResidentEtsStageOwnerInverseStorage::OrderedCandidates {  }) => {
                ResidentEtsStage::OrderedCandidates { table, step }
            }
            (ResidentEtsStageOwnerFlight::SelectedHash { table, selected }, ResidentEtsStageOwnerInverseStorage::SelectedHash {  }) => {
                ResidentEtsStage::SelectedHash { table, selected }
            }
            (ResidentEtsStageOwnerFlight::SelectedOrdered { table, selected }, ResidentEtsStageOwnerInverseStorage::SelectedOrdered {  }) => {
                ResidentEtsStage::SelectedOrdered { table, selected }
            }
            (ResidentEtsStageOwnerFlight::ProjectInsertKey { table }, ResidentEtsStageOwnerInverseStorage::ProjectInsertKey {  }) => {
                ResidentEtsStage::ProjectInsertKey { table }
            }
            (ResidentEtsStageOwnerFlight::LookupHash { cursor, owned }, ResidentEtsStageOwnerInverseStorage::LookupHash {  }) => {
                ResidentEtsStage::LookupHash { cursor, owned }
            }
            (ResidentEtsStageOwnerFlight::LookupOrdered { cursor, owned }, ResidentEtsStageOwnerInverseStorage::LookupOrdered {  }) => {
                ResidentEtsStage::LookupOrdered { cursor, owned }
            }
            (ResidentEtsStageOwnerFlight::TakeHash { cursor, owned, route }, ResidentEtsStageOwnerInverseStorage::TakeHash {  }) => {
                ResidentEtsStage::TakeHash { cursor, owned, route }
            }
            (ResidentEtsStageOwnerFlight::TakeOrdered { cursor, owned, route }, ResidentEtsStageOwnerInverseStorage::TakeOrdered {  }) => {
                ResidentEtsStage::TakeOrdered { cursor, owned, route }
            }
            (ResidentEtsStageOwnerFlight::LookupElementHash { cursor, owned, pending, remaining, bag }, ResidentEtsStageOwnerInverseStorage::LookupElementHash {  }) => {
                ResidentEtsStage::LookupElementHash { cursor, owned, pending, remaining, bag }
            }
            (ResidentEtsStageOwnerFlight::LookupElementOrdered { cursor, owned, pending, remaining, bag }, ResidentEtsStageOwnerInverseStorage::LookupElementOrdered {  }) => {
                ResidentEtsStage::LookupElementOrdered { cursor, owned, pending, remaining, bag }
            }
            (ResidentEtsStageOwnerFlight::BagObjects { table, selected, cursor, objects }, ResidentEtsStageOwnerInverseStorage::BagObjects {  }) => {
                ResidentEtsStage::BagObjects { table, selected, cursor, objects }
            }
            (ResidentEtsStageOwnerFlight::BagCandidates { table, selected, objects, candidate }, ResidentEtsStageOwnerInverseStorage::BagCandidates {  }) => {
                ResidentEtsStage::BagCandidates { table, selected, objects, candidate }
            }
            (ResidentEtsStageOwnerFlight::Missing { _retained_table }, ResidentEtsStageOwnerInverseStorage::Missing {  }) => {
                ResidentEtsStage::Missing { _retained_table }
            }
            (ResidentEtsStageOwnerFlight::MissingHashInsert { table, route, collision_insertion }, ResidentEtsStageOwnerInverseStorage::MissingHashInsert {  }) => {
                ResidentEtsStage::MissingHashInsert { table, route, collision_insertion }
            }
            (ResidentEtsStageOwnerFlight::MissingOrderedInsert { table, step }, ResidentEtsStageOwnerInverseStorage::MissingOrderedInsert {  }) => {
                ResidentEtsStage::MissingOrderedInsert { table, step }
            }
            (ResidentEtsStageOwnerFlight::InsertSources { route, key, object }, ResidentEtsStageOwnerInverseStorage::InsertSources {  }) => {
                ResidentEtsStage::InsertSources { route, key, object }
            }
            (ResidentEtsStageOwnerFlight::Delete { route }, ResidentEtsStageOwnerInverseStorage::Delete {  }) => {
                ResidentEtsStage::Delete { route }
            }
            (ResidentEtsStageOwnerFlight::CandidateImport { continuation, owned, plan }, ResidentEtsStageOwnerInverseStorage::CandidateImport { plan: plan_storage }) => {
                ResidentEtsStage::CandidateImport { continuation, owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (ResidentEtsStageOwnerFlight::ResultImport { owned, plan }, ResidentEtsStageOwnerInverseStorage::ResultImport { plan: plan_storage }) => {
                ResidentEtsStage::ResultImport { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (ResidentEtsStageOwnerFlight::TakeResultImport { owned, plan, route }, ResidentEtsStageOwnerInverseStorage::TakeResultImport { plan: plan_storage }) => {
                ResidentEtsStage::TakeResultImport { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage), route }
            }
            (ResidentEtsStageOwnerFlight::MatchResultPlan { session, next }, ResidentEtsStageOwnerInverseStorage::MatchResultPlan { session: session_storage }) => {
                ResidentEtsStage::MatchResultPlan { session: <dreamvm_term::SelectedTermBuildSession as crate::resident_owner_transfer::Custody>::restore(session, session_storage), next }
            }
            (ResidentEtsStageOwnerFlight::InsertNoop, ResidentEtsStageOwnerInverseStorage::InsertNoop {  }) => {
                ResidentEtsStage::InsertNoop
            }
            (ResidentEtsStageOwnerFlight::Ready, ResidentEtsStageOwnerInverseStorage::Ready {  }) => {
                ResidentEtsStage::Ready
            }
            (ResidentEtsStageOwnerFlight::Badarg, ResidentEtsStageOwnerInverseStorage::Badarg {  }) => {
                ResidentEtsStage::Badarg
            }
            (ResidentEtsStageOwnerFlight::SystemLimit, ResidentEtsStageOwnerInverseStorage::SystemLimit {  }) => {
                ResidentEtsStage::SystemLimit
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum ResidentNifInitStageOwnerFlight {
    AwaitingDetach,
    Detaching(
        crate::resident_owner_transfer::Flight<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    ),
    BuildingDocument(OwnedTermDocumentSession),
    CallbackReady {
        source: OwnedTerm,
        document: TermDocument,
    },
    CallbackComplete {
        source: OwnedTerm,
        transaction: Option<dreamvm_resources::NativeResourceTransaction>,
        effects: std::collections::VecDeque<ResidentNifInitEffect>,
    },
}

pub(crate) enum ResidentNifInitStageOwnerForwardStorage {
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Forward<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    BuildingDocument {},
    CallbackReady {},
    CallbackComplete {},
}

pub(crate) enum ResidentNifInitStageOwnerInverseStorage {
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Inverse<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    BuildingDocument {},
    CallbackReady {},
    CallbackComplete {},
}

impl crate::resident_owner_transfer::Custody for ResidentNifInitStage {
    type Flight = ResidentNifInitStageOwnerFlight;

    type Forward = ResidentNifInitStageOwnerForwardStorage;

    type Inverse = ResidentNifInitStageOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentNifInitStage::AwaitingDetach => Ok((
                ResidentNifInitStageOwnerForwardStorage::AwaitingDetach {},
                ResidentNifInitStageOwnerInverseStorage::AwaitingDetach {},
            )),
            ResidentNifInitStage::Detaching(f0) => {
                let (f0_forward, f0_inverse) = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    ResidentNifInitStageOwnerForwardStorage::Detaching { f0: f0_forward },
                    ResidentNifInitStageOwnerInverseStorage::Detaching { f0: f0_inverse },
                ))
            }
            ResidentNifInitStage::BuildingDocument(_) => Ok((
                ResidentNifInitStageOwnerForwardStorage::BuildingDocument {},
                ResidentNifInitStageOwnerInverseStorage::BuildingDocument {},
            )),
            ResidentNifInitStage::CallbackReady { .. } => Ok((
                ResidentNifInitStageOwnerForwardStorage::CallbackReady {},
                ResidentNifInitStageOwnerInverseStorage::CallbackReady {},
            )),
            ResidentNifInitStage::CallbackComplete { .. } => Ok((
                ResidentNifInitStageOwnerForwardStorage::CallbackComplete {},
                ResidentNifInitStageOwnerInverseStorage::CallbackComplete {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentNifInitStageOwnerFlight::AwaitingDetach => {
                Ok(ResidentNifInitStageOwnerInverseStorage::AwaitingDetach {})
            }
            ResidentNifInitStageOwnerFlight::Detaching(f0) => {
                let f0_storage = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(ResidentNifInitStageOwnerInverseStorage::Detaching { f0: f0_storage })
            }
            ResidentNifInitStageOwnerFlight::BuildingDocument(_) => {
                Ok(ResidentNifInitStageOwnerInverseStorage::BuildingDocument {})
            }
            ResidentNifInitStageOwnerFlight::CallbackReady { .. } => {
                Ok(ResidentNifInitStageOwnerInverseStorage::CallbackReady {})
            }
            ResidentNifInitStageOwnerFlight::CallbackComplete { .. } => {
                Ok(ResidentNifInitStageOwnerInverseStorage::CallbackComplete {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentNifInitStageOwnerFlight::AwaitingDetach => Ok(()),
            ResidentNifInitStageOwnerFlight::Detaching(f0) => {
                <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentNifInitStageOwnerFlight::BuildingDocument(_) => Ok(()),
            ResidentNifInitStageOwnerFlight::CallbackReady { .. } => Ok(()),
            ResidentNifInitStageOwnerFlight::CallbackComplete { .. } => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentNifInitStage::AwaitingDetach, ResidentNifInitStageOwnerForwardStorage::AwaitingDetach {  }) => {
                ResidentNifInitStageOwnerFlight::AwaitingDetach
            }
            (ResidentNifInitStage::Detaching(f0), ResidentNifInitStageOwnerForwardStorage::Detaching { f0: f0_storage }) => {
                ResidentNifInitStageOwnerFlight::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentNifInitStage::BuildingDocument(f0), ResidentNifInitStageOwnerForwardStorage::BuildingDocument {  }) => {
                ResidentNifInitStageOwnerFlight::BuildingDocument(f0)
            }
            (ResidentNifInitStage::CallbackReady { source, document }, ResidentNifInitStageOwnerForwardStorage::CallbackReady {  }) => {
                ResidentNifInitStageOwnerFlight::CallbackReady { source, document }
            }
            (ResidentNifInitStage::CallbackComplete { source, transaction, effects }, ResidentNifInitStageOwnerForwardStorage::CallbackComplete {  }) => {
                ResidentNifInitStageOwnerFlight::CallbackComplete { source, transaction, effects }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentNifInitStageOwnerFlight::AwaitingDetach, ResidentNifInitStageOwnerInverseStorage::AwaitingDetach {  }) => {
                ResidentNifInitStage::AwaitingDetach
            }
            (ResidentNifInitStageOwnerFlight::Detaching(f0), ResidentNifInitStageOwnerInverseStorage::Detaching { f0: f0_storage }) => {
                ResidentNifInitStage::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentNifInitStageOwnerFlight::BuildingDocument(f0), ResidentNifInitStageOwnerInverseStorage::BuildingDocument {  }) => {
                ResidentNifInitStage::BuildingDocument(f0)
            }
            (ResidentNifInitStageOwnerFlight::CallbackReady { source, document }, ResidentNifInitStageOwnerInverseStorage::CallbackReady {  }) => {
                ResidentNifInitStage::CallbackReady { source, document }
            }
            (ResidentNifInitStageOwnerFlight::CallbackComplete { source, transaction, effects }, ResidentNifInitStageOwnerInverseStorage::CallbackComplete {  }) => {
                ResidentNifInitStage::CallbackComplete { source, transaction, effects }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum ResidentPersistentTermStageOwnerFlight {
    AwaitingDetach,
    Detaching(
        crate::resident_owner_transfer::Flight<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    ),
    SourcesReady,
    Snapshot {
        cursor: dreamvm_term::ResidentPersistentTermSnapshot,
        roots: Vec<dreamvm_term::OwnedTerm>,
    },
    Info {
        cursor: dreamvm_term::ResidentPersistentTermInfoCursor,
    },
    InfoReady {
        count: usize,
        memory_bytes: u64,
    },
    OwnedResult(Option<dreamvm_term::OwnedTerm>),
    Import {
        owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
    Ready,
    Badarg,
}

pub(crate) enum ResidentPersistentTermStageOwnerForwardStorage {
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Forward<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    SourcesReady {},
    Snapshot {},
    Info {},
    InfoReady {},
    OwnedResult {},
    Import {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
    Ready {},
    Badarg {},
}

pub(crate) enum ResidentPersistentTermStageOwnerInverseStorage {
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Inverse<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    SourcesReady {},
    Snapshot {},
    Info {},
    InfoReady {},
    OwnedResult {},
    Import {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
    Ready {},
    Badarg {},
}

impl crate::resident_owner_transfer::Custody for ResidentPersistentTermStage {
    type Flight = ResidentPersistentTermStageOwnerFlight;

    type Forward = ResidentPersistentTermStageOwnerForwardStorage;

    type Inverse = ResidentPersistentTermStageOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentPersistentTermStage::AwaitingDetach => Ok((
                ResidentPersistentTermStageOwnerForwardStorage::AwaitingDetach {},
                ResidentPersistentTermStageOwnerInverseStorage::AwaitingDetach {},
            )),
            ResidentPersistentTermStage::Detaching(f0) => {
                let (f0_forward, f0_inverse) = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    ResidentPersistentTermStageOwnerForwardStorage::Detaching { f0: f0_forward },
                    ResidentPersistentTermStageOwnerInverseStorage::Detaching { f0: f0_inverse },
                ))
            }
            ResidentPersistentTermStage::SourcesReady => Ok((
                ResidentPersistentTermStageOwnerForwardStorage::SourcesReady {},
                ResidentPersistentTermStageOwnerInverseStorage::SourcesReady {},
            )),
            ResidentPersistentTermStage::Snapshot { .. } => Ok((
                ResidentPersistentTermStageOwnerForwardStorage::Snapshot {},
                ResidentPersistentTermStageOwnerInverseStorage::Snapshot {},
            )),
            ResidentPersistentTermStage::Info { .. } => Ok((
                ResidentPersistentTermStageOwnerForwardStorage::Info {},
                ResidentPersistentTermStageOwnerInverseStorage::Info {},
            )),
            ResidentPersistentTermStage::InfoReady { .. } => Ok((
                ResidentPersistentTermStageOwnerForwardStorage::InfoReady {},
                ResidentPersistentTermStageOwnerInverseStorage::InfoReady {},
            )),
            ResidentPersistentTermStage::OwnedResult(_) => Ok((
                ResidentPersistentTermStageOwnerForwardStorage::OwnedResult {},
                ResidentPersistentTermStageOwnerInverseStorage::OwnedResult {},
            )),
            ResidentPersistentTermStage::Import { plan, .. } => {
                let (plan_forward, plan_inverse) = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(plan, scope, lease)?;
                Ok((
                    ResidentPersistentTermStageOwnerForwardStorage::Import { plan: plan_forward },
                    ResidentPersistentTermStageOwnerInverseStorage::Import { plan: plan_inverse },
                ))
            }
            ResidentPersistentTermStage::Ready => Ok((
                ResidentPersistentTermStageOwnerForwardStorage::Ready {},
                ResidentPersistentTermStageOwnerInverseStorage::Ready {},
            )),
            ResidentPersistentTermStage::Badarg => Ok((
                ResidentPersistentTermStageOwnerForwardStorage::Badarg {},
                ResidentPersistentTermStageOwnerInverseStorage::Badarg {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentPersistentTermStageOwnerFlight::AwaitingDetach => {
                Ok(ResidentPersistentTermStageOwnerInverseStorage::AwaitingDetach {})
            }
            ResidentPersistentTermStageOwnerFlight::Detaching(f0) => {
                let f0_storage = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(ResidentPersistentTermStageOwnerInverseStorage::Detaching { f0: f0_storage })
            }
            ResidentPersistentTermStageOwnerFlight::SourcesReady => {
                Ok(ResidentPersistentTermStageOwnerInverseStorage::SourcesReady {})
            }
            ResidentPersistentTermStageOwnerFlight::Snapshot { .. } => {
                Ok(ResidentPersistentTermStageOwnerInverseStorage::Snapshot {})
            }
            ResidentPersistentTermStageOwnerFlight::Info { .. } => {
                Ok(ResidentPersistentTermStageOwnerInverseStorage::Info {})
            }
            ResidentPersistentTermStageOwnerFlight::InfoReady { .. } => {
                Ok(ResidentPersistentTermStageOwnerInverseStorage::InfoReady {})
            }
            ResidentPersistentTermStageOwnerFlight::OwnedResult(_) => {
                Ok(ResidentPersistentTermStageOwnerInverseStorage::OwnedResult {})
            }
            ResidentPersistentTermStageOwnerFlight::Import { plan, .. } => {
                let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentPersistentTermStageOwnerInverseStorage::Import { plan: plan_storage })
            }
            ResidentPersistentTermStageOwnerFlight::Ready => {
                Ok(ResidentPersistentTermStageOwnerInverseStorage::Ready {})
            }
            ResidentPersistentTermStageOwnerFlight::Badarg => {
                Ok(ResidentPersistentTermStageOwnerInverseStorage::Badarg {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentPersistentTermStageOwnerFlight::AwaitingDetach => Ok(()),
            ResidentPersistentTermStageOwnerFlight::Detaching(f0) => {
                <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentPersistentTermStageOwnerFlight::SourcesReady => Ok(()),
            ResidentPersistentTermStageOwnerFlight::Snapshot { .. } => Ok(()),
            ResidentPersistentTermStageOwnerFlight::Info { .. } => Ok(()),
            ResidentPersistentTermStageOwnerFlight::InfoReady { .. } => Ok(()),
            ResidentPersistentTermStageOwnerFlight::OwnedResult(_) => Ok(()),
            ResidentPersistentTermStageOwnerFlight::Import { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentPersistentTermStageOwnerFlight::Ready => Ok(()),
            ResidentPersistentTermStageOwnerFlight::Badarg => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentPersistentTermStage::AwaitingDetach, ResidentPersistentTermStageOwnerForwardStorage::AwaitingDetach {  }) => {
                ResidentPersistentTermStageOwnerFlight::AwaitingDetach
            }
            (ResidentPersistentTermStage::Detaching(f0), ResidentPersistentTermStageOwnerForwardStorage::Detaching { f0: f0_storage }) => {
                ResidentPersistentTermStageOwnerFlight::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentPersistentTermStage::SourcesReady, ResidentPersistentTermStageOwnerForwardStorage::SourcesReady {  }) => {
                ResidentPersistentTermStageOwnerFlight::SourcesReady
            }
            (ResidentPersistentTermStage::Snapshot { cursor, roots }, ResidentPersistentTermStageOwnerForwardStorage::Snapshot {  }) => {
                ResidentPersistentTermStageOwnerFlight::Snapshot { cursor, roots }
            }
            (ResidentPersistentTermStage::Info { cursor }, ResidentPersistentTermStageOwnerForwardStorage::Info {  }) => {
                ResidentPersistentTermStageOwnerFlight::Info { cursor }
            }
            (ResidentPersistentTermStage::InfoReady { count, memory_bytes }, ResidentPersistentTermStageOwnerForwardStorage::InfoReady {  }) => {
                ResidentPersistentTermStageOwnerFlight::InfoReady { count, memory_bytes }
            }
            (ResidentPersistentTermStage::OwnedResult(f0), ResidentPersistentTermStageOwnerForwardStorage::OwnedResult {  }) => {
                ResidentPersistentTermStageOwnerFlight::OwnedResult(f0)
            }
            (ResidentPersistentTermStage::Import { owned, plan }, ResidentPersistentTermStageOwnerForwardStorage::Import { plan: plan_storage }) => {
                ResidentPersistentTermStageOwnerFlight::Import { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (ResidentPersistentTermStage::Ready, ResidentPersistentTermStageOwnerForwardStorage::Ready {  }) => {
                ResidentPersistentTermStageOwnerFlight::Ready
            }
            (ResidentPersistentTermStage::Badarg, ResidentPersistentTermStageOwnerForwardStorage::Badarg {  }) => {
                ResidentPersistentTermStageOwnerFlight::Badarg
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentPersistentTermStageOwnerFlight::AwaitingDetach, ResidentPersistentTermStageOwnerInverseStorage::AwaitingDetach {  }) => {
                ResidentPersistentTermStage::AwaitingDetach
            }
            (ResidentPersistentTermStageOwnerFlight::Detaching(f0), ResidentPersistentTermStageOwnerInverseStorage::Detaching { f0: f0_storage }) => {
                ResidentPersistentTermStage::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentPersistentTermStageOwnerFlight::SourcesReady, ResidentPersistentTermStageOwnerInverseStorage::SourcesReady {  }) => {
                ResidentPersistentTermStage::SourcesReady
            }
            (ResidentPersistentTermStageOwnerFlight::Snapshot { cursor, roots }, ResidentPersistentTermStageOwnerInverseStorage::Snapshot {  }) => {
                ResidentPersistentTermStage::Snapshot { cursor, roots }
            }
            (ResidentPersistentTermStageOwnerFlight::Info { cursor }, ResidentPersistentTermStageOwnerInverseStorage::Info {  }) => {
                ResidentPersistentTermStage::Info { cursor }
            }
            (ResidentPersistentTermStageOwnerFlight::InfoReady { count, memory_bytes }, ResidentPersistentTermStageOwnerInverseStorage::InfoReady {  }) => {
                ResidentPersistentTermStage::InfoReady { count, memory_bytes }
            }
            (ResidentPersistentTermStageOwnerFlight::OwnedResult(f0), ResidentPersistentTermStageOwnerInverseStorage::OwnedResult {  }) => {
                ResidentPersistentTermStage::OwnedResult(f0)
            }
            (ResidentPersistentTermStageOwnerFlight::Import { owned, plan }, ResidentPersistentTermStageOwnerInverseStorage::Import { plan: plan_storage }) => {
                ResidentPersistentTermStage::Import { owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (ResidentPersistentTermStageOwnerFlight::Ready, ResidentPersistentTermStageOwnerInverseStorage::Ready {  }) => {
                ResidentPersistentTermStage::Ready
            }
            (ResidentPersistentTermStageOwnerFlight::Badarg, ResidentPersistentTermStageOwnerInverseStorage::Badarg {  }) => {
                ResidentPersistentTermStage::Badarg
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum ResidentPortSourceStageOwnerFlight {
    Detaching(
        crate::resident_owner_transfer::Flight<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    ),
    PreparedOpenResult(ProcessWord),
}

pub(crate) enum ResidentPortSourceStageOwnerForwardStorage {
    Detaching {
        f0: crate::resident_owner_transfer::Forward<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    PreparedOpenResult {},
}

pub(crate) enum ResidentPortSourceStageOwnerInverseStorage {
    Detaching {
        f0: crate::resident_owner_transfer::Inverse<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    PreparedOpenResult {},
}

impl crate::resident_owner_transfer::Custody for ResidentPortSourceStage {
    type Flight = ResidentPortSourceStageOwnerFlight;

    type Forward = ResidentPortSourceStageOwnerForwardStorage;

    type Inverse = ResidentPortSourceStageOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentPortSourceStage::Detaching(f0) => {
                let (f0_forward, f0_inverse) = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    ResidentPortSourceStageOwnerForwardStorage::Detaching { f0: f0_forward },
                    ResidentPortSourceStageOwnerInverseStorage::Detaching { f0: f0_inverse },
                ))
            }
            ResidentPortSourceStage::PreparedOpenResult(_) => Ok((
                ResidentPortSourceStageOwnerForwardStorage::PreparedOpenResult {},
                ResidentPortSourceStageOwnerInverseStorage::PreparedOpenResult {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentPortSourceStageOwnerFlight::Detaching(f0) => {
                let f0_storage = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(ResidentPortSourceStageOwnerInverseStorage::Detaching { f0: f0_storage })
            }
            ResidentPortSourceStageOwnerFlight::PreparedOpenResult(_) => {
                Ok(ResidentPortSourceStageOwnerInverseStorage::PreparedOpenResult {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentPortSourceStageOwnerFlight::Detaching(f0) => {
                <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentPortSourceStageOwnerFlight::PreparedOpenResult(_) => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentPortSourceStage::Detaching(f0), ResidentPortSourceStageOwnerForwardStorage::Detaching { f0: f0_storage }) => {
                ResidentPortSourceStageOwnerFlight::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentPortSourceStage::PreparedOpenResult(f0), ResidentPortSourceStageOwnerForwardStorage::PreparedOpenResult {  }) => {
                ResidentPortSourceStageOwnerFlight::PreparedOpenResult(f0)
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentPortSourceStageOwnerFlight::Detaching(f0), ResidentPortSourceStageOwnerInverseStorage::Detaching { f0: f0_storage }) => {
                ResidentPortSourceStage::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentPortSourceStageOwnerFlight::PreparedOpenResult(f0), ResidentPortSourceStageOwnerInverseStorage::PreparedOpenResult {  }) => {
                ResidentPortSourceStage::PreparedOpenResult(f0)
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

pub(crate) enum ResidentStatelessBifOnceTerminalOwnerFlight {
    RootlessBuild(crate::resident_owner_transfer::Flight<PreparedTermBuildPlan>),
    Exception(ExceptionSpec),
    MapSizeBadmap,
}

pub(crate) enum ResidentStatelessBifOnceTerminalOwnerForwardStorage {
    RootlessBuild {
        f0: crate::resident_owner_transfer::Forward<PreparedTermBuildPlan>,
    },
    Exception {},
    MapSizeBadmap {},
}

pub(crate) enum ResidentStatelessBifOnceTerminalOwnerInverseStorage {
    RootlessBuild {
        f0: crate::resident_owner_transfer::Inverse<PreparedTermBuildPlan>,
    },
    Exception {},
    MapSizeBadmap {},
}

impl crate::resident_owner_transfer::Custody for ResidentStatelessBifOnceTerminal {
    type Flight = ResidentStatelessBifOnceTerminalOwnerFlight;

    type Forward = ResidentStatelessBifOnceTerminalOwnerForwardStorage;

    type Inverse = ResidentStatelessBifOnceTerminalOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentStatelessBifOnceTerminal::RootlessBuild(f0) => {
                let (f0_forward, f0_inverse) =
                    <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::prepare(
                        f0, scope, lease,
                    )?;
                Ok((
                    ResidentStatelessBifOnceTerminalOwnerForwardStorage::RootlessBuild {
                        f0: f0_forward,
                    },
                    ResidentStatelessBifOnceTerminalOwnerInverseStorage::RootlessBuild {
                        f0: f0_inverse,
                    },
                ))
            }
            ResidentStatelessBifOnceTerminal::Exception(_) => Ok((
                ResidentStatelessBifOnceTerminalOwnerForwardStorage::Exception {},
                ResidentStatelessBifOnceTerminalOwnerInverseStorage::Exception {},
            )),
            ResidentStatelessBifOnceTerminal::MapSizeBadmap => Ok((
                ResidentStatelessBifOnceTerminalOwnerForwardStorage::MapSizeBadmap {},
                ResidentStatelessBifOnceTerminalOwnerInverseStorage::MapSizeBadmap {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentStatelessBifOnceTerminalOwnerFlight::RootlessBuild(f0) => {
                <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(ResidentStatelessBifOnceTerminalOwnerInverseStorage::RootlessBuild { f0: () })
            }
            ResidentStatelessBifOnceTerminalOwnerFlight::Exception(_) => {
                Ok(ResidentStatelessBifOnceTerminalOwnerInverseStorage::Exception {})
            }
            ResidentStatelessBifOnceTerminalOwnerFlight::MapSizeBadmap => {
                Ok(ResidentStatelessBifOnceTerminalOwnerInverseStorage::MapSizeBadmap {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentStatelessBifOnceTerminalOwnerFlight::RootlessBuild(f0) => {
                <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentStatelessBifOnceTerminalOwnerFlight::Exception(_) => Ok(()),
            ResidentStatelessBifOnceTerminalOwnerFlight::MapSizeBadmap => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (
                ResidentStatelessBifOnceTerminal::RootlessBuild(f0),
                ResidentStatelessBifOnceTerminalOwnerForwardStorage::RootlessBuild {
                    f0: f0_storage,
                },
            ) => ResidentStatelessBifOnceTerminalOwnerFlight::RootlessBuild(
                <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::withdraw(
                    f0, f0_storage,
                ),
            ),
            (
                ResidentStatelessBifOnceTerminal::Exception(f0),
                ResidentStatelessBifOnceTerminalOwnerForwardStorage::Exception {},
            ) => ResidentStatelessBifOnceTerminalOwnerFlight::Exception(f0),
            (
                ResidentStatelessBifOnceTerminal::MapSizeBadmap,
                ResidentStatelessBifOnceTerminalOwnerForwardStorage::MapSizeBadmap {},
            ) => ResidentStatelessBifOnceTerminalOwnerFlight::MapSizeBadmap,
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (
                ResidentStatelessBifOnceTerminalOwnerFlight::RootlessBuild(f0),
                ResidentStatelessBifOnceTerminalOwnerInverseStorage::RootlessBuild {
                    f0: f0_storage,
                },
            ) => ResidentStatelessBifOnceTerminal::RootlessBuild(
                <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::restore(
                    f0, f0_storage,
                ),
            ),
            (
                ResidentStatelessBifOnceTerminalOwnerFlight::Exception(f0),
                ResidentStatelessBifOnceTerminalOwnerInverseStorage::Exception {},
            ) => ResidentStatelessBifOnceTerminal::Exception(f0),
            (
                ResidentStatelessBifOnceTerminalOwnerFlight::MapSizeBadmap,
                ResidentStatelessBifOnceTerminalOwnerInverseStorage::MapSizeBadmap {},
            ) => ResidentStatelessBifOnceTerminal::MapSizeBadmap,
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

pub(crate) enum ResidentStatelessBifTerminalOwnerFlight {
    Return,
    GuardFailed,
    Exception,
    Trap(dreamvm_error::TrapFuture),
    Yielding(crate::resident_owner_transfer::Flight<dreamvm_error::YieldingBifStart>),
    MailboxAwait,
}

pub(crate) enum ResidentStatelessBifTerminalOwnerForwardStorage {
    Return {},
    GuardFailed {},
    Exception {},
    Trap {},
    Yielding {
        f0: crate::resident_owner_transfer::Forward<dreamvm_error::YieldingBifStart>,
    },
    MailboxAwait {},
}

pub(crate) enum ResidentStatelessBifTerminalOwnerInverseStorage {
    Return {},
    GuardFailed {},
    Exception {},
    Trap {},
    Yielding {
        f0: crate::resident_owner_transfer::Inverse<dreamvm_error::YieldingBifStart>,
    },
    MailboxAwait {},
}

impl crate::resident_owner_transfer::Custody for ResidentStatelessBifTerminal {
    type Flight = ResidentStatelessBifTerminalOwnerFlight;

    type Forward = ResidentStatelessBifTerminalOwnerForwardStorage;

    type Inverse = ResidentStatelessBifTerminalOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentStatelessBifTerminal::Return => Ok((
                ResidentStatelessBifTerminalOwnerForwardStorage::Return {},
                ResidentStatelessBifTerminalOwnerInverseStorage::Return {},
            )),
            ResidentStatelessBifTerminal::GuardFailed => Ok((
                ResidentStatelessBifTerminalOwnerForwardStorage::GuardFailed {},
                ResidentStatelessBifTerminalOwnerInverseStorage::GuardFailed {},
            )),
            ResidentStatelessBifTerminal::Exception => Ok((
                ResidentStatelessBifTerminalOwnerForwardStorage::Exception {},
                ResidentStatelessBifTerminalOwnerInverseStorage::Exception {},
            )),
            ResidentStatelessBifTerminal::Trap(_) => Ok((
                ResidentStatelessBifTerminalOwnerForwardStorage::Trap {},
                ResidentStatelessBifTerminalOwnerInverseStorage::Trap {},
            )),
            ResidentStatelessBifTerminal::Yielding(f0) => {
                let (f0_forward, f0_inverse) = <dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    ResidentStatelessBifTerminalOwnerForwardStorage::Yielding { f0: f0_forward },
                    ResidentStatelessBifTerminalOwnerInverseStorage::Yielding { f0: f0_inverse },
                ))
            }
            ResidentStatelessBifTerminal::MailboxAwait => Ok((
                ResidentStatelessBifTerminalOwnerForwardStorage::MailboxAwait {},
                ResidentStatelessBifTerminalOwnerInverseStorage::MailboxAwait {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentStatelessBifTerminalOwnerFlight::Return => {
                Ok(ResidentStatelessBifTerminalOwnerInverseStorage::Return {})
            }
            ResidentStatelessBifTerminalOwnerFlight::GuardFailed => {
                Ok(ResidentStatelessBifTerminalOwnerInverseStorage::GuardFailed {})
            }
            ResidentStatelessBifTerminalOwnerFlight::Exception => {
                Ok(ResidentStatelessBifTerminalOwnerInverseStorage::Exception {})
            }
            ResidentStatelessBifTerminalOwnerFlight::Trap(_) => {
                Ok(ResidentStatelessBifTerminalOwnerInverseStorage::Trap {})
            }
            ResidentStatelessBifTerminalOwnerFlight::Yielding(f0) => {
                <dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(ResidentStatelessBifTerminalOwnerInverseStorage::Yielding { f0: () })
            }
            ResidentStatelessBifTerminalOwnerFlight::MailboxAwait => {
                Ok(ResidentStatelessBifTerminalOwnerInverseStorage::MailboxAwait {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentStatelessBifTerminalOwnerFlight::Return => Ok(()),
            ResidentStatelessBifTerminalOwnerFlight::GuardFailed => Ok(()),
            ResidentStatelessBifTerminalOwnerFlight::Exception => Ok(()),
            ResidentStatelessBifTerminalOwnerFlight::Trap(_) => Ok(()),
            ResidentStatelessBifTerminalOwnerFlight::Yielding(f0) => {
                <dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentStatelessBifTerminalOwnerFlight::MailboxAwait => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentStatelessBifTerminal::Return, ResidentStatelessBifTerminalOwnerForwardStorage::Return {  }) => {
                ResidentStatelessBifTerminalOwnerFlight::Return
            }
            (ResidentStatelessBifTerminal::GuardFailed, ResidentStatelessBifTerminalOwnerForwardStorage::GuardFailed {  }) => {
                ResidentStatelessBifTerminalOwnerFlight::GuardFailed
            }
            (ResidentStatelessBifTerminal::Exception, ResidentStatelessBifTerminalOwnerForwardStorage::Exception {  }) => {
                ResidentStatelessBifTerminalOwnerFlight::Exception
            }
            (ResidentStatelessBifTerminal::Trap(f0), ResidentStatelessBifTerminalOwnerForwardStorage::Trap {  }) => {
                ResidentStatelessBifTerminalOwnerFlight::Trap(f0)
            }
            (ResidentStatelessBifTerminal::Yielding(f0), ResidentStatelessBifTerminalOwnerForwardStorage::Yielding { f0: f0_storage }) => {
                ResidentStatelessBifTerminalOwnerFlight::Yielding(<dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentStatelessBifTerminal::MailboxAwait, ResidentStatelessBifTerminalOwnerForwardStorage::MailboxAwait {  }) => {
                ResidentStatelessBifTerminalOwnerFlight::MailboxAwait
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentStatelessBifTerminalOwnerFlight::Return, ResidentStatelessBifTerminalOwnerInverseStorage::Return {  }) => {
                ResidentStatelessBifTerminal::Return
            }
            (ResidentStatelessBifTerminalOwnerFlight::GuardFailed, ResidentStatelessBifTerminalOwnerInverseStorage::GuardFailed {  }) => {
                ResidentStatelessBifTerminal::GuardFailed
            }
            (ResidentStatelessBifTerminalOwnerFlight::Exception, ResidentStatelessBifTerminalOwnerInverseStorage::Exception {  }) => {
                ResidentStatelessBifTerminal::Exception
            }
            (ResidentStatelessBifTerminalOwnerFlight::Trap(f0), ResidentStatelessBifTerminalOwnerInverseStorage::Trap {  }) => {
                ResidentStatelessBifTerminal::Trap(f0)
            }
            (ResidentStatelessBifTerminalOwnerFlight::Yielding(f0), ResidentStatelessBifTerminalOwnerInverseStorage::Yielding { f0: f0_storage }) => {
                ResidentStatelessBifTerminal::Yielding(<dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentStatelessBifTerminalOwnerFlight::MailboxAwait, ResidentStatelessBifTerminalOwnerInverseStorage::MailboxAwait {  }) => {
                ResidentStatelessBifTerminal::MailboxAwait
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

pub(crate) enum ResidentYieldingParkedPurposeOwnerFlight {
    DisplayString {
        prepared_true: dreamvm_error::YieldingRootId,
        target: crate::resident_owner_transfer::Flight<PreparedYieldingBuildTarget>,
    },
    RegexWaiting,
    RegexReady,
    TraceAdmissionWaiting,
    TraceAdmissionReady,
}

pub(crate) enum ResidentYieldingParkedPurposeOwnerForwardStorage {
    DisplayString {
        target: crate::resident_owner_transfer::Forward<PreparedYieldingBuildTarget>,
    },
    RegexWaiting {},
    RegexReady {},
    TraceAdmissionWaiting {},
    TraceAdmissionReady {},
}

pub(crate) enum ResidentYieldingParkedPurposeOwnerInverseStorage {
    DisplayString {
        target: crate::resident_owner_transfer::Inverse<PreparedYieldingBuildTarget>,
    },
    RegexWaiting {},
    RegexReady {},
    TraceAdmissionWaiting {},
    TraceAdmissionReady {},
}

impl crate::resident_owner_transfer::Custody for ResidentYieldingParkedPurpose {
    type Flight = ResidentYieldingParkedPurposeOwnerFlight;

    type Forward = ResidentYieldingParkedPurposeOwnerForwardStorage;

    type Inverse = ResidentYieldingParkedPurposeOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentYieldingParkedPurpose::DisplayString { target, .. } => {
                let (target_forward, target_inverse) = <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::prepare(target, scope, lease)?;
                Ok((
                    ResidentYieldingParkedPurposeOwnerForwardStorage::DisplayString {
                        target: target_forward,
                    },
                    ResidentYieldingParkedPurposeOwnerInverseStorage::DisplayString {
                        target: target_inverse,
                    },
                ))
            }
            ResidentYieldingParkedPurpose::RegexWaiting => Ok((
                ResidentYieldingParkedPurposeOwnerForwardStorage::RegexWaiting {},
                ResidentYieldingParkedPurposeOwnerInverseStorage::RegexWaiting {},
            )),
            ResidentYieldingParkedPurpose::RegexReady => Ok((
                ResidentYieldingParkedPurposeOwnerForwardStorage::RegexReady {},
                ResidentYieldingParkedPurposeOwnerInverseStorage::RegexReady {},
            )),
            ResidentYieldingParkedPurpose::TraceAdmissionWaiting => Ok((
                ResidentYieldingParkedPurposeOwnerForwardStorage::TraceAdmissionWaiting {},
                ResidentYieldingParkedPurposeOwnerInverseStorage::TraceAdmissionWaiting {},
            )),
            ResidentYieldingParkedPurpose::TraceAdmissionReady => Ok((
                ResidentYieldingParkedPurposeOwnerForwardStorage::TraceAdmissionReady {},
                ResidentYieldingParkedPurposeOwnerInverseStorage::TraceAdmissionReady {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentYieldingParkedPurposeOwnerFlight::DisplayString { target, .. } => {
                <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::prepare_restore(target, scope, lease)?;
                Ok(ResidentYieldingParkedPurposeOwnerInverseStorage::DisplayString { target: () })
            }
            ResidentYieldingParkedPurposeOwnerFlight::RegexWaiting => {
                Ok(ResidentYieldingParkedPurposeOwnerInverseStorage::RegexWaiting {})
            }
            ResidentYieldingParkedPurposeOwnerFlight::RegexReady => {
                Ok(ResidentYieldingParkedPurposeOwnerInverseStorage::RegexReady {})
            }
            ResidentYieldingParkedPurposeOwnerFlight::TraceAdmissionWaiting => {
                Ok(ResidentYieldingParkedPurposeOwnerInverseStorage::TraceAdmissionWaiting {})
            }
            ResidentYieldingParkedPurposeOwnerFlight::TraceAdmissionReady => {
                Ok(ResidentYieldingParkedPurposeOwnerInverseStorage::TraceAdmissionReady {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentYieldingParkedPurposeOwnerFlight::DisplayString { target, .. } => {
                <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::validate_restore(target, scope, lease)?;
                Ok(())
            }
            ResidentYieldingParkedPurposeOwnerFlight::RegexWaiting => Ok(()),
            ResidentYieldingParkedPurposeOwnerFlight::RegexReady => Ok(()),
            ResidentYieldingParkedPurposeOwnerFlight::TraceAdmissionWaiting => Ok(()),
            ResidentYieldingParkedPurposeOwnerFlight::TraceAdmissionReady => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentYieldingParkedPurpose::DisplayString { prepared_true, target }, ResidentYieldingParkedPurposeOwnerForwardStorage::DisplayString { target: target_storage }) => {
                ResidentYieldingParkedPurposeOwnerFlight::DisplayString { prepared_true, target: <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::withdraw(target, target_storage) }
            }
            (ResidentYieldingParkedPurpose::RegexWaiting, ResidentYieldingParkedPurposeOwnerForwardStorage::RegexWaiting {  }) => {
                ResidentYieldingParkedPurposeOwnerFlight::RegexWaiting
            }
            (ResidentYieldingParkedPurpose::RegexReady, ResidentYieldingParkedPurposeOwnerForwardStorage::RegexReady {  }) => {
                ResidentYieldingParkedPurposeOwnerFlight::RegexReady
            }
            (ResidentYieldingParkedPurpose::TraceAdmissionWaiting, ResidentYieldingParkedPurposeOwnerForwardStorage::TraceAdmissionWaiting {  }) => {
                ResidentYieldingParkedPurposeOwnerFlight::TraceAdmissionWaiting
            }
            (ResidentYieldingParkedPurpose::TraceAdmissionReady, ResidentYieldingParkedPurposeOwnerForwardStorage::TraceAdmissionReady {  }) => {
                ResidentYieldingParkedPurposeOwnerFlight::TraceAdmissionReady
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentYieldingParkedPurposeOwnerFlight::DisplayString { prepared_true, target }, ResidentYieldingParkedPurposeOwnerInverseStorage::DisplayString { target: target_storage }) => {
                ResidentYieldingParkedPurpose::DisplayString { prepared_true, target: <PreparedYieldingBuildTarget as crate::resident_owner_transfer::Custody>::restore(target, target_storage) }
            }
            (ResidentYieldingParkedPurposeOwnerFlight::RegexWaiting, ResidentYieldingParkedPurposeOwnerInverseStorage::RegexWaiting {  }) => {
                ResidentYieldingParkedPurpose::RegexWaiting
            }
            (ResidentYieldingParkedPurposeOwnerFlight::RegexReady, ResidentYieldingParkedPurposeOwnerInverseStorage::RegexReady {  }) => {
                ResidentYieldingParkedPurpose::RegexReady
            }
            (ResidentYieldingParkedPurposeOwnerFlight::TraceAdmissionWaiting, ResidentYieldingParkedPurposeOwnerInverseStorage::TraceAdmissionWaiting {  }) => {
                ResidentYieldingParkedPurpose::TraceAdmissionWaiting
            }
            (ResidentYieldingParkedPurposeOwnerFlight::TraceAdmissionReady, ResidentYieldingParkedPurposeOwnerInverseStorage::TraceAdmissionReady {  }) => {
                ResidentYieldingParkedPurpose::TraceAdmissionReady
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum SelectedCallTraceSourceOwnerFlight {
    Building(ProcessWord),
    AwaitingDetach(ProcessWord),
    Detaching(
        crate::resident_owner_transfer::Flight<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    ),
    Ready(dreamvm_term::OwnedTerm),
}

pub(crate) enum SelectedCallTraceSourceOwnerForwardStorage {
    Building {},
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Forward<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    Ready {},
}

pub(crate) enum SelectedCallTraceSourceOwnerInverseStorage {
    Building {},
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Inverse<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    Ready {},
}

impl crate::resident_owner_transfer::Custody for SelectedCallTraceSource {
    type Flight = SelectedCallTraceSourceOwnerFlight;

    type Forward = SelectedCallTraceSourceOwnerForwardStorage;

    type Inverse = SelectedCallTraceSourceOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            SelectedCallTraceSource::Building(_) => Ok((
                SelectedCallTraceSourceOwnerForwardStorage::Building {},
                SelectedCallTraceSourceOwnerInverseStorage::Building {},
            )),
            SelectedCallTraceSource::AwaitingDetach(_) => Ok((
                SelectedCallTraceSourceOwnerForwardStorage::AwaitingDetach {},
                SelectedCallTraceSourceOwnerInverseStorage::AwaitingDetach {},
            )),
            SelectedCallTraceSource::Detaching(f0) => {
                let (f0_forward, f0_inverse) = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    SelectedCallTraceSourceOwnerForwardStorage::Detaching { f0: f0_forward },
                    SelectedCallTraceSourceOwnerInverseStorage::Detaching { f0: f0_inverse },
                ))
            }
            SelectedCallTraceSource::Ready(_) => Ok((
                SelectedCallTraceSourceOwnerForwardStorage::Ready {},
                SelectedCallTraceSourceOwnerInverseStorage::Ready {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            SelectedCallTraceSourceOwnerFlight::Building(_) => {
                Ok(SelectedCallTraceSourceOwnerInverseStorage::Building {})
            }
            SelectedCallTraceSourceOwnerFlight::AwaitingDetach(_) => {
                Ok(SelectedCallTraceSourceOwnerInverseStorage::AwaitingDetach {})
            }
            SelectedCallTraceSourceOwnerFlight::Detaching(f0) => {
                let f0_storage = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(SelectedCallTraceSourceOwnerInverseStorage::Detaching { f0: f0_storage })
            }
            SelectedCallTraceSourceOwnerFlight::Ready(_) => {
                Ok(SelectedCallTraceSourceOwnerInverseStorage::Ready {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            SelectedCallTraceSourceOwnerFlight::Building(_) => Ok(()),
            SelectedCallTraceSourceOwnerFlight::AwaitingDetach(_) => Ok(()),
            SelectedCallTraceSourceOwnerFlight::Detaching(f0) => {
                <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            SelectedCallTraceSourceOwnerFlight::Ready(_) => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (SelectedCallTraceSource::Building(f0), SelectedCallTraceSourceOwnerForwardStorage::Building {  }) => {
                SelectedCallTraceSourceOwnerFlight::Building(f0)
            }
            (SelectedCallTraceSource::AwaitingDetach(f0), SelectedCallTraceSourceOwnerForwardStorage::AwaitingDetach {  }) => {
                SelectedCallTraceSourceOwnerFlight::AwaitingDetach(f0)
            }
            (SelectedCallTraceSource::Detaching(f0), SelectedCallTraceSourceOwnerForwardStorage::Detaching { f0: f0_storage }) => {
                SelectedCallTraceSourceOwnerFlight::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (SelectedCallTraceSource::Ready(f0), SelectedCallTraceSourceOwnerForwardStorage::Ready {  }) => {
                SelectedCallTraceSourceOwnerFlight::Ready(f0)
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (SelectedCallTraceSourceOwnerFlight::Building(f0), SelectedCallTraceSourceOwnerInverseStorage::Building {  }) => {
                SelectedCallTraceSource::Building(f0)
            }
            (SelectedCallTraceSourceOwnerFlight::AwaitingDetach(f0), SelectedCallTraceSourceOwnerInverseStorage::AwaitingDetach {  }) => {
                SelectedCallTraceSource::AwaitingDetach(f0)
            }
            (SelectedCallTraceSourceOwnerFlight::Detaching(f0), SelectedCallTraceSourceOwnerInverseStorage::Detaching { f0: f0_storage }) => {
                SelectedCallTraceSource::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (SelectedCallTraceSourceOwnerFlight::Ready(f0), SelectedCallTraceSourceOwnerInverseStorage::Ready {  }) => {
                SelectedCallTraceSource::Ready(f0)
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum SelectedSendStateOwnerFlight {
    Options(SelectedSendOptionsOwner),
    Ready(crate::resident_owner_transfer::Flight<SelectedSendHolder>),
}

pub(crate) enum SelectedSendStateOwnerForwardStorage {
    Options {},
    Ready {
        f0: crate::resident_owner_transfer::Forward<SelectedSendHolder>,
    },
}

pub(crate) enum SelectedSendStateOwnerInverseStorage {
    Options {},
    Ready {
        f0: crate::resident_owner_transfer::Inverse<SelectedSendHolder>,
    },
}

impl crate::resident_owner_transfer::Custody for SelectedSendState {
    type Flight = SelectedSendStateOwnerFlight;

    type Forward = SelectedSendStateOwnerForwardStorage;

    type Inverse = SelectedSendStateOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            SelectedSendState::Options(_) => Ok((
                SelectedSendStateOwnerForwardStorage::Options {},
                SelectedSendStateOwnerInverseStorage::Options {},
            )),
            SelectedSendState::Ready(f0) => {
                let (f0_forward, f0_inverse) =
                    <SelectedSendHolder as crate::resident_owner_transfer::Custody>::prepare(
                        f0, scope, lease,
                    )?;
                Ok((
                    SelectedSendStateOwnerForwardStorage::Ready { f0: f0_forward },
                    SelectedSendStateOwnerInverseStorage::Ready { f0: f0_inverse },
                ))
            }
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            SelectedSendStateOwnerFlight::Options(_) => {
                Ok(SelectedSendStateOwnerInverseStorage::Options {})
            }
            SelectedSendStateOwnerFlight::Ready(f0) => {
                let f0_storage = <SelectedSendHolder as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(SelectedSendStateOwnerInverseStorage::Ready { f0: f0_storage })
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            SelectedSendStateOwnerFlight::Options(_) => Ok(()),
            SelectedSendStateOwnerFlight::Ready(f0) => {
                <SelectedSendHolder as crate::resident_owner_transfer::Custody>::validate_restore(
                    f0, scope, lease,
                )?;
                Ok(())
            }
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (SelectedSendState::Options(f0), SelectedSendStateOwnerForwardStorage::Options {}) => {
                SelectedSendStateOwnerFlight::Options(f0)
            }
            (
                SelectedSendState::Ready(f0),
                SelectedSendStateOwnerForwardStorage::Ready { f0: f0_storage },
            ) => SelectedSendStateOwnerFlight::Ready(
                <SelectedSendHolder as crate::resident_owner_transfer::Custody>::withdraw(
                    f0, f0_storage,
                ),
            ),
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (
                SelectedSendStateOwnerFlight::Options(f0),
                SelectedSendStateOwnerInverseStorage::Options {},
            ) => SelectedSendState::Options(f0),
            (
                SelectedSendStateOwnerFlight::Ready(f0),
                SelectedSendStateOwnerInverseStorage::Ready { f0: f0_storage },
            ) => SelectedSendState::Ready(
                <SelectedSendHolder as crate::resident_owner_transfer::Custody>::restore(
                    f0, f0_storage,
                ),
            ),
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum SelectedTracePatternCompileStateOwnerFlight {
    Admission,
    AwaitingDetach,
    Detaching(
        crate::resident_owner_transfer::Flight<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    ),
    CancelledDetach(dreamvm_gc::ProcessOwnedTermCohortDetachCancellation),
    Compiling(SelectedTraceMatchCompileWorkspace),
    Ready(Arc<SelectedTraceMatchProgram>),
    Flags {
        cursor: ExecutionWord,
        options: dreamvm_bif_erlang::trace::SelectedTraceCallPatternOptions,
        ready: bool,
    },
    Publication(dreamvm_bif_erlang::trace::SelectedTracePatternPublication),
}

pub(crate) enum SelectedTracePatternCompileStateOwnerForwardStorage {
    Admission {},
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Forward<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    CancelledDetach {},
    Compiling {},
    Ready {},
    Flags {},
    Publication {},
}

pub(crate) enum SelectedTracePatternCompileStateOwnerInverseStorage {
    Admission {},
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Inverse<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    CancelledDetach {},
    Compiling {},
    Ready {},
    Flags {},
    Publication {},
}

impl crate::resident_owner_transfer::Custody for SelectedTracePatternCompileState {
    type Flight = SelectedTracePatternCompileStateOwnerFlight;

    type Forward = SelectedTracePatternCompileStateOwnerForwardStorage;

    type Inverse = SelectedTracePatternCompileStateOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            SelectedTracePatternCompileState::Admission => Ok((
                SelectedTracePatternCompileStateOwnerForwardStorage::Admission {},
                SelectedTracePatternCompileStateOwnerInverseStorage::Admission {},
            )),
            SelectedTracePatternCompileState::AwaitingDetach => Ok((
                SelectedTracePatternCompileStateOwnerForwardStorage::AwaitingDetach {},
                SelectedTracePatternCompileStateOwnerInverseStorage::AwaitingDetach {},
            )),
            SelectedTracePatternCompileState::Detaching(f0) => {
                let (f0_forward, f0_inverse) = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    SelectedTracePatternCompileStateOwnerForwardStorage::Detaching {
                        f0: f0_forward,
                    },
                    SelectedTracePatternCompileStateOwnerInverseStorage::Detaching {
                        f0: f0_inverse,
                    },
                ))
            }
            SelectedTracePatternCompileState::CancelledDetach(_) => Ok((
                SelectedTracePatternCompileStateOwnerForwardStorage::CancelledDetach {},
                SelectedTracePatternCompileStateOwnerInverseStorage::CancelledDetach {},
            )),
            SelectedTracePatternCompileState::Compiling(_) => Ok((
                SelectedTracePatternCompileStateOwnerForwardStorage::Compiling {},
                SelectedTracePatternCompileStateOwnerInverseStorage::Compiling {},
            )),
            SelectedTracePatternCompileState::Ready(_) => Ok((
                SelectedTracePatternCompileStateOwnerForwardStorage::Ready {},
                SelectedTracePatternCompileStateOwnerInverseStorage::Ready {},
            )),
            SelectedTracePatternCompileState::Flags { .. } => Ok((
                SelectedTracePatternCompileStateOwnerForwardStorage::Flags {},
                SelectedTracePatternCompileStateOwnerInverseStorage::Flags {},
            )),
            SelectedTracePatternCompileState::Publication(_) => Ok((
                SelectedTracePatternCompileStateOwnerForwardStorage::Publication {},
                SelectedTracePatternCompileStateOwnerInverseStorage::Publication {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            SelectedTracePatternCompileStateOwnerFlight::Admission => {
                Ok(SelectedTracePatternCompileStateOwnerInverseStorage::Admission {})
            }
            SelectedTracePatternCompileStateOwnerFlight::AwaitingDetach => {
                Ok(SelectedTracePatternCompileStateOwnerInverseStorage::AwaitingDetach {})
            }
            SelectedTracePatternCompileStateOwnerFlight::Detaching(f0) => {
                let f0_storage = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(
                    SelectedTracePatternCompileStateOwnerInverseStorage::Detaching {
                        f0: f0_storage,
                    },
                )
            }
            SelectedTracePatternCompileStateOwnerFlight::CancelledDetach(_) => {
                Ok(SelectedTracePatternCompileStateOwnerInverseStorage::CancelledDetach {})
            }
            SelectedTracePatternCompileStateOwnerFlight::Compiling(_) => {
                Ok(SelectedTracePatternCompileStateOwnerInverseStorage::Compiling {})
            }
            SelectedTracePatternCompileStateOwnerFlight::Ready(_) => {
                Ok(SelectedTracePatternCompileStateOwnerInverseStorage::Ready {})
            }
            SelectedTracePatternCompileStateOwnerFlight::Flags { .. } => {
                Ok(SelectedTracePatternCompileStateOwnerInverseStorage::Flags {})
            }
            SelectedTracePatternCompileStateOwnerFlight::Publication(_) => {
                Ok(SelectedTracePatternCompileStateOwnerInverseStorage::Publication {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            SelectedTracePatternCompileStateOwnerFlight::Admission => Ok(()),
            SelectedTracePatternCompileStateOwnerFlight::AwaitingDetach => Ok(()),
            SelectedTracePatternCompileStateOwnerFlight::Detaching(f0) => {
                <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            SelectedTracePatternCompileStateOwnerFlight::CancelledDetach(_) => Ok(()),
            SelectedTracePatternCompileStateOwnerFlight::Compiling(_) => Ok(()),
            SelectedTracePatternCompileStateOwnerFlight::Ready(_) => Ok(()),
            SelectedTracePatternCompileStateOwnerFlight::Flags { .. } => Ok(()),
            SelectedTracePatternCompileStateOwnerFlight::Publication(_) => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (SelectedTracePatternCompileState::Admission, SelectedTracePatternCompileStateOwnerForwardStorage::Admission {  }) => {
                SelectedTracePatternCompileStateOwnerFlight::Admission
            }
            (SelectedTracePatternCompileState::AwaitingDetach, SelectedTracePatternCompileStateOwnerForwardStorage::AwaitingDetach {  }) => {
                SelectedTracePatternCompileStateOwnerFlight::AwaitingDetach
            }
            (SelectedTracePatternCompileState::Detaching(f0), SelectedTracePatternCompileStateOwnerForwardStorage::Detaching { f0: f0_storage }) => {
                SelectedTracePatternCompileStateOwnerFlight::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (SelectedTracePatternCompileState::CancelledDetach(f0), SelectedTracePatternCompileStateOwnerForwardStorage::CancelledDetach {  }) => {
                SelectedTracePatternCompileStateOwnerFlight::CancelledDetach(f0)
            }
            (SelectedTracePatternCompileState::Compiling(f0), SelectedTracePatternCompileStateOwnerForwardStorage::Compiling {  }) => {
                SelectedTracePatternCompileStateOwnerFlight::Compiling(f0)
            }
            (SelectedTracePatternCompileState::Ready(f0), SelectedTracePatternCompileStateOwnerForwardStorage::Ready {  }) => {
                SelectedTracePatternCompileStateOwnerFlight::Ready(f0)
            }
            (SelectedTracePatternCompileState::Flags { cursor, options, ready }, SelectedTracePatternCompileStateOwnerForwardStorage::Flags {  }) => {
                SelectedTracePatternCompileStateOwnerFlight::Flags { cursor, options, ready }
            }
            (SelectedTracePatternCompileState::Publication(f0), SelectedTracePatternCompileStateOwnerForwardStorage::Publication {  }) => {
                SelectedTracePatternCompileStateOwnerFlight::Publication(f0)
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (SelectedTracePatternCompileStateOwnerFlight::Admission, SelectedTracePatternCompileStateOwnerInverseStorage::Admission {  }) => {
                SelectedTracePatternCompileState::Admission
            }
            (SelectedTracePatternCompileStateOwnerFlight::AwaitingDetach, SelectedTracePatternCompileStateOwnerInverseStorage::AwaitingDetach {  }) => {
                SelectedTracePatternCompileState::AwaitingDetach
            }
            (SelectedTracePatternCompileStateOwnerFlight::Detaching(f0), SelectedTracePatternCompileStateOwnerInverseStorage::Detaching { f0: f0_storage }) => {
                SelectedTracePatternCompileState::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (SelectedTracePatternCompileStateOwnerFlight::CancelledDetach(f0), SelectedTracePatternCompileStateOwnerInverseStorage::CancelledDetach {  }) => {
                SelectedTracePatternCompileState::CancelledDetach(f0)
            }
            (SelectedTracePatternCompileStateOwnerFlight::Compiling(f0), SelectedTracePatternCompileStateOwnerInverseStorage::Compiling {  }) => {
                SelectedTracePatternCompileState::Compiling(f0)
            }
            (SelectedTracePatternCompileStateOwnerFlight::Ready(f0), SelectedTracePatternCompileStateOwnerInverseStorage::Ready {  }) => {
                SelectedTracePatternCompileState::Ready(f0)
            }
            (SelectedTracePatternCompileStateOwnerFlight::Flags { cursor, options, ready }, SelectedTracePatternCompileStateOwnerInverseStorage::Flags {  }) => {
                SelectedTracePatternCompileState::Flags { cursor, options, ready }
            }
            (SelectedTracePatternCompileStateOwnerFlight::Publication(f0), SelectedTracePatternCompileStateOwnerInverseStorage::Publication {  }) => {
                SelectedTracePatternCompileState::Publication(f0)
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

/// Inert custody of every original stopped interpreter field.
///
/// This carrier exposes no root, projection or resume operation. The scheduler
/// must pair it with the original unique heap and complete source inventory.
#[doc(hidden)]
#[must_use = "whole interpreter custody must restore or retire"]
pub struct ProcessImplOwnerTransfer {
    state: Box<[crate::resident_owner_transfer::Flight<ProcessImpl>; 1]>,
}

const _: () = assert!(core::mem::size_of::<ProcessImplOwnerTransfer>() <= 16);
const _: () = assert!(core::mem::size_of::<ProcessImpl>() <= 960);

/// Empty buffers admitted while the complete original interpreter is intact.
/// This owns no roots, code generation or heap publication authority.
#[doc(hidden)]
#[must_use = "prepared storage must withdraw its unchanged interpreter or retire"]
pub struct ProcessImplOwnerTransferStorage {
    state_slot: Vec<crate::resident_owner_transfer::Flight<ProcessImpl>>,
    forward: crate::resident_owner_transfer::Forward<ProcessImpl>,
    inverse: crate::resident_owner_transfer::Inverse<ProcessImpl>,
}

/// Empty inverse buffers kept on the original source worker until target ACK.
/// This owns no roots, code generation or heap publication authority.
#[doc(hidden)]
#[must_use = "source inverse storage must restore its exact flight or retire after ACK"]
pub struct ProcessImplOwnerRollbackStorage {
    stateless_vacant: Option<StatelessVacantStorage>,
    inverse: crate::resident_owner_transfer::Inverse<ProcessImpl>,
}

/// Refusal before any complete interpreter reconstruction is consumed.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessImplOwnerRestoreRejection {
    /// The unique original moved heap is not installed in this exact scope.
    Heap(dreamvm_gc::ProcessHeapOwnerTransferFailure<core::convert::Infallible>),
    /// A retained semantic holder refused allocation or original qualification.
    Holder(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection),
}

impl ProcessImpl {
    /// Admit every forward and source-local inverse buffer without consumption.
    ///
    /// The scheduler seals its complete original inventory while this unchanged
    /// interpreter remains available, then withdraws the unique original heap
    /// and consumes the interpreter with this storage. No BEAM execution or
    /// collection may occur between preparation and withdrawal.
    ///
    /// # Errors
    /// Returns canonical allocation or holder qualification refusal. Every
    /// original operation nonce, root ordinal and progress field stays intact.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessImplOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let mut state_slot = Vec::new();
        state_slot
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        if state_slot.capacity() != 1 {
            return Err(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation);
        }
        let (forward, inverse) =
            crate::resident_owner_transfer::Custody::prepare(self, scope, lease)?;
        Ok(ProcessImplOwnerTransferStorage {
            state_slot,
            forward,
            inverse,
        })
    }

    /// Withdraw every original interpreter field with its preadmitted storage.
    ///
    /// This consumes no RunLease and grants no destination execution authority.
    /// The scheduler retains source-local inverse storage with its original
    /// placeholder until the actual target seat acknowledges installation.
    ///
    /// # Panics
    /// Panics if the source shape changed after storage admission.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        mut self,
        storage: ProcessImplOwnerTransferStorage,
    ) -> (ProcessImplOwnerTransfer, ProcessImplOwnerRollbackStorage) {
        let ProcessImplOwnerTransferStorage {
            mut state_slot,
            mut forward,
            inverse,
        } = storage;
        let stateless_vacant = self.stateless_vacant.take();
        // The allocation-only cache stays in original source rollback custody.
        // This tuple coordinate is the named stateless_vacant forward field.
        let _: &mut Option<()> = &mut forward.13;
        forward.13 = None;
        let vacant_capacities = stateless_vacant
            .as_ref()
            .map(StatelessVacantStorage::capacities);
        let mut state = crate::resident_owner_transfer::Custody::withdraw(self, forward);
        state.stateless_vacant = vacant_capacities;
        assert!(state_slot.is_empty() && state_slot.capacity() == 1);
        state_slot.push(state);
        let state = state_slot
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("preadmitted single-element flight slot"));
        (
            ProcessImplOwnerTransfer { state },
            ProcessImplOwnerRollbackStorage {
                inverse,
                stateless_vacant,
            },
        )
    }
}

impl ProcessImplOwnerTransfer {
    /// Restore the complete interpreter into its installed original heap.
    ///
    /// The upper scheduler joins this whole carrier, the original complete
    /// source inventory and the destination seat. Receipt validation alone
    /// grants no whole-resident authority. All buffers are admitted before any
    /// holder is consumed; no collection or BEAM execution may occur before
    /// this method consumes the receipt and returns the complete interpreter.
    ///
    /// # Errors
    /// Refusal retains both whole custody and original install receipt unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves complete custody and the unique heap receipt"
    )]
    pub fn restore_owner_transfer(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        receipt: dreamvm_gc::ProcessHeapOwnerInstallReceipt,
    ) -> Result<
        ProcessImpl,
        (
            ProcessImplOwnerRestoreRejection,
            Self,
            dreamvm_gc::ProcessHeapOwnerInstallReceipt,
        ),
    > {
        if let Err(rejection) = receipt.validate(scope, lease) {
            return Err((
                ProcessImplOwnerRestoreRejection::Heap(rejection),
                self,
                receipt,
            ));
        }
        let inverse =
            match <ProcessImpl as crate::resident_owner_transfer::Custody>::prepare_restore(
                &self.state[0],
                scope,
                lease,
            ) {
                Ok(inverse) => inverse,
                Err(rejection) => {
                    return Err((
                        ProcessImplOwnerRestoreRejection::Holder(rejection),
                        self,
                        receipt,
                    ));
                }
            };
        let [state] = *self.state;
        let state =
            <ProcessImpl as crate::resident_owner_transfer::Custody>::restore(state, inverse);
        drop(receipt);
        Ok(state)
    }

    /// Reseat the original source using its already admitted inverse buffers.
    ///
    /// The upper scheduler supplies the exact original source placeholder and
    /// heap receipt. Qualification allocates nothing and precedes consumption
    /// of any holder. This restores progress without replaying an operation.
    ///
    /// # Errors
    /// Refusal retains whole custody, local storage and receipt unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves complete source rollback custody"
    )]
    pub fn restore_owner_transfer_to_source(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        receipt: dreamvm_gc::ProcessHeapOwnerInstallReceipt,
        storage: ProcessImplOwnerRollbackStorage,
    ) -> Result<
        ProcessImpl,
        (
            ProcessImplOwnerRestoreRejection,
            Self,
            dreamvm_gc::ProcessHeapOwnerInstallReceipt,
            ProcessImplOwnerRollbackStorage,
        ),
    > {
        if let Err(rejection) = receipt.validate(scope, lease) {
            return Err((
                ProcessImplOwnerRestoreRejection::Heap(rejection),
                self,
                receipt,
                storage,
            ));
        }
        if let Err(rejection) =
            <ProcessImpl as crate::resident_owner_transfer::Custody>::validate_restore(
                &self.state[0],
                scope,
                lease,
            )
        {
            return Err((
                ProcessImplOwnerRestoreRejection::Holder(rejection),
                self,
                receipt,
                storage,
            ));
        }
        let [state] = *self.state;
        let mut state = <ProcessImpl as crate::resident_owner_transfer::Custody>::restore(
            state,
            storage.inverse,
        );
        state.stateless_vacant = storage.stateless_vacant;
        drop(receipt);
        Ok(state)
    }
}

/// Inert custody of one original rootless writable request.
///
/// This preserves its scalar operation identity and register extents. It grants
/// no heap projection or writable authority; the original resident holder
/// validates the restored request before executing its existing terminal.
#[doc(hidden)]
#[must_use = "original request custody must restore or retire"]
pub struct WritableConstructionSettlementRequestTransfer {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    live: usize,
}

impl WritableConstructionSettlementRequest {
    /// Move the original scalar request into inert owner-transfer custody.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> WritableConstructionSettlementRequestTransfer {
        let Self {
            generation,
            resume_ip,
            live,
            _thread_bound: _,
        } = self;
        WritableConstructionSettlementRequestTransfer {
            generation,
            resume_ip,
            live,
        }
    }
}

impl WritableConstructionSettlementRequestTransfer {
    /// Restore the same original request for canonical resident validation.
    #[doc(hidden)]
    pub fn restore(self) -> WritableConstructionSettlementRequest {
        let Self {
            generation,
            resume_ip,
            live,
        } = self;
        WritableConstructionSettlementRequest {
            generation,
            resume_ip,
            live,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

/// Inert custody of one original rootless writable request.
///
/// This preserves its scalar operation identity and register extents. It grants
/// no heap projection or writable authority; the original resident holder
/// validates the restored request before executing its existing terminal.
#[doc(hidden)]
#[must_use = "original request custody must restore or retire"]
pub struct WritableInitializationRequestTransfer {
    resume_ip: usize,
    capacity: usize,
    x_extent: usize,
    y_extent: usize,
}

impl WritableInitializationRequest {
    /// Move the original scalar request into inert owner-transfer custody.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> WritableInitializationRequestTransfer {
        let Self {
            resume_ip,
            capacity,
            x_extent,
            y_extent,
            _thread_bound: _,
        } = self;
        WritableInitializationRequestTransfer {
            resume_ip,
            capacity,
            x_extent,
            y_extent,
        }
    }
}

impl WritableInitializationRequestTransfer {
    /// Restore the same original request for canonical resident validation.
    #[doc(hidden)]
    pub fn restore(self) -> WritableInitializationRequest {
        let Self {
            resume_ip,
            capacity,
            x_extent,
            y_extent,
        } = self;
        WritableInitializationRequest {
            resume_ip,
            capacity,
            x_extent,
            y_extent,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

/// Inert custody of one exact original rootless process-call coordinate.
///
/// The carrier preserves the original operation generation and code ownership.
/// It exposes no arguments, roots, projection or invocation authority. The
/// original resident consumer validates its restored coordinate before use.
#[doc(hidden)]
#[must_use = "original call custody must restore or retire"]
pub struct ResidentProcessBifCallTransfer {
    inner: ResidentProcessBifCallOwnerFlight,
}

impl ResidentProcessBifCall {
    /// Retain the exact original coordinate as inert owner-transfer custody.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> ResidentProcessBifCallTransfer {
        let storage = (self.materialized_target.as_ref().map(|_| ()),);
        let inner = <Self as crate::resident_owner_transfer::Custody>::withdraw(self, storage);
        ResidentProcessBifCallTransfer { inner }
    }
}

impl ResidentProcessBifCallTransfer {
    /// Restore the same coordinate for the original resident validation path.
    #[doc(hidden)]
    pub fn restore(self) -> ResidentProcessBifCall {
        let storage = (self.inner.materialized_target.as_ref().map(|_| ()),);
        <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::restore(
            self.inner, storage,
        )
    }
}

/// Preadmitted transfer custody for one exact stateless-BIF request.
///
/// This carrier exposes no operands or invocation authority. The scheduler
/// must restore it with storage prepared for the same original heap scope.
#[doc(hidden)]
#[must_use = "original stateless-BIF request custody must restore or retire"]
pub struct ResidentStatelessBifRequestTransfer {
    inner: crate::resident_owner_transfer::Flight<ResidentStatelessBifRequest>,
}

/// Forward and source-local inverse storage prepared before request withdrawal.
#[doc(hidden)]
#[must_use = "prepared storage must withdraw its unchanged stateless-BIF request"]
pub struct ResidentStatelessBifRequestTransferStorage {
    forward: crate::resident_owner_transfer::Forward<ResidentStatelessBifRequest>,
    inverse: crate::resident_owner_transfer::Inverse<ResidentStatelessBifRequest>,
}

/// Exact inverse storage for restoring the original stateless-BIF request.
#[doc(hidden)]
#[must_use = "request restore storage must restore its exact flight"]
pub struct ResidentStatelessBifRequestRestoreStorage {
    inverse: crate::resident_owner_transfer::Inverse<ResidentStatelessBifRequest>,
}

impl ResidentStatelessBifRequest {
    /// Prepare forward and rollback storage while the original request is live.
    ///
    /// No interpreter or process state may execute or collect between this
    /// admission and `into_prepared_owner_transfer`.
    ///
    /// # Errors
    /// Returns the original term-owner transfer refusal without changing the
    /// request.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentStatelessBifRequestTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (forward, inverse) =
            crate::resident_owner_transfer::Custody::prepare(self, scope, lease)?;
        Ok(ResidentStatelessBifRequestTransferStorage { forward, inverse })
    }

    /// Withdraw the request using its preadmitted owner-transfer storage.
    ///
    /// # Panics
    /// Panics if its source shape changed after storage admission.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: ResidentStatelessBifRequestTransferStorage,
    ) -> (
        ResidentStatelessBifRequestTransfer,
        ResidentStatelessBifRequestRestoreStorage,
    ) {
        let ResidentStatelessBifRequestTransferStorage { forward, inverse } = storage;
        let inner = crate::resident_owner_transfer::Custody::withdraw(self, forward);
        (
            ResidentStatelessBifRequestTransfer { inner },
            ResidentStatelessBifRequestRestoreStorage { inverse },
        )
    }
}

impl ResidentStatelessBifRequestTransfer {
    /// Prepare target storage without consuming the original request flight.
    ///
    /// # Errors
    /// Returns the original term-owner restore refusal and retains this flight.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentStatelessBifRequestRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let inverse =
            <ResidentStatelessBifRequest as crate::resident_owner_transfer::Custody>::prepare_restore(
                &self.inner,
                scope,
                lease,
            )?;
        Ok(ResidentStatelessBifRequestRestoreStorage { inverse })
    }

    /// Validate the exact flight against its prospective original owner.
    ///
    /// # Errors
    /// Returns the original term-owner restore refusal and retains this flight.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentStatelessBifRequest as crate::resident_owner_transfer::Custody>::validate_restore(
            &self.inner,
            scope,
            lease,
        )
    }

    /// Restore the exact request after its target owner has been installed.
    ///
    /// # Panics
    /// Panics if the inverse does not match the original request flight.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: ResidentStatelessBifRequestRestoreStorage,
    ) -> ResidentStatelessBifRequest {
        crate::resident_owner_transfer::Custody::restore(self.inner, storage.inverse)
    }
}

/// Inert custody of one exact original rootless process-call coordinate.
///
/// The carrier preserves the original operation generation and code ownership.
/// It exposes no arguments, roots, projection or invocation authority. The
/// original resident consumer validates its restored coordinate before use.
#[doc(hidden)]
#[must_use = "original call custody must restore or retire"]
pub struct PreparedResidentStatelessBifTargetTransfer {
    inner: PreparedResidentStatelessBifTargetOwnerFlight,
}

impl PreparedResidentStatelessBifTarget {
    /// Retain the exact original coordinate as inert owner-transfer custody.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> PreparedResidentStatelessBifTargetTransfer {
        let storage = ();
        let inner = <Self as crate::resident_owner_transfer::Custody>::withdraw(self, storage);
        PreparedResidentStatelessBifTargetTransfer { inner }
    }
}

impl PreparedResidentStatelessBifTargetTransfer {
    /// Restore the same coordinate for the original resident validation path.
    #[doc(hidden)]
    pub fn restore(self) -> PreparedResidentStatelessBifTarget {
        let storage = ();
        <PreparedResidentStatelessBifTarget as crate::resident_owner_transfer::Custody>::restore(
            self.inner, storage,
        )
    }
}

/// Inert custody of the exact original decoded port request and code owner.
/// It exposes no arguments, writer or port authority; canonical settlement
/// validates the restored original coordinate before committing its terminal.
#[doc(hidden)]
#[must_use = "original port request custody must restore or retire"]
pub struct ResidentPortSettlementRequestTransfer {
    inner: ResidentPortSettlementRequestOwnerFlight,
}

impl ResidentPortSettlementRequest {
    /// Preserve the original rootless request as inert transfer custody.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> ResidentPortSettlementRequestTransfer {
        ResidentPortSettlementRequestTransfer {
            inner: <Self as crate::resident_owner_transfer::Custody>::withdraw(self, ()),
        }
    }
}

impl ResidentPortSettlementRequestTransfer {
    /// Restore the exact coordinate for original resident settlement validation.
    #[doc(hidden)]
    pub fn restore(self) -> ResidentPortSettlementRequest {
        <ResidentPortSettlementRequest as crate::resident_owner_transfer::Custody>::restore(
            self.inner,
            (),
        )
    }
}

/// Inert custody retaining the original armed port settlement state.
/// It creates no new arming or invocation authority.
#[doc(hidden)]
#[must_use = "original armed port custody must restore or retire"]
pub struct ArmedResidentPortSettlementRequestTransfer {
    request: ResidentPortSettlementRequestTransfer,
}

impl ArmedResidentPortSettlementRequest {
    /// Preserve the exact original armed request without exposing its fields.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> ArmedResidentPortSettlementRequestTransfer {
        let Self { request } = self;
        ArmedResidentPortSettlementRequestTransfer {
            request: request.into_owner_transfer(),
        }
    }
}

impl ArmedResidentPortSettlementRequestTransfer {
    /// Restore the exact original armed request for canonical settlement.
    #[doc(hidden)]
    pub fn restore(self) -> ArmedResidentPortSettlementRequest {
        ArmedResidentPortSettlementRequest {
            request: self.request.restore(),
        }
    }
}

/// Inert custody of the original displaced code-mutation owners.
/// This carrier exposes no roots or retirement authority. Whole resident
/// admission and the original heap install remain required before restoration.
#[doc(hidden)]
pub struct ResidentCodeMutationRetirementTransfer {
    inner: crate::resident_owner_transfer::Flight<ResidentCodeMutationRetirement>,
}

/// Preadmitted empty forward storage for original retirement custody.
#[doc(hidden)]
pub struct ResidentCodeMutationRetirementForward {
    inner: crate::resident_owner_transfer::Forward<ResidentCodeMutationRetirement>,
}

/// Original empty inverse storage retained on the source worker until ACK.
#[doc(hidden)]
pub struct ResidentCodeMutationRetirementInverse {
    inner: crate::resident_owner_transfer::Inverse<ResidentCodeMutationRetirement>,
}

impl ResidentCodeMutationRetirement {
    /// Qualify every retained holder and admit both directions before withdrawal.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (
            ResidentCodeMutationRetirementForward,
            ResidentCodeMutationRetirementInverse,
        ),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Self as crate::resident_owner_transfer::Custody>::prepare(self, scope, lease).map(
            |(forward, inverse)| {
                (
                    ResidentCodeMutationRetirementForward { inner: forward },
                    ResidentCodeMutationRetirementInverse { inner: inverse },
                )
            },
        )
    }

    /// Consume the original owner with its preadmitted forward storage.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: ResidentCodeMutationRetirementForward,
    ) -> ResidentCodeMutationRetirementTransfer {
        ResidentCodeMutationRetirementTransfer {
            inner: <Self as crate::resident_owner_transfer::Custody>::withdraw(self, storage.inner),
        }
    }
}

impl ResidentCodeMutationRetirementTransfer {
    /// Qualify all original holders and admit destination inverse storage.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentCodeMutationRetirementInverse,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <ResidentCodeMutationRetirement as crate::resident_owner_transfer::Custody>::prepare_restore(&self.inner, scope, lease).map(|inner| ResidentCodeMutationRetirementInverse { inner })
    }

    /// Revalidate source inverse restoration without allocating.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentCodeMutationRetirement as crate::resident_owner_transfer::Custody>::validate_restore(&self.inner, scope, lease)
    }

    /// Rejoin original retirement ownership after complete holder qualification.
    /// The caller must consume this storage in the same uncollected heap install
    /// transaction that admitted or validated it, before BEAM execution resumes.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: ResidentCodeMutationRetirementInverse,
    ) -> ResidentCodeMutationRetirement {
        <ResidentCodeMutationRetirement as crate::resident_owner_transfer::Custody>::restore(
            self.inner,
            storage.inner,
        )
    }
}

/// Inert custody of the original original ETS clear cancellation owners.
/// This carrier exposes no roots or retirement authority. Whole resident
/// admission and the original heap install remain required before restoration.
#[doc(hidden)]
pub struct ResidentEtsClearRetirementOwnerTransfer {
    inner: crate::resident_owner_transfer::Flight<ResidentEtsClearRetirementOwner>,
}

/// Preadmitted empty forward storage for original retirement custody.
#[doc(hidden)]
pub struct ResidentEtsClearRetirementOwnerForward {
    inner: crate::resident_owner_transfer::Forward<ResidentEtsClearRetirementOwner>,
}

/// Original empty inverse storage retained on the source worker until ACK.
#[doc(hidden)]
pub struct ResidentEtsClearRetirementOwnerInverse {
    inner: crate::resident_owner_transfer::Inverse<ResidentEtsClearRetirementOwner>,
}

impl ResidentEtsClearRetirementOwner {
    /// Qualify every retained holder and admit both directions before withdrawal.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (
            ResidentEtsClearRetirementOwnerForward,
            ResidentEtsClearRetirementOwnerInverse,
        ),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Self as crate::resident_owner_transfer::Custody>::prepare(self, scope, lease).map(
            |(forward, inverse)| {
                (
                    ResidentEtsClearRetirementOwnerForward { inner: forward },
                    ResidentEtsClearRetirementOwnerInverse { inner: inverse },
                )
            },
        )
    }

    /// Consume the original owner with its preadmitted forward storage.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: ResidentEtsClearRetirementOwnerForward,
    ) -> ResidentEtsClearRetirementOwnerTransfer {
        ResidentEtsClearRetirementOwnerTransfer {
            inner: <Self as crate::resident_owner_transfer::Custody>::withdraw(self, storage.inner),
        }
    }
}

impl ResidentEtsClearRetirementOwnerTransfer {
    /// Qualify all original holders and admit destination inverse storage.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentEtsClearRetirementOwnerInverse,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <ResidentEtsClearRetirementOwner as crate::resident_owner_transfer::Custody>::prepare_restore(&self.inner, scope, lease).map(|inner| ResidentEtsClearRetirementOwnerInverse { inner })
    }

    /// Revalidate source inverse restoration without allocating.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentEtsClearRetirementOwner as crate::resident_owner_transfer::Custody>::validate_restore(&self.inner, scope, lease)
    }

    /// Rejoin original retirement ownership after complete holder qualification.
    /// The caller must consume this storage in the same uncollected heap install
    /// transaction that admitted or validated it, before BEAM execution resumes.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: ResidentEtsClearRetirementOwnerInverse,
    ) -> ResidentEtsClearRetirementOwner {
        <ResidentEtsClearRetirementOwner as crate::resident_owner_transfer::Custody>::restore(
            self.inner,
            storage.inner,
        )
    }
}

pub(crate) struct MapUpdateSettlementRequestOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    live: usize,
    y_extent: usize,
    owner: ExecutionModuleDispatchBorrow,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for MapUpdateSettlementRequest {
    type Flight = MapUpdateSettlementRequestOwnerFlight;

    type Forward = ();

    type Inverse = ();

    fn prepare(
        &self,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        Ok(((), ()))
    }

    fn prepare_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn validate_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let () = storage;
        let MapUpdateSettlementRequest {
            generation,
            resume_ip,
            live,
            y_extent,
            owner,
            _thread_bound,
        } = self;
        MapUpdateSettlementRequestOwnerFlight {
            generation,
            resume_ip,
            live,
            y_extent,
            owner,
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let () = storage;
        let MapUpdateSettlementRequestOwnerFlight {
            generation,
            resume_ip,
            live,
            y_extent,
            owner,
            _thread_bound,
        } = source;
        MapUpdateSettlementRequest {
            generation,
            resume_ip,
            live,
            y_extent,
            owner,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

pub(crate) struct ResidentExceptionMaterializationRequestOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    roots: Option<ResidentExceptionRootSelection>,
    metadata: Option<ResidentExceptionInstallMetadata>,
    plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    retry_writable_initialization: bool,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for ResidentExceptionMaterializationRequest {
    type Flight = ResidentExceptionMaterializationRequestOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (plan_forward, plan_inverse) =
            <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(
                &self.plan, scope, lease,
            )?;
        Ok(((plan_forward,), (plan_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.plan, scope, lease)?;
        Ok((plan_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.plan, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (plan_storage,) = storage;
        let ResidentExceptionMaterializationRequest {
            generation,
            resume_ip,
            roots,
            metadata,
            plan,
            retry_writable_initialization,
            _thread_bound,
        } = self;
        ResidentExceptionMaterializationRequestOwnerFlight {
            generation,
            resume_ip,
            roots,
            metadata,
            plan:
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(
                    plan,
                    plan_storage,
                ),
            retry_writable_initialization,
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (plan_storage,) = storage;
        let ResidentExceptionMaterializationRequestOwnerFlight {
            generation,
            resume_ip,
            roots,
            metadata,
            plan,
            retry_writable_initialization,
            _thread_bound,
        } = source;
        ResidentExceptionMaterializationRequest {
            generation,
            resume_ip,
            roots,
            metadata,
            plan:
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(
                    plan,
                    plan_storage,
                ),
            retry_writable_initialization,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

pub(crate) struct ResidentExceptionUnwindRequestOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    exception_root_count: usize,
    class: dreamvm_error::Class,
    flags: ExceptionFlags,
    target: ResidentExceptionUnwindTarget,
    exception_trace_start: usize,
    exception_trace_mark_count: usize,
    exception_trace_marks: Vec<ResidentExceptionFromMark>,
    plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for ResidentExceptionUnwindRequest {
    type Flight = ResidentExceptionUnwindRequestOwnerFlight;

    type Forward = (crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,);

    type Inverse = (crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,);

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (plan_forward, plan_inverse) =
            <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare(
                &self.plan, scope, lease,
            )?;
        Ok(((plan_forward,), (plan_inverse,)))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let plan_storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.plan, scope, lease)?;
        Ok((plan_storage,))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(&source.plan, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (plan_storage,) = storage;
        let ResidentExceptionUnwindRequest {
            generation,
            resume_ip,
            exception_root_count,
            class,
            flags,
            target,
            exception_trace_start,
            exception_trace_mark_count,
            exception_trace_marks,
            plan,
            _thread_bound,
        } = self;
        ResidentExceptionUnwindRequestOwnerFlight {
            generation,
            resume_ip,
            exception_root_count,
            class,
            flags,
            target,
            exception_trace_start,
            exception_trace_mark_count,
            exception_trace_marks,
            plan:
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::withdraw(
                    plan,
                    plan_storage,
                ),
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (plan_storage,) = storage;
        let ResidentExceptionUnwindRequestOwnerFlight {
            generation,
            resume_ip,
            exception_root_count,
            class,
            flags,
            target,
            exception_trace_start,
            exception_trace_mark_count,
            exception_trace_marks,
            plan,
            _thread_bound,
        } = source;
        ResidentExceptionUnwindRequest {
            generation,
            resume_ip,
            exception_root_count,
            class,
            flags,
            target,
            exception_trace_start,
            exception_trace_mark_count,
            exception_trace_marks,
            plan:
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(
                    plan,
                    plan_storage,
                ),
            _thread_bound: core::marker::PhantomData,
        }
    }
}

pub(crate) struct ResidentProcessBifCompletionOwnerFlight {
    call: crate::resident_owner_transfer::Flight<ResidentProcessBifCall>,
    invocation: crate::resident_owner_transfer::Flight<ResidentStatelessBifInvocation>,
    effect: Option<dreamvm_process::SelectedProcessBifEffect>,
}

impl crate::resident_owner_transfer::Custody for ResidentProcessBifCompletion {
    type Flight = ResidentProcessBifCompletionOwnerFlight;

    type Forward = (
        crate::resident_owner_transfer::Forward<ResidentProcessBifCall>,
        crate::resident_owner_transfer::Forward<ResidentStatelessBifInvocation>,
    );

    type Inverse = (
        crate::resident_owner_transfer::Inverse<ResidentProcessBifCall>,
        crate::resident_owner_transfer::Inverse<ResidentStatelessBifInvocation>,
    );

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (call_forward, call_inverse) =
            <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::prepare(
                &self.call, scope, lease,
            )?;
        let (invocation_forward, invocation_inverse) =
            <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::prepare(
                &self.invocation,
                scope,
                lease,
            )?;
        Ok((
            (call_forward, invocation_forward),
            (call_inverse, invocation_inverse),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let call_storage =
            <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.call,
                scope,
                lease,
            )?;
        let invocation_storage = <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::prepare_restore(&source.invocation, scope, lease)?;
        Ok((call_storage, invocation_storage))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.call,
            scope,
            lease,
        )?;
        <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::validate_restore(&source.invocation, scope, lease)?;
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (call_storage, invocation_storage) = storage;
        let ResidentProcessBifCompletion {
            call,
            invocation,
            effect,
        } = self;
        ResidentProcessBifCompletionOwnerFlight { call: <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::withdraw(call, call_storage), invocation: <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::withdraw(invocation, invocation_storage), effect }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (call_storage, invocation_storage) = storage;
        let ResidentProcessBifCompletionOwnerFlight {
            call,
            invocation,
            effect,
        } = source;
        ResidentProcessBifCompletion {
            call: <ResidentProcessBifCall as crate::resident_owner_transfer::Custody>::restore(
                call,
                call_storage,
            ),
            invocation:
                <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::restore(
                    invocation,
                    invocation_storage,
                ),
            effect,
        }
    }
}

pub(crate) struct WritableConstructionSettlementRequestOwnerFlight {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    live: usize,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for WritableConstructionSettlementRequest {
    type Flight = WritableConstructionSettlementRequestOwnerFlight;

    type Forward = ();

    type Inverse = ();

    fn prepare(
        &self,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        Ok(((), ()))
    }

    fn prepare_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn validate_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let () = storage;
        let WritableConstructionSettlementRequest {
            generation,
            resume_ip,
            live,
            _thread_bound,
        } = self;
        WritableConstructionSettlementRequestOwnerFlight {
            generation,
            resume_ip,
            live,
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let () = storage;
        let WritableConstructionSettlementRequestOwnerFlight {
            generation,
            resume_ip,
            live,
            _thread_bound,
        } = source;
        WritableConstructionSettlementRequest {
            generation,
            resume_ip,
            live,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

pub(crate) struct WritableInitializationRequestOwnerFlight {
    resume_ip: usize,
    capacity: usize,
    x_extent: usize,
    y_extent: usize,
    _thread_bound: (),
}

impl crate::resident_owner_transfer::Custody for WritableInitializationRequest {
    type Flight = WritableInitializationRequestOwnerFlight;

    type Forward = ();

    type Inverse = ();

    fn prepare(
        &self,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        Ok(((), ()))
    }

    fn prepare_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn validate_restore(
        _source: &Self::Flight,
        _scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        _lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        Ok(())
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let () = storage;
        let WritableInitializationRequest {
            resume_ip,
            capacity,
            x_extent,
            y_extent,
            _thread_bound,
        } = self;
        WritableInitializationRequestOwnerFlight {
            resume_ip,
            capacity,
            x_extent,
            y_extent,
            _thread_bound: (),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let () = storage;
        let WritableInitializationRequestOwnerFlight {
            resume_ip,
            capacity,
            x_extent,
            y_extent,
            _thread_bound,
        } = source;
        WritableInitializationRequest {
            resume_ip,
            capacity,
            x_extent,
            y_extent,
            _thread_bound: core::marker::PhantomData,
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum InterpErrorOwnerFlight {
    NativeLocalCallEntryRequested(NativeLocalCallEntryRequest),
    #[cfg(feature = "scoped-transaction-jit")]
    NativeTransactionEntryRequested(NativeTransactionEntryRequest),
    InstructionPointerOutOfRange {
        ip: usize,
        module: String,
    },
    UnsupportedInstruction {
        opcode: u32,
        name: &'static str,
    },
    ForeignActivatedOperand,
    MissingLexicalTermLender,
    LexicalSemanticWorkspaceRequested {
        resume_ip: usize,
    },
    MalformedLexicalOperand,
    LexicalSemanticService {
        resume_ip: usize,
        allocation_retry: bool,
    },
    LexicalSemanticRootRequested {
        resume_ip: usize,
        admission: LexicalSemanticRootAdmission,
    },
    LexicalSemanticFailure(PreparedLexicalSemanticWorkspaceRejection),
    GetMapElementsSettlementRequested {
        request: GetMapElementsSettlementRequest,
    },
    GetMapElementsSettlementFailed(GetMapElementsSettlementFailure),
    MapUpdateSettlementRequested {
        request: crate::resident_owner_transfer::Flight<MapUpdateSettlementRequest>,
    },
    MapUpdateSettlementFailed(MapUpdateSettlementFailure),
    ResidentNifInitSettlementRequested {
        request: ResidentNifInitRequest,
    },
    ResidentNifInitSettlementFailed(ResidentNifInitFailure),
    WritableConstructionSettlementRequested {
        request: crate::resident_owner_transfer::Flight<WritableConstructionSettlementRequest>,
    },
    WritableConstructionSettlementFailed(WritableConstructionSettlementFailure),
    WritableInitializationRequested {
        request: crate::resident_owner_transfer::Flight<WritableInitializationRequest>,
    },
    WritableInitializationFailed(WritableInitializationFailure),
    SelectedTracePatternSourceRequested {
        request: SelectedTracePatternSourceRequest,
    },
    SelectedCallTraceEmissionRequested {
        request: SelectedCallTraceEmissionRequest,
    },
    SelectedSendRequested {
        request: SelectedSendRequest,
    },
    SelectedSendOptionsPending {
        resume_ip: usize,
    },
    RuntimeDebuggerSendRequested {
        request: RuntimeDebuggerSendRequest,
    },
    SelectedInetControlRequested {
        request: SelectedInetControlRequest,
    },
    SelectedTraceSemanticService {
        resume_ip: usize,
        allocation_retry: bool,
    },
    SelectedTracePatternSourceFailed(SelectedTracePatternSourceFailure),
    SelectedMatchSpecSourceFailed(SelectedMatchSpecSourceFailure),
    SelectedCallTraceEmissionFailed(SelectedCallTraceEmissionFailure),
    SelectedSendFailed(SelectedSendFailure),
    InlineApplyContinuationRequired,
    InvalidLabel(Label),
    GuardFailedNoBranch,
    OwnedUncaughtException(OwnedUncaughtException),
    RegisterOutOfBounds {
        reg: Register,
    },
    FunctionNotFound {
        name: AtomIndex,
        arity: u32,
    },
    WaitingForMessage {
        resume_ip: usize,
    },
    Yielded {
        resume_ip: usize,
    },
    InstructionService {
        resume_ip: usize,
    },
    ResidentSourceRetirementRequired {
        resume_ip: usize,
    },
    ResidentYieldingBifReady,
    OperandMaterializationRequested {
        request: OperandMaterializationRequest,
    },
    OperandMaterializationFailed(OperandMaterializationFailure),
    ListDeconstructionRequested {
        request: ListDeconstructionRequest,
    },
    ListDeconstructionFailed(ListDeconstructionFailure),
    TupleElementProjectionRequested {
        request: TupleElementProjectionRequest,
    },
    TupleElementProjectionFailed(TupleElementProjectionFailure),
    UpdateRecordMaterializationRequested {
        request: UpdateRecordMaterializationRequest,
    },
    UpdateRecordMaterializationFailed(UpdateRecordMaterializationFailure),
    PersistentTermSettlementRequested {
        request: ResidentPersistentTermRequest,
    },
    PersistentTermSettlementFailed(ResidentPersistentTermFailure),
    EtsSettlementRequested {
        request: ResidentEtsRequest,
    },
    EtsSettlementFailed(ResidentEtsFailure),
    ResidentReceiveRemovalRequested {
        request: ResidentReceiveRemovalRequest,
    },
    ResidentReceiveService {
        resume_ip: usize,
        allocation_retry: bool,
    },
    ResidentReceiveFailed(ResidentReceiveFailure),
    SelectValMaterializationRequested {
        request: SelectValMaterializationRequest,
    },
    SelectValMaterializationFailed(SelectValMaterializationFailure),
    PutRecordMaterializationRequested {
        request: PutRecordMaterializationRequest,
    },
    PutRecordMaterializationFailed(PutRecordMaterializationFailure),
    ModuleInfoMaterializationRequested {
        request: ModuleInfoMaterializationRequest,
    },
    ModuleInfoMaterializationFailed(ModuleInfoMaterializationFailure),
    ResidentExceptionMaterializationRequested {
        request: crate::resident_owner_transfer::Flight<ResidentExceptionMaterializationRequest>,
    },
    ResidentExceptionMaterializationFailed(ResidentExceptionMaterializationFailure),
    ResidentExceptionUnwindRequested {
        request: crate::resident_owner_transfer::Flight<ResidentExceptionUnwindRequest>,
    },
    ResidentExceptionUnwindFailed(ResidentExceptionUnwindFailure),
    ResidentExceptionUncaughtReady {
        terminal: ResidentExceptionUncaughtTerminal,
    },
    ResidentExceptionReady,
    StatelessBifDispatchRequested {
        request: crate::resident_owner_transfer::Flight<ResidentStatelessBifRequest>,
    },
    PutListConstructionRequested {
        request: ResidentPutListRequest,
    },
    PutTupleConstructionRequested {
        request: ResidentPutTupleRequest,
    },
    BinaryMatchConstructionRequested {
        request: ResidentBinaryMatchRequest,
    },
    ProcessBifSettlementReady {},
    StatelessBifSettlementReady {
        request: PublishedStatelessBifRequest,
        invocation: crate::resident_owner_transfer::Flight<ResidentStatelessBifInvocation>,
    },
    ProcessBifPrepublicationFailed {
        failure: ResidentStatelessBifFailure,
    },
    ProcessBifNotHandled,
    ResidentPortSettlementRequested {
        request: crate::resident_owner_transfer::Flight<ResidentPortSettlementRequest>,
    },
    ResidentPortPrepublicationFailed {
        failure: ResidentStatelessBifFailure,
    },
    StatelessBifDispatchFailed(ResidentStatelessBifFailure),
    ResidentIntrospectAdmissionFailed,
    ResidentInternalSystemTaskAdmissionFailed,
    ResidentInternalSystemTaskServiceBoundary,
    ResidentIntrospectServiceBoundary,
    ResidentSignalServiceBoundary,
    WaitingForTimeout {
        resume_ip: usize,
        timeout_ip: usize,
        timeout_ms: u64,
    },
    Trapped {
        resume_ip: usize,
        future: DebugFuture,
    },
    CallablePurgePending {
        resume_ip: usize,
    },
    ModuleActivationPending {
        resume_ip: usize,
    },
    ModuleActivationRetryInstallFailed,
    Hibernate {
        continuation: HibernateContinuation,
    },
    ModuleNotLoaded {
        module: AtomIndex,
        resume_ip: usize,
    },
    HaltCalled,
    OwnedExit {
        reason: OwnedTerm,
    },
}

pub(crate) enum InterpErrorOwnerForwardStorage {
    NativeLocalCallEntryRequested {},
    #[cfg(feature = "scoped-transaction-jit")]
    NativeTransactionEntryRequested {},
    InstructionPointerOutOfRange {},
    UnsupportedInstruction {},
    ForeignActivatedOperand {},
    MissingLexicalTermLender {},
    LexicalSemanticWorkspaceRequested {},
    MalformedLexicalOperand {},
    LexicalSemanticService {},
    LexicalSemanticRootRequested {},
    LexicalSemanticFailure {},
    GetMapElementsSettlementRequested {},
    GetMapElementsSettlementFailed {},
    MapUpdateSettlementRequested {
        request: crate::resident_owner_transfer::Forward<MapUpdateSettlementRequest>,
    },
    MapUpdateSettlementFailed {},
    ResidentNifInitSettlementRequested {},
    ResidentNifInitSettlementFailed {},
    WritableConstructionSettlementRequested {
        request: crate::resident_owner_transfer::Forward<WritableConstructionSettlementRequest>,
    },
    WritableConstructionSettlementFailed {},
    WritableInitializationRequested {
        request: crate::resident_owner_transfer::Forward<WritableInitializationRequest>,
    },
    WritableInitializationFailed {},
    SelectedTracePatternSourceRequested {},
    SelectedCallTraceEmissionRequested {},
    SelectedSendRequested {},
    SelectedSendOptionsPending {},
    RuntimeDebuggerSendRequested {},
    SelectedInetControlRequested {},
    SelectedTraceSemanticService {},
    SelectedTracePatternSourceFailed {},
    SelectedMatchSpecSourceFailed {},
    SelectedCallTraceEmissionFailed {},
    SelectedSendFailed {},
    InlineApplyContinuationRequired {},
    InvalidLabel {},
    GuardFailedNoBranch {},
    OwnedUncaughtException {},
    RegisterOutOfBounds {},
    FunctionNotFound {},
    WaitingForMessage {},
    Yielded {},
    InstructionService {},
    ResidentSourceRetirementRequired {},
    ResidentYieldingBifReady {},
    OperandMaterializationRequested {},
    OperandMaterializationFailed {},
    ListDeconstructionRequested {},
    ListDeconstructionFailed {},
    TupleElementProjectionRequested {},
    TupleElementProjectionFailed {},
    UpdateRecordMaterializationRequested {},
    UpdateRecordMaterializationFailed {},
    PersistentTermSettlementRequested {},
    PersistentTermSettlementFailed {},
    EtsSettlementRequested {},
    EtsSettlementFailed {},
    ResidentReceiveRemovalRequested {},
    ResidentReceiveService {},
    ResidentReceiveFailed {},
    SelectValMaterializationRequested {},
    SelectValMaterializationFailed {},
    PutRecordMaterializationRequested {},
    PutRecordMaterializationFailed {},
    ModuleInfoMaterializationRequested {},
    ModuleInfoMaterializationFailed {},
    ResidentExceptionMaterializationRequested {
        request: crate::resident_owner_transfer::Forward<ResidentExceptionMaterializationRequest>,
    },
    ResidentExceptionMaterializationFailed {},
    ResidentExceptionUnwindRequested {
        request: crate::resident_owner_transfer::Forward<ResidentExceptionUnwindRequest>,
    },
    ResidentExceptionUnwindFailed {},
    ResidentExceptionUncaughtReady {},
    ResidentExceptionReady {},
    StatelessBifDispatchRequested {
        request: crate::resident_owner_transfer::Forward<ResidentStatelessBifRequest>,
    },
    PutListConstructionRequested {},
    PutTupleConstructionRequested {},
    BinaryMatchConstructionRequested {},
    ProcessBifSettlementReady {},
    StatelessBifSettlementReady {
        invocation: crate::resident_owner_transfer::Forward<ResidentStatelessBifInvocation>,
    },
    ProcessBifPrepublicationFailed {},
    ProcessBifNotHandled {},
    ResidentPortSettlementRequested {
        request: crate::resident_owner_transfer::Forward<ResidentPortSettlementRequest>,
    },
    ResidentPortPrepublicationFailed {},
    StatelessBifDispatchFailed {},
    ResidentIntrospectAdmissionFailed {},
    ResidentInternalSystemTaskAdmissionFailed {},
    ResidentInternalSystemTaskServiceBoundary {},
    ResidentIntrospectServiceBoundary {},
    ResidentSignalServiceBoundary {},
    WaitingForTimeout {},
    Trapped {},
    CallablePurgePending {},
    ModuleActivationPending {},
    ModuleActivationRetryInstallFailed {},
    Hibernate {},
    ModuleNotLoaded {},
    HaltCalled {},
    OwnedExit {},
}

pub(crate) enum InterpErrorOwnerInverseStorage {
    NativeLocalCallEntryRequested {},
    #[cfg(feature = "scoped-transaction-jit")]
    NativeTransactionEntryRequested {},
    InstructionPointerOutOfRange {},
    UnsupportedInstruction {},
    ForeignActivatedOperand {},
    MissingLexicalTermLender {},
    LexicalSemanticWorkspaceRequested {},
    MalformedLexicalOperand {},
    LexicalSemanticService {},
    LexicalSemanticRootRequested {},
    LexicalSemanticFailure {},
    GetMapElementsSettlementRequested {},
    GetMapElementsSettlementFailed {},
    MapUpdateSettlementRequested {
        request: crate::resident_owner_transfer::Inverse<MapUpdateSettlementRequest>,
    },
    MapUpdateSettlementFailed {},
    ResidentNifInitSettlementRequested {},
    ResidentNifInitSettlementFailed {},
    WritableConstructionSettlementRequested {
        request: crate::resident_owner_transfer::Inverse<WritableConstructionSettlementRequest>,
    },
    WritableConstructionSettlementFailed {},
    WritableInitializationRequested {
        request: crate::resident_owner_transfer::Inverse<WritableInitializationRequest>,
    },
    WritableInitializationFailed {},
    SelectedTracePatternSourceRequested {},
    SelectedCallTraceEmissionRequested {},
    SelectedSendRequested {},
    SelectedSendOptionsPending {},
    RuntimeDebuggerSendRequested {},
    SelectedInetControlRequested {},
    SelectedTraceSemanticService {},
    SelectedTracePatternSourceFailed {},
    SelectedMatchSpecSourceFailed {},
    SelectedCallTraceEmissionFailed {},
    SelectedSendFailed {},
    InlineApplyContinuationRequired {},
    InvalidLabel {},
    GuardFailedNoBranch {},
    OwnedUncaughtException {},
    RegisterOutOfBounds {},
    FunctionNotFound {},
    WaitingForMessage {},
    Yielded {},
    InstructionService {},
    ResidentSourceRetirementRequired {},
    ResidentYieldingBifReady {},
    OperandMaterializationRequested {},
    OperandMaterializationFailed {},
    ListDeconstructionRequested {},
    ListDeconstructionFailed {},
    TupleElementProjectionRequested {},
    TupleElementProjectionFailed {},
    UpdateRecordMaterializationRequested {},
    UpdateRecordMaterializationFailed {},
    PersistentTermSettlementRequested {},
    PersistentTermSettlementFailed {},
    EtsSettlementRequested {},
    EtsSettlementFailed {},
    ResidentReceiveRemovalRequested {},
    ResidentReceiveService {},
    ResidentReceiveFailed {},
    SelectValMaterializationRequested {},
    SelectValMaterializationFailed {},
    PutRecordMaterializationRequested {},
    PutRecordMaterializationFailed {},
    ModuleInfoMaterializationRequested {},
    ModuleInfoMaterializationFailed {},
    ResidentExceptionMaterializationRequested {
        request: crate::resident_owner_transfer::Inverse<ResidentExceptionMaterializationRequest>,
    },
    ResidentExceptionMaterializationFailed {},
    ResidentExceptionUnwindRequested {
        request: crate::resident_owner_transfer::Inverse<ResidentExceptionUnwindRequest>,
    },
    ResidentExceptionUnwindFailed {},
    ResidentExceptionUncaughtReady {},
    ResidentExceptionReady {},
    StatelessBifDispatchRequested {
        request: crate::resident_owner_transfer::Inverse<ResidentStatelessBifRequest>,
    },
    PutListConstructionRequested {},
    PutTupleConstructionRequested {},
    BinaryMatchConstructionRequested {},
    ProcessBifSettlementReady {},
    StatelessBifSettlementReady {
        invocation: crate::resident_owner_transfer::Inverse<ResidentStatelessBifInvocation>,
    },
    ProcessBifPrepublicationFailed {},
    ProcessBifNotHandled {},
    ResidentPortSettlementRequested {
        request: crate::resident_owner_transfer::Inverse<ResidentPortSettlementRequest>,
    },
    ResidentPortPrepublicationFailed {},
    StatelessBifDispatchFailed {},
    ResidentIntrospectAdmissionFailed {},
    ResidentInternalSystemTaskAdmissionFailed {},
    ResidentInternalSystemTaskServiceBoundary {},
    ResidentIntrospectServiceBoundary {},
    ResidentSignalServiceBoundary {},
    WaitingForTimeout {},
    Trapped {},
    CallablePurgePending {},
    ModuleActivationPending {},
    ModuleActivationRetryInstallFailed {},
    Hibernate {},
    ModuleNotLoaded {},
    HaltCalled {},
    OwnedExit {},
}

impl crate::resident_owner_transfer::Custody for InterpError {
    type Flight = InterpErrorOwnerFlight;

    type Forward = InterpErrorOwnerForwardStorage;

    type Inverse = InterpErrorOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            InterpError::NativeLocalCallEntryRequested(_) => Ok((
                InterpErrorOwnerForwardStorage::NativeLocalCallEntryRequested {},
                InterpErrorOwnerInverseStorage::NativeLocalCallEntryRequested {},
            )),
            #[cfg(feature = "scoped-transaction-jit")]
            InterpError::NativeTransactionEntryRequested(_) => Ok((
                InterpErrorOwnerForwardStorage::NativeTransactionEntryRequested {},
                InterpErrorOwnerInverseStorage::NativeTransactionEntryRequested {},
            )),
            InterpError::InstructionPointerOutOfRange { .. } => Ok((
                InterpErrorOwnerForwardStorage::InstructionPointerOutOfRange {},
                InterpErrorOwnerInverseStorage::InstructionPointerOutOfRange {},
            )),
            InterpError::UnsupportedInstruction { .. } => Ok((
                InterpErrorOwnerForwardStorage::UnsupportedInstruction {},
                InterpErrorOwnerInverseStorage::UnsupportedInstruction {},
            )),
            InterpError::ForeignActivatedOperand => Ok((
                InterpErrorOwnerForwardStorage::ForeignActivatedOperand {},
                InterpErrorOwnerInverseStorage::ForeignActivatedOperand {},
            )),
            InterpError::MissingLexicalTermLender => Ok((
                InterpErrorOwnerForwardStorage::MissingLexicalTermLender {},
                InterpErrorOwnerInverseStorage::MissingLexicalTermLender {},
            )),
            InterpError::LexicalSemanticWorkspaceRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::LexicalSemanticWorkspaceRequested {},
                InterpErrorOwnerInverseStorage::LexicalSemanticWorkspaceRequested {},
            )),
            InterpError::MalformedLexicalOperand => Ok((
                InterpErrorOwnerForwardStorage::MalformedLexicalOperand {},
                InterpErrorOwnerInverseStorage::MalformedLexicalOperand {},
            )),
            InterpError::LexicalSemanticService { .. } => Ok((
                InterpErrorOwnerForwardStorage::LexicalSemanticService {},
                InterpErrorOwnerInverseStorage::LexicalSemanticService {},
            )),
            InterpError::LexicalSemanticRootRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::LexicalSemanticRootRequested {},
                InterpErrorOwnerInverseStorage::LexicalSemanticRootRequested {},
            )),
            InterpError::LexicalSemanticFailure(_) => Ok((
                InterpErrorOwnerForwardStorage::LexicalSemanticFailure {},
                InterpErrorOwnerInverseStorage::LexicalSemanticFailure {},
            )),
            InterpError::GetMapElementsSettlementRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::GetMapElementsSettlementRequested {},
                InterpErrorOwnerInverseStorage::GetMapElementsSettlementRequested {},
            )),
            InterpError::GetMapElementsSettlementFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::GetMapElementsSettlementFailed {},
                InterpErrorOwnerInverseStorage::GetMapElementsSettlementFailed {},
            )),
            InterpError::MapUpdateSettlementRequested { request, .. } => {
                let (request_forward, request_inverse) = <MapUpdateSettlementRequest as crate::resident_owner_transfer::Custody>::prepare(request, scope, lease)?;
                Ok((
                    InterpErrorOwnerForwardStorage::MapUpdateSettlementRequested {
                        request: request_forward,
                    },
                    InterpErrorOwnerInverseStorage::MapUpdateSettlementRequested {
                        request: request_inverse,
                    },
                ))
            }
            InterpError::MapUpdateSettlementFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::MapUpdateSettlementFailed {},
                InterpErrorOwnerInverseStorage::MapUpdateSettlementFailed {},
            )),
            InterpError::ResidentNifInitSettlementRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::ResidentNifInitSettlementRequested {},
                InterpErrorOwnerInverseStorage::ResidentNifInitSettlementRequested {},
            )),
            InterpError::ResidentNifInitSettlementFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::ResidentNifInitSettlementFailed {},
                InterpErrorOwnerInverseStorage::ResidentNifInitSettlementFailed {},
            )),
            InterpError::WritableConstructionSettlementRequested { request, .. } => {
                let (request_forward, request_inverse) = <WritableConstructionSettlementRequest as crate::resident_owner_transfer::Custody>::prepare(request, scope, lease)?;
                Ok((
                    InterpErrorOwnerForwardStorage::WritableConstructionSettlementRequested {
                        request: request_forward,
                    },
                    InterpErrorOwnerInverseStorage::WritableConstructionSettlementRequested {
                        request: request_inverse,
                    },
                ))
            }
            InterpError::WritableConstructionSettlementFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::WritableConstructionSettlementFailed {},
                InterpErrorOwnerInverseStorage::WritableConstructionSettlementFailed {},
            )),
            InterpError::WritableInitializationRequested { request, .. } => {
                let (request_forward, request_inverse) = <WritableInitializationRequest as crate::resident_owner_transfer::Custody>::prepare(request, scope, lease)?;
                Ok((
                    InterpErrorOwnerForwardStorage::WritableInitializationRequested {
                        request: request_forward,
                    },
                    InterpErrorOwnerInverseStorage::WritableInitializationRequested {
                        request: request_inverse,
                    },
                ))
            }
            InterpError::WritableInitializationFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::WritableInitializationFailed {},
                InterpErrorOwnerInverseStorage::WritableInitializationFailed {},
            )),
            InterpError::SelectedTracePatternSourceRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::SelectedTracePatternSourceRequested {},
                InterpErrorOwnerInverseStorage::SelectedTracePatternSourceRequested {},
            )),
            InterpError::SelectedCallTraceEmissionRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::SelectedCallTraceEmissionRequested {},
                InterpErrorOwnerInverseStorage::SelectedCallTraceEmissionRequested {},
            )),
            InterpError::SelectedSendRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::SelectedSendRequested {},
                InterpErrorOwnerInverseStorage::SelectedSendRequested {},
            )),
            InterpError::SelectedSendOptionsPending { .. } => Ok((
                InterpErrorOwnerForwardStorage::SelectedSendOptionsPending {},
                InterpErrorOwnerInverseStorage::SelectedSendOptionsPending {},
            )),
            InterpError::RuntimeDebuggerSendRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::RuntimeDebuggerSendRequested {},
                InterpErrorOwnerInverseStorage::RuntimeDebuggerSendRequested {},
            )),
            InterpError::SelectedInetControlRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::SelectedInetControlRequested {},
                InterpErrorOwnerInverseStorage::SelectedInetControlRequested {},
            )),
            InterpError::SelectedTraceSemanticService { .. } => Ok((
                InterpErrorOwnerForwardStorage::SelectedTraceSemanticService {},
                InterpErrorOwnerInverseStorage::SelectedTraceSemanticService {},
            )),
            InterpError::SelectedTracePatternSourceFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::SelectedTracePatternSourceFailed {},
                InterpErrorOwnerInverseStorage::SelectedTracePatternSourceFailed {},
            )),
            InterpError::SelectedMatchSpecSourceFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::SelectedMatchSpecSourceFailed {},
                InterpErrorOwnerInverseStorage::SelectedMatchSpecSourceFailed {},
            )),
            InterpError::SelectedCallTraceEmissionFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::SelectedCallTraceEmissionFailed {},
                InterpErrorOwnerInverseStorage::SelectedCallTraceEmissionFailed {},
            )),
            InterpError::SelectedSendFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::SelectedSendFailed {},
                InterpErrorOwnerInverseStorage::SelectedSendFailed {},
            )),
            InterpError::InlineApplyContinuationRequired => Ok((
                InterpErrorOwnerForwardStorage::InlineApplyContinuationRequired {},
                InterpErrorOwnerInverseStorage::InlineApplyContinuationRequired {},
            )),
            InterpError::InvalidLabel(_) => Ok((
                InterpErrorOwnerForwardStorage::InvalidLabel {},
                InterpErrorOwnerInverseStorage::InvalidLabel {},
            )),
            InterpError::GuardFailedNoBranch => Ok((
                InterpErrorOwnerForwardStorage::GuardFailedNoBranch {},
                InterpErrorOwnerInverseStorage::GuardFailedNoBranch {},
            )),
            InterpError::OwnedUncaughtException(_) => Ok((
                InterpErrorOwnerForwardStorage::OwnedUncaughtException {},
                InterpErrorOwnerInverseStorage::OwnedUncaughtException {},
            )),
            InterpError::RegisterOutOfBounds { .. } => Ok((
                InterpErrorOwnerForwardStorage::RegisterOutOfBounds {},
                InterpErrorOwnerInverseStorage::RegisterOutOfBounds {},
            )),
            InterpError::FunctionNotFound { .. } => Ok((
                InterpErrorOwnerForwardStorage::FunctionNotFound {},
                InterpErrorOwnerInverseStorage::FunctionNotFound {},
            )),
            InterpError::WaitingForMessage { .. } => Ok((
                InterpErrorOwnerForwardStorage::WaitingForMessage {},
                InterpErrorOwnerInverseStorage::WaitingForMessage {},
            )),
            InterpError::Yielded { .. } => Ok((
                InterpErrorOwnerForwardStorage::Yielded {},
                InterpErrorOwnerInverseStorage::Yielded {},
            )),
            InterpError::InstructionService { .. } => Ok((
                InterpErrorOwnerForwardStorage::InstructionService {},
                InterpErrorOwnerInverseStorage::InstructionService {},
            )),
            InterpError::ResidentSourceRetirementRequired { .. } => Ok((
                InterpErrorOwnerForwardStorage::ResidentSourceRetirementRequired {},
                InterpErrorOwnerInverseStorage::ResidentSourceRetirementRequired {},
            )),
            InterpError::ResidentYieldingBifReady => Ok((
                InterpErrorOwnerForwardStorage::ResidentYieldingBifReady {},
                InterpErrorOwnerInverseStorage::ResidentYieldingBifReady {},
            )),
            InterpError::OperandMaterializationRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::OperandMaterializationRequested {},
                InterpErrorOwnerInverseStorage::OperandMaterializationRequested {},
            )),
            InterpError::OperandMaterializationFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::OperandMaterializationFailed {},
                InterpErrorOwnerInverseStorage::OperandMaterializationFailed {},
            )),
            InterpError::ListDeconstructionRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::ListDeconstructionRequested {},
                InterpErrorOwnerInverseStorage::ListDeconstructionRequested {},
            )),
            InterpError::ListDeconstructionFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::ListDeconstructionFailed {},
                InterpErrorOwnerInverseStorage::ListDeconstructionFailed {},
            )),
            InterpError::TupleElementProjectionRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::TupleElementProjectionRequested {},
                InterpErrorOwnerInverseStorage::TupleElementProjectionRequested {},
            )),
            InterpError::TupleElementProjectionFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::TupleElementProjectionFailed {},
                InterpErrorOwnerInverseStorage::TupleElementProjectionFailed {},
            )),
            InterpError::UpdateRecordMaterializationRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::UpdateRecordMaterializationRequested {},
                InterpErrorOwnerInverseStorage::UpdateRecordMaterializationRequested {},
            )),
            InterpError::UpdateRecordMaterializationFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::UpdateRecordMaterializationFailed {},
                InterpErrorOwnerInverseStorage::UpdateRecordMaterializationFailed {},
            )),
            InterpError::PersistentTermSettlementRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::PersistentTermSettlementRequested {},
                InterpErrorOwnerInverseStorage::PersistentTermSettlementRequested {},
            )),
            InterpError::PersistentTermSettlementFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::PersistentTermSettlementFailed {},
                InterpErrorOwnerInverseStorage::PersistentTermSettlementFailed {},
            )),
            InterpError::EtsSettlementRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::EtsSettlementRequested {},
                InterpErrorOwnerInverseStorage::EtsSettlementRequested {},
            )),
            InterpError::EtsSettlementFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::EtsSettlementFailed {},
                InterpErrorOwnerInverseStorage::EtsSettlementFailed {},
            )),
            InterpError::ResidentReceiveRemovalRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::ResidentReceiveRemovalRequested {},
                InterpErrorOwnerInverseStorage::ResidentReceiveRemovalRequested {},
            )),
            InterpError::ResidentReceiveService { .. } => Ok((
                InterpErrorOwnerForwardStorage::ResidentReceiveService {},
                InterpErrorOwnerInverseStorage::ResidentReceiveService {},
            )),
            InterpError::ResidentReceiveFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::ResidentReceiveFailed {},
                InterpErrorOwnerInverseStorage::ResidentReceiveFailed {},
            )),
            InterpError::SelectValMaterializationRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::SelectValMaterializationRequested {},
                InterpErrorOwnerInverseStorage::SelectValMaterializationRequested {},
            )),
            InterpError::SelectValMaterializationFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::SelectValMaterializationFailed {},
                InterpErrorOwnerInverseStorage::SelectValMaterializationFailed {},
            )),
            InterpError::PutRecordMaterializationRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::PutRecordMaterializationRequested {},
                InterpErrorOwnerInverseStorage::PutRecordMaterializationRequested {},
            )),
            InterpError::PutRecordMaterializationFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::PutRecordMaterializationFailed {},
                InterpErrorOwnerInverseStorage::PutRecordMaterializationFailed {},
            )),
            InterpError::ModuleInfoMaterializationRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::ModuleInfoMaterializationRequested {},
                InterpErrorOwnerInverseStorage::ModuleInfoMaterializationRequested {},
            )),
            InterpError::ModuleInfoMaterializationFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::ModuleInfoMaterializationFailed {},
                InterpErrorOwnerInverseStorage::ModuleInfoMaterializationFailed {},
            )),
            InterpError::ResidentExceptionMaterializationRequested { request, .. } => {
                let (request_forward, request_inverse) = <ResidentExceptionMaterializationRequest as crate::resident_owner_transfer::Custody>::prepare(request, scope, lease)?;
                Ok((
                    InterpErrorOwnerForwardStorage::ResidentExceptionMaterializationRequested {
                        request: request_forward,
                    },
                    InterpErrorOwnerInverseStorage::ResidentExceptionMaterializationRequested {
                        request: request_inverse,
                    },
                ))
            }
            InterpError::ResidentExceptionMaterializationFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::ResidentExceptionMaterializationFailed {},
                InterpErrorOwnerInverseStorage::ResidentExceptionMaterializationFailed {},
            )),
            InterpError::ResidentExceptionUnwindRequested { request, .. } => {
                let (request_forward, request_inverse) = <ResidentExceptionUnwindRequest as crate::resident_owner_transfer::Custody>::prepare(request, scope, lease)?;
                Ok((
                    InterpErrorOwnerForwardStorage::ResidentExceptionUnwindRequested {
                        request: request_forward,
                    },
                    InterpErrorOwnerInverseStorage::ResidentExceptionUnwindRequested {
                        request: request_inverse,
                    },
                ))
            }
            InterpError::ResidentExceptionUnwindFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::ResidentExceptionUnwindFailed {},
                InterpErrorOwnerInverseStorage::ResidentExceptionUnwindFailed {},
            )),
            InterpError::ResidentExceptionUncaughtReady { .. } => Ok((
                InterpErrorOwnerForwardStorage::ResidentExceptionUncaughtReady {},
                InterpErrorOwnerInverseStorage::ResidentExceptionUncaughtReady {},
            )),
            InterpError::ResidentExceptionReady => Ok((
                InterpErrorOwnerForwardStorage::ResidentExceptionReady {},
                InterpErrorOwnerInverseStorage::ResidentExceptionReady {},
            )),
            InterpError::StatelessBifDispatchRequested { request } => {
                let (request_forward, request_inverse) =
                    <ResidentStatelessBifRequest as crate::resident_owner_transfer::Custody>::prepare(
                        request, scope, lease,
                    )?;
                Ok((
                    InterpErrorOwnerForwardStorage::StatelessBifDispatchRequested {
                        request: request_forward,
                    },
                    InterpErrorOwnerInverseStorage::StatelessBifDispatchRequested {
                        request: request_inverse,
                    },
                ))
            }
            InterpError::PutListConstructionRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::PutListConstructionRequested {},
                InterpErrorOwnerInverseStorage::PutListConstructionRequested {},
            )),
            InterpError::PutTupleConstructionRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::PutTupleConstructionRequested {},
                InterpErrorOwnerInverseStorage::PutTupleConstructionRequested {},
            )),
            InterpError::BinaryMatchConstructionRequested { .. } => Ok((
                InterpErrorOwnerForwardStorage::BinaryMatchConstructionRequested {},
                InterpErrorOwnerInverseStorage::BinaryMatchConstructionRequested {},
            )),
            InterpError::ProcessBifSettlementReady => Ok((
                InterpErrorOwnerForwardStorage::ProcessBifSettlementReady {},
                InterpErrorOwnerInverseStorage::ProcessBifSettlementReady {},
            )),
            InterpError::StatelessBifSettlementReady {
                request,
                invocation,
            } => {
                request.assert_detached_root_contract();
                let (invocation_forward, invocation_inverse) = <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::prepare(invocation, scope, lease)?;
                Ok((
                    InterpErrorOwnerForwardStorage::StatelessBifSettlementReady {
                        invocation: invocation_forward,
                    },
                    InterpErrorOwnerInverseStorage::StatelessBifSettlementReady {
                        invocation: invocation_inverse,
                    },
                ))
            }
            InterpError::ProcessBifPrepublicationFailed { .. } => Ok((
                InterpErrorOwnerForwardStorage::ProcessBifPrepublicationFailed {},
                InterpErrorOwnerInverseStorage::ProcessBifPrepublicationFailed {},
            )),
            InterpError::ProcessBifNotHandled => Ok((
                InterpErrorOwnerForwardStorage::ProcessBifNotHandled {},
                InterpErrorOwnerInverseStorage::ProcessBifNotHandled {},
            )),
            InterpError::ResidentPortSettlementRequested { request, .. } => {
                let (request_forward, request_inverse) = <ResidentPortSettlementRequest as crate::resident_owner_transfer::Custody>::prepare(request, scope, lease)?;
                Ok((
                    InterpErrorOwnerForwardStorage::ResidentPortSettlementRequested {
                        request: request_forward,
                    },
                    InterpErrorOwnerInverseStorage::ResidentPortSettlementRequested {
                        request: request_inverse,
                    },
                ))
            }
            InterpError::ResidentPortPrepublicationFailed { .. } => Ok((
                InterpErrorOwnerForwardStorage::ResidentPortPrepublicationFailed {},
                InterpErrorOwnerInverseStorage::ResidentPortPrepublicationFailed {},
            )),
            InterpError::StatelessBifDispatchFailed(_) => Ok((
                InterpErrorOwnerForwardStorage::StatelessBifDispatchFailed {},
                InterpErrorOwnerInverseStorage::StatelessBifDispatchFailed {},
            )),
            InterpError::ResidentIntrospectAdmissionFailed => Ok((
                InterpErrorOwnerForwardStorage::ResidentIntrospectAdmissionFailed {},
                InterpErrorOwnerInverseStorage::ResidentIntrospectAdmissionFailed {},
            )),
            InterpError::ResidentInternalSystemTaskAdmissionFailed => Ok((
                InterpErrorOwnerForwardStorage::ResidentInternalSystemTaskAdmissionFailed {},
                InterpErrorOwnerInverseStorage::ResidentInternalSystemTaskAdmissionFailed {},
            )),
            InterpError::ResidentInternalSystemTaskServiceBoundary => Ok((
                InterpErrorOwnerForwardStorage::ResidentInternalSystemTaskServiceBoundary {},
                InterpErrorOwnerInverseStorage::ResidentInternalSystemTaskServiceBoundary {},
            )),
            InterpError::ResidentIntrospectServiceBoundary => Ok((
                InterpErrorOwnerForwardStorage::ResidentIntrospectServiceBoundary {},
                InterpErrorOwnerInverseStorage::ResidentIntrospectServiceBoundary {},
            )),
            InterpError::ResidentSignalServiceBoundary => Ok((
                InterpErrorOwnerForwardStorage::ResidentSignalServiceBoundary {},
                InterpErrorOwnerInverseStorage::ResidentSignalServiceBoundary {},
            )),
            InterpError::WaitingForTimeout { .. } => Ok((
                InterpErrorOwnerForwardStorage::WaitingForTimeout {},
                InterpErrorOwnerInverseStorage::WaitingForTimeout {},
            )),
            InterpError::Trapped { .. } => Ok((
                InterpErrorOwnerForwardStorage::Trapped {},
                InterpErrorOwnerInverseStorage::Trapped {},
            )),
            InterpError::CallablePurgePending { .. } => Ok((
                InterpErrorOwnerForwardStorage::CallablePurgePending {},
                InterpErrorOwnerInverseStorage::CallablePurgePending {},
            )),
            InterpError::ModuleActivationPending { .. } => Ok((
                InterpErrorOwnerForwardStorage::ModuleActivationPending {},
                InterpErrorOwnerInverseStorage::ModuleActivationPending {},
            )),
            InterpError::ModuleActivationRetryInstallFailed => Ok((
                InterpErrorOwnerForwardStorage::ModuleActivationRetryInstallFailed {},
                InterpErrorOwnerInverseStorage::ModuleActivationRetryInstallFailed {},
            )),
            InterpError::Hibernate { .. } => Ok((
                InterpErrorOwnerForwardStorage::Hibernate {},
                InterpErrorOwnerInverseStorage::Hibernate {},
            )),
            InterpError::ModuleNotLoaded { .. } => Ok((
                InterpErrorOwnerForwardStorage::ModuleNotLoaded {},
                InterpErrorOwnerInverseStorage::ModuleNotLoaded {},
            )),
            InterpError::HaltCalled => Ok((
                InterpErrorOwnerForwardStorage::HaltCalled {},
                InterpErrorOwnerInverseStorage::HaltCalled {},
            )),
            InterpError::OwnedExit { .. } => Ok((
                InterpErrorOwnerForwardStorage::OwnedExit {},
                InterpErrorOwnerInverseStorage::OwnedExit {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            InterpErrorOwnerFlight::NativeLocalCallEntryRequested(_) => {
                Ok(InterpErrorOwnerInverseStorage::NativeLocalCallEntryRequested {})
            }
            #[cfg(feature = "scoped-transaction-jit")]
            InterpErrorOwnerFlight::NativeTransactionEntryRequested(_) => {
                Ok(InterpErrorOwnerInverseStorage::NativeTransactionEntryRequested {})
            }
            InterpErrorOwnerFlight::InstructionPointerOutOfRange { .. } => {
                Ok(InterpErrorOwnerInverseStorage::InstructionPointerOutOfRange {})
            }
            InterpErrorOwnerFlight::UnsupportedInstruction { .. } => {
                Ok(InterpErrorOwnerInverseStorage::UnsupportedInstruction {})
            }
            InterpErrorOwnerFlight::ForeignActivatedOperand => {
                Ok(InterpErrorOwnerInverseStorage::ForeignActivatedOperand {})
            }
            InterpErrorOwnerFlight::MissingLexicalTermLender => {
                Ok(InterpErrorOwnerInverseStorage::MissingLexicalTermLender {})
            }
            InterpErrorOwnerFlight::LexicalSemanticWorkspaceRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::LexicalSemanticWorkspaceRequested {})
            }
            InterpErrorOwnerFlight::MalformedLexicalOperand => {
                Ok(InterpErrorOwnerInverseStorage::MalformedLexicalOperand {})
            }
            InterpErrorOwnerFlight::LexicalSemanticService { .. } => {
                Ok(InterpErrorOwnerInverseStorage::LexicalSemanticService {})
            }
            InterpErrorOwnerFlight::LexicalSemanticRootRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::LexicalSemanticRootRequested {})
            }
            InterpErrorOwnerFlight::LexicalSemanticFailure(_) => {
                Ok(InterpErrorOwnerInverseStorage::LexicalSemanticFailure {})
            }
            InterpErrorOwnerFlight::GetMapElementsSettlementRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::GetMapElementsSettlementRequested {})
            }
            InterpErrorOwnerFlight::GetMapElementsSettlementFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::GetMapElementsSettlementFailed {})
            }
            InterpErrorOwnerFlight::MapUpdateSettlementRequested { request, .. } => {
                <MapUpdateSettlementRequest as crate::resident_owner_transfer::Custody>::prepare_restore(request, scope, lease)?;
                Ok(InterpErrorOwnerInverseStorage::MapUpdateSettlementRequested { request: () })
            }
            InterpErrorOwnerFlight::MapUpdateSettlementFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::MapUpdateSettlementFailed {})
            }
            InterpErrorOwnerFlight::ResidentNifInitSettlementRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ResidentNifInitSettlementRequested {})
            }
            InterpErrorOwnerFlight::ResidentNifInitSettlementFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::ResidentNifInitSettlementFailed {})
            }
            InterpErrorOwnerFlight::WritableConstructionSettlementRequested { request, .. } => {
                <WritableConstructionSettlementRequest as crate::resident_owner_transfer::Custody>::prepare_restore(request, scope, lease)?;
                Ok(
                    InterpErrorOwnerInverseStorage::WritableConstructionSettlementRequested {
                        request: (),
                    },
                )
            }
            InterpErrorOwnerFlight::WritableConstructionSettlementFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::WritableConstructionSettlementFailed {})
            }
            InterpErrorOwnerFlight::WritableInitializationRequested { request, .. } => {
                <WritableInitializationRequest as crate::resident_owner_transfer::Custody>::prepare_restore(request, scope, lease)?;
                Ok(InterpErrorOwnerInverseStorage::WritableInitializationRequested { request: () })
            }
            InterpErrorOwnerFlight::WritableInitializationFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::WritableInitializationFailed {})
            }
            InterpErrorOwnerFlight::SelectedTracePatternSourceRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::SelectedTracePatternSourceRequested {})
            }
            InterpErrorOwnerFlight::SelectedCallTraceEmissionRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::SelectedCallTraceEmissionRequested {})
            }
            InterpErrorOwnerFlight::SelectedSendRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::SelectedSendRequested {})
            }
            InterpErrorOwnerFlight::SelectedSendOptionsPending { .. } => {
                Ok(InterpErrorOwnerInverseStorage::SelectedSendOptionsPending {})
            }
            InterpErrorOwnerFlight::RuntimeDebuggerSendRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::RuntimeDebuggerSendRequested {})
            }
            InterpErrorOwnerFlight::SelectedInetControlRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::SelectedInetControlRequested {})
            }
            InterpErrorOwnerFlight::SelectedTraceSemanticService { .. } => {
                Ok(InterpErrorOwnerInverseStorage::SelectedTraceSemanticService {})
            }
            InterpErrorOwnerFlight::SelectedTracePatternSourceFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::SelectedTracePatternSourceFailed {})
            }
            InterpErrorOwnerFlight::SelectedMatchSpecSourceFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::SelectedMatchSpecSourceFailed {})
            }
            InterpErrorOwnerFlight::SelectedCallTraceEmissionFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::SelectedCallTraceEmissionFailed {})
            }
            InterpErrorOwnerFlight::SelectedSendFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::SelectedSendFailed {})
            }
            InterpErrorOwnerFlight::InlineApplyContinuationRequired => {
                Ok(InterpErrorOwnerInverseStorage::InlineApplyContinuationRequired {})
            }
            InterpErrorOwnerFlight::InvalidLabel(_) => {
                Ok(InterpErrorOwnerInverseStorage::InvalidLabel {})
            }
            InterpErrorOwnerFlight::GuardFailedNoBranch => {
                Ok(InterpErrorOwnerInverseStorage::GuardFailedNoBranch {})
            }
            InterpErrorOwnerFlight::OwnedUncaughtException(_) => {
                Ok(InterpErrorOwnerInverseStorage::OwnedUncaughtException {})
            }
            InterpErrorOwnerFlight::RegisterOutOfBounds { .. } => {
                Ok(InterpErrorOwnerInverseStorage::RegisterOutOfBounds {})
            }
            InterpErrorOwnerFlight::FunctionNotFound { .. } => {
                Ok(InterpErrorOwnerInverseStorage::FunctionNotFound {})
            }
            InterpErrorOwnerFlight::WaitingForMessage { .. } => {
                Ok(InterpErrorOwnerInverseStorage::WaitingForMessage {})
            }
            InterpErrorOwnerFlight::Yielded { .. } => {
                Ok(InterpErrorOwnerInverseStorage::Yielded {})
            }
            InterpErrorOwnerFlight::InstructionService { .. } => {
                Ok(InterpErrorOwnerInverseStorage::InstructionService {})
            }
            InterpErrorOwnerFlight::ResidentSourceRetirementRequired { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ResidentSourceRetirementRequired {})
            }
            InterpErrorOwnerFlight::ResidentYieldingBifReady => {
                Ok(InterpErrorOwnerInverseStorage::ResidentYieldingBifReady {})
            }
            InterpErrorOwnerFlight::OperandMaterializationRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::OperandMaterializationRequested {})
            }
            InterpErrorOwnerFlight::OperandMaterializationFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::OperandMaterializationFailed {})
            }
            InterpErrorOwnerFlight::ListDeconstructionRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ListDeconstructionRequested {})
            }
            InterpErrorOwnerFlight::ListDeconstructionFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::ListDeconstructionFailed {})
            }
            InterpErrorOwnerFlight::TupleElementProjectionRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::TupleElementProjectionRequested {})
            }
            InterpErrorOwnerFlight::TupleElementProjectionFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::TupleElementProjectionFailed {})
            }
            InterpErrorOwnerFlight::UpdateRecordMaterializationRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::UpdateRecordMaterializationRequested {})
            }
            InterpErrorOwnerFlight::UpdateRecordMaterializationFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::UpdateRecordMaterializationFailed {})
            }
            InterpErrorOwnerFlight::PersistentTermSettlementRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::PersistentTermSettlementRequested {})
            }
            InterpErrorOwnerFlight::PersistentTermSettlementFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::PersistentTermSettlementFailed {})
            }
            InterpErrorOwnerFlight::EtsSettlementRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::EtsSettlementRequested {})
            }
            InterpErrorOwnerFlight::EtsSettlementFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::EtsSettlementFailed {})
            }
            InterpErrorOwnerFlight::ResidentReceiveRemovalRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ResidentReceiveRemovalRequested {})
            }
            InterpErrorOwnerFlight::ResidentReceiveService { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ResidentReceiveService {})
            }
            InterpErrorOwnerFlight::ResidentReceiveFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::ResidentReceiveFailed {})
            }
            InterpErrorOwnerFlight::SelectValMaterializationRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::SelectValMaterializationRequested {})
            }
            InterpErrorOwnerFlight::SelectValMaterializationFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::SelectValMaterializationFailed {})
            }
            InterpErrorOwnerFlight::PutRecordMaterializationRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::PutRecordMaterializationRequested {})
            }
            InterpErrorOwnerFlight::PutRecordMaterializationFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::PutRecordMaterializationFailed {})
            }
            InterpErrorOwnerFlight::ModuleInfoMaterializationRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ModuleInfoMaterializationRequested {})
            }
            InterpErrorOwnerFlight::ModuleInfoMaterializationFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::ModuleInfoMaterializationFailed {})
            }
            InterpErrorOwnerFlight::ResidentExceptionMaterializationRequested {
                request, ..
            } => {
                let request_storage = <ResidentExceptionMaterializationRequest as crate::resident_owner_transfer::Custody>::prepare_restore(request, scope, lease)?;
                Ok(
                    InterpErrorOwnerInverseStorage::ResidentExceptionMaterializationRequested {
                        request: request_storage,
                    },
                )
            }
            InterpErrorOwnerFlight::ResidentExceptionMaterializationFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::ResidentExceptionMaterializationFailed {})
            }
            InterpErrorOwnerFlight::ResidentExceptionUnwindRequested { request, .. } => {
                let request_storage = <ResidentExceptionUnwindRequest as crate::resident_owner_transfer::Custody>::prepare_restore(request, scope, lease)?;
                Ok(
                    InterpErrorOwnerInverseStorage::ResidentExceptionUnwindRequested {
                        request: request_storage,
                    },
                )
            }
            InterpErrorOwnerFlight::ResidentExceptionUnwindFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::ResidentExceptionUnwindFailed {})
            }
            InterpErrorOwnerFlight::ResidentExceptionUncaughtReady { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ResidentExceptionUncaughtReady {})
            }
            InterpErrorOwnerFlight::ResidentExceptionReady => {
                Ok(InterpErrorOwnerInverseStorage::ResidentExceptionReady {})
            }
            InterpErrorOwnerFlight::StatelessBifDispatchRequested { request } => {
                let request_storage =
                    <ResidentStatelessBifRequest as crate::resident_owner_transfer::Custody>::prepare_restore(
                        request, scope, lease,
                    )?;
                Ok(
                    InterpErrorOwnerInverseStorage::StatelessBifDispatchRequested {
                        request: request_storage,
                    },
                )
            }
            InterpErrorOwnerFlight::PutListConstructionRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::PutListConstructionRequested {})
            }
            InterpErrorOwnerFlight::PutTupleConstructionRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::PutTupleConstructionRequested {})
            }
            InterpErrorOwnerFlight::BinaryMatchConstructionRequested { .. } => {
                Ok(InterpErrorOwnerInverseStorage::BinaryMatchConstructionRequested {})
            }
            InterpErrorOwnerFlight::ProcessBifSettlementReady { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ProcessBifSettlementReady {})
            }
            InterpErrorOwnerFlight::StatelessBifSettlementReady {
                request,
                invocation,
            } => {
                request.assert_detached_root_contract();
                let invocation_storage = <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::prepare_restore(invocation, scope, lease)?;
                Ok(
                    InterpErrorOwnerInverseStorage::StatelessBifSettlementReady {
                        invocation: invocation_storage,
                    },
                )
            }
            InterpErrorOwnerFlight::ProcessBifPrepublicationFailed { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ProcessBifPrepublicationFailed {})
            }
            InterpErrorOwnerFlight::ProcessBifNotHandled => {
                Ok(InterpErrorOwnerInverseStorage::ProcessBifNotHandled {})
            }
            InterpErrorOwnerFlight::ResidentPortSettlementRequested { request, .. } => {
                <ResidentPortSettlementRequest as crate::resident_owner_transfer::Custody>::prepare_restore(request, scope, lease)?;
                Ok(InterpErrorOwnerInverseStorage::ResidentPortSettlementRequested { request: () })
            }
            InterpErrorOwnerFlight::ResidentPortPrepublicationFailed { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ResidentPortPrepublicationFailed {})
            }
            InterpErrorOwnerFlight::StatelessBifDispatchFailed(_) => {
                Ok(InterpErrorOwnerInverseStorage::StatelessBifDispatchFailed {})
            }
            InterpErrorOwnerFlight::ResidentIntrospectAdmissionFailed => {
                Ok(InterpErrorOwnerInverseStorage::ResidentIntrospectAdmissionFailed {})
            }
            InterpErrorOwnerFlight::ResidentInternalSystemTaskAdmissionFailed => {
                Ok(InterpErrorOwnerInverseStorage::ResidentInternalSystemTaskAdmissionFailed {})
            }
            InterpErrorOwnerFlight::ResidentInternalSystemTaskServiceBoundary => {
                Ok(InterpErrorOwnerInverseStorage::ResidentInternalSystemTaskServiceBoundary {})
            }
            InterpErrorOwnerFlight::ResidentIntrospectServiceBoundary => {
                Ok(InterpErrorOwnerInverseStorage::ResidentIntrospectServiceBoundary {})
            }
            InterpErrorOwnerFlight::ResidentSignalServiceBoundary => {
                Ok(InterpErrorOwnerInverseStorage::ResidentSignalServiceBoundary {})
            }
            InterpErrorOwnerFlight::WaitingForTimeout { .. } => {
                Ok(InterpErrorOwnerInverseStorage::WaitingForTimeout {})
            }
            InterpErrorOwnerFlight::Trapped { .. } => {
                Ok(InterpErrorOwnerInverseStorage::Trapped {})
            }
            InterpErrorOwnerFlight::CallablePurgePending { .. } => {
                Ok(InterpErrorOwnerInverseStorage::CallablePurgePending {})
            }
            InterpErrorOwnerFlight::ModuleActivationPending { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ModuleActivationPending {})
            }
            InterpErrorOwnerFlight::ModuleActivationRetryInstallFailed => {
                Ok(InterpErrorOwnerInverseStorage::ModuleActivationRetryInstallFailed {})
            }
            InterpErrorOwnerFlight::Hibernate { .. } => {
                Ok(InterpErrorOwnerInverseStorage::Hibernate {})
            }
            InterpErrorOwnerFlight::ModuleNotLoaded { .. } => {
                Ok(InterpErrorOwnerInverseStorage::ModuleNotLoaded {})
            }
            InterpErrorOwnerFlight::HaltCalled => Ok(InterpErrorOwnerInverseStorage::HaltCalled {}),
            InterpErrorOwnerFlight::OwnedExit { .. } => {
                Ok(InterpErrorOwnerInverseStorage::OwnedExit {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            InterpErrorOwnerFlight::NativeLocalCallEntryRequested(_) => Ok(()),
            #[cfg(feature = "scoped-transaction-jit")]
            InterpErrorOwnerFlight::NativeTransactionEntryRequested(_) => Ok(()),
            InterpErrorOwnerFlight::InstructionPointerOutOfRange { .. } => Ok(()),
            InterpErrorOwnerFlight::UnsupportedInstruction { .. } => Ok(()),
            InterpErrorOwnerFlight::ForeignActivatedOperand => Ok(()),
            InterpErrorOwnerFlight::MissingLexicalTermLender => Ok(()),
            InterpErrorOwnerFlight::LexicalSemanticWorkspaceRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::MalformedLexicalOperand => Ok(()),
            InterpErrorOwnerFlight::LexicalSemanticService { .. } => Ok(()),
            InterpErrorOwnerFlight::LexicalSemanticRootRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::LexicalSemanticFailure(_) => Ok(()),
            InterpErrorOwnerFlight::GetMapElementsSettlementRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::GetMapElementsSettlementFailed(_) => Ok(()),
            InterpErrorOwnerFlight::MapUpdateSettlementRequested { request, .. } => {
                <MapUpdateSettlementRequest as crate::resident_owner_transfer::Custody>::validate_restore(request, scope, lease)?;
                Ok(())
            }
            InterpErrorOwnerFlight::MapUpdateSettlementFailed(_) => Ok(()),
            InterpErrorOwnerFlight::ResidentNifInitSettlementRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::ResidentNifInitSettlementFailed(_) => Ok(()),
            InterpErrorOwnerFlight::WritableConstructionSettlementRequested { request, .. } => {
                <WritableConstructionSettlementRequest as crate::resident_owner_transfer::Custody>::validate_restore(request, scope, lease)?;
                Ok(())
            }
            InterpErrorOwnerFlight::WritableConstructionSettlementFailed(_) => Ok(()),
            InterpErrorOwnerFlight::WritableInitializationRequested { request, .. } => {
                <WritableInitializationRequest as crate::resident_owner_transfer::Custody>::validate_restore(request, scope, lease)?;
                Ok(())
            }
            InterpErrorOwnerFlight::WritableInitializationFailed(_) => Ok(()),
            InterpErrorOwnerFlight::SelectedTracePatternSourceRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::SelectedCallTraceEmissionRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::SelectedSendRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::SelectedSendOptionsPending { .. } => Ok(()),
            InterpErrorOwnerFlight::RuntimeDebuggerSendRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::SelectedInetControlRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::SelectedTraceSemanticService { .. } => Ok(()),
            InterpErrorOwnerFlight::SelectedTracePatternSourceFailed(_) => Ok(()),
            InterpErrorOwnerFlight::SelectedMatchSpecSourceFailed(_) => Ok(()),
            InterpErrorOwnerFlight::SelectedCallTraceEmissionFailed(_) => Ok(()),
            InterpErrorOwnerFlight::SelectedSendFailed(_) => Ok(()),
            InterpErrorOwnerFlight::InlineApplyContinuationRequired => Ok(()),
            InterpErrorOwnerFlight::InvalidLabel(_) => Ok(()),
            InterpErrorOwnerFlight::GuardFailedNoBranch => Ok(()),
            InterpErrorOwnerFlight::OwnedUncaughtException(_) => Ok(()),
            InterpErrorOwnerFlight::RegisterOutOfBounds { .. } => Ok(()),
            InterpErrorOwnerFlight::FunctionNotFound { .. } => Ok(()),
            InterpErrorOwnerFlight::WaitingForMessage { .. } => Ok(()),
            InterpErrorOwnerFlight::Yielded { .. } => Ok(()),
            InterpErrorOwnerFlight::InstructionService { .. } => Ok(()),
            InterpErrorOwnerFlight::ResidentSourceRetirementRequired { .. } => Ok(()),
            InterpErrorOwnerFlight::ResidentYieldingBifReady => Ok(()),
            InterpErrorOwnerFlight::OperandMaterializationRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::OperandMaterializationFailed(_) => Ok(()),
            InterpErrorOwnerFlight::ListDeconstructionRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::ListDeconstructionFailed(_) => Ok(()),
            InterpErrorOwnerFlight::TupleElementProjectionRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::TupleElementProjectionFailed(_) => Ok(()),
            InterpErrorOwnerFlight::UpdateRecordMaterializationRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::UpdateRecordMaterializationFailed(_) => Ok(()),
            InterpErrorOwnerFlight::PersistentTermSettlementRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::PersistentTermSettlementFailed(_) => Ok(()),
            InterpErrorOwnerFlight::EtsSettlementRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::EtsSettlementFailed(_) => Ok(()),
            InterpErrorOwnerFlight::ResidentReceiveRemovalRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::ResidentReceiveService { .. } => Ok(()),
            InterpErrorOwnerFlight::ResidentReceiveFailed(_) => Ok(()),
            InterpErrorOwnerFlight::SelectValMaterializationRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::SelectValMaterializationFailed(_) => Ok(()),
            InterpErrorOwnerFlight::PutRecordMaterializationRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::PutRecordMaterializationFailed(_) => Ok(()),
            InterpErrorOwnerFlight::ModuleInfoMaterializationRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::ModuleInfoMaterializationFailed(_) => Ok(()),
            InterpErrorOwnerFlight::ResidentExceptionMaterializationRequested {
                request, ..
            } => {
                <ResidentExceptionMaterializationRequest as crate::resident_owner_transfer::Custody>::validate_restore(request, scope, lease)?;
                Ok(())
            }
            InterpErrorOwnerFlight::ResidentExceptionMaterializationFailed(_) => Ok(()),
            InterpErrorOwnerFlight::ResidentExceptionUnwindRequested { request, .. } => {
                <ResidentExceptionUnwindRequest as crate::resident_owner_transfer::Custody>::validate_restore(request, scope, lease)?;
                Ok(())
            }
            InterpErrorOwnerFlight::ResidentExceptionUnwindFailed(_) => Ok(()),
            InterpErrorOwnerFlight::ResidentExceptionUncaughtReady { .. } => Ok(()),
            InterpErrorOwnerFlight::ResidentExceptionReady => Ok(()),
            InterpErrorOwnerFlight::StatelessBifDispatchRequested { request } => {
                <ResidentStatelessBifRequest as crate::resident_owner_transfer::Custody>::validate_restore(
                    request, scope, lease,
                )
            }
            InterpErrorOwnerFlight::PutListConstructionRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::PutTupleConstructionRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::BinaryMatchConstructionRequested { .. } => Ok(()),
            InterpErrorOwnerFlight::ProcessBifSettlementReady { .. } => Ok(()),
            InterpErrorOwnerFlight::StatelessBifSettlementReady {
                request,
                invocation,
            } => {
                request.assert_detached_root_contract();
                <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::validate_restore(invocation, scope, lease)?;
                Ok(())
            }
            InterpErrorOwnerFlight::ProcessBifPrepublicationFailed { .. } => Ok(()),
            InterpErrorOwnerFlight::ProcessBifNotHandled => Ok(()),
            InterpErrorOwnerFlight::ResidentPortSettlementRequested { request, .. } => {
                <ResidentPortSettlementRequest as crate::resident_owner_transfer::Custody>::validate_restore(request, scope, lease)?;
                Ok(())
            }
            InterpErrorOwnerFlight::ResidentPortPrepublicationFailed { .. } => Ok(()),
            InterpErrorOwnerFlight::StatelessBifDispatchFailed(_) => Ok(()),
            InterpErrorOwnerFlight::ResidentIntrospectAdmissionFailed => Ok(()),
            InterpErrorOwnerFlight::ResidentInternalSystemTaskAdmissionFailed => Ok(()),
            InterpErrorOwnerFlight::ResidentInternalSystemTaskServiceBoundary => Ok(()),
            InterpErrorOwnerFlight::ResidentIntrospectServiceBoundary => Ok(()),
            InterpErrorOwnerFlight::ResidentSignalServiceBoundary => Ok(()),
            InterpErrorOwnerFlight::WaitingForTimeout { .. } => Ok(()),
            InterpErrorOwnerFlight::Trapped { .. } => Ok(()),
            InterpErrorOwnerFlight::CallablePurgePending { .. } => Ok(()),
            InterpErrorOwnerFlight::ModuleActivationPending { .. } => Ok(()),
            InterpErrorOwnerFlight::ModuleActivationRetryInstallFailed => Ok(()),
            InterpErrorOwnerFlight::Hibernate { .. } => Ok(()),
            InterpErrorOwnerFlight::ModuleNotLoaded { .. } => Ok(()),
            InterpErrorOwnerFlight::HaltCalled => Ok(()),
            InterpErrorOwnerFlight::OwnedExit { .. } => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (InterpError::NativeLocalCallEntryRequested(request), InterpErrorOwnerForwardStorage::NativeLocalCallEntryRequested {}) => InterpErrorOwnerFlight::NativeLocalCallEntryRequested(request),
            #[cfg(feature = "scoped-transaction-jit")]
            (InterpError::NativeTransactionEntryRequested(mut request), InterpErrorOwnerForwardStorage::NativeTransactionEntryRequested {}) => {
                request.discard_on_owner_transfer();
                InterpErrorOwnerFlight::NativeTransactionEntryRequested(request)
            },
            (InterpError::InstructionPointerOutOfRange { ip, module }, InterpErrorOwnerForwardStorage::InstructionPointerOutOfRange {  }) => {
                InterpErrorOwnerFlight::InstructionPointerOutOfRange { ip, module }
            }
            (InterpError::UnsupportedInstruction { opcode, name }, InterpErrorOwnerForwardStorage::UnsupportedInstruction {  }) => {
                InterpErrorOwnerFlight::UnsupportedInstruction { opcode, name }
            }
            (InterpError::ForeignActivatedOperand, InterpErrorOwnerForwardStorage::ForeignActivatedOperand {  }) => {
                InterpErrorOwnerFlight::ForeignActivatedOperand
            }
            (InterpError::MissingLexicalTermLender, InterpErrorOwnerForwardStorage::MissingLexicalTermLender {  }) => {
                InterpErrorOwnerFlight::MissingLexicalTermLender
            }
            (InterpError::LexicalSemanticWorkspaceRequested { resume_ip }, InterpErrorOwnerForwardStorage::LexicalSemanticWorkspaceRequested {  }) => {
                InterpErrorOwnerFlight::LexicalSemanticWorkspaceRequested { resume_ip }
            }
            (InterpError::MalformedLexicalOperand, InterpErrorOwnerForwardStorage::MalformedLexicalOperand {  }) => {
                InterpErrorOwnerFlight::MalformedLexicalOperand
            }
            (InterpError::LexicalSemanticService { resume_ip, allocation_retry }, InterpErrorOwnerForwardStorage::LexicalSemanticService {  }) => {
                InterpErrorOwnerFlight::LexicalSemanticService { resume_ip, allocation_retry }
            }
            (InterpError::LexicalSemanticRootRequested { resume_ip, admission }, InterpErrorOwnerForwardStorage::LexicalSemanticRootRequested {  }) => {
                InterpErrorOwnerFlight::LexicalSemanticRootRequested { resume_ip, admission }
            }
            (InterpError::LexicalSemanticFailure(f0), InterpErrorOwnerForwardStorage::LexicalSemanticFailure {  }) => {
                InterpErrorOwnerFlight::LexicalSemanticFailure(f0)
            }
            (InterpError::GetMapElementsSettlementRequested { request }, InterpErrorOwnerForwardStorage::GetMapElementsSettlementRequested {  }) => {
                InterpErrorOwnerFlight::GetMapElementsSettlementRequested { request }
            }
            (InterpError::GetMapElementsSettlementFailed(f0), InterpErrorOwnerForwardStorage::GetMapElementsSettlementFailed {  }) => {
                InterpErrorOwnerFlight::GetMapElementsSettlementFailed(f0)
            }
            (InterpError::MapUpdateSettlementRequested { request }, InterpErrorOwnerForwardStorage::MapUpdateSettlementRequested { request: request_storage }) => {
                InterpErrorOwnerFlight::MapUpdateSettlementRequested { request: <MapUpdateSettlementRequest as crate::resident_owner_transfer::Custody>::withdraw(request, request_storage) }
            }
            (InterpError::MapUpdateSettlementFailed(f0), InterpErrorOwnerForwardStorage::MapUpdateSettlementFailed {  }) => {
                InterpErrorOwnerFlight::MapUpdateSettlementFailed(f0)
            }
            (InterpError::ResidentNifInitSettlementRequested { request }, InterpErrorOwnerForwardStorage::ResidentNifInitSettlementRequested {  }) => {
                InterpErrorOwnerFlight::ResidentNifInitSettlementRequested { request }
            }
            (InterpError::ResidentNifInitSettlementFailed(f0), InterpErrorOwnerForwardStorage::ResidentNifInitSettlementFailed {  }) => {
                InterpErrorOwnerFlight::ResidentNifInitSettlementFailed(f0)
            }
            (InterpError::WritableConstructionSettlementRequested { request }, InterpErrorOwnerForwardStorage::WritableConstructionSettlementRequested { request: request_storage }) => {
                InterpErrorOwnerFlight::WritableConstructionSettlementRequested { request: <WritableConstructionSettlementRequest as crate::resident_owner_transfer::Custody>::withdraw(request, request_storage) }
            }
            (InterpError::WritableConstructionSettlementFailed(f0), InterpErrorOwnerForwardStorage::WritableConstructionSettlementFailed {  }) => {
                InterpErrorOwnerFlight::WritableConstructionSettlementFailed(f0)
            }
            (InterpError::WritableInitializationRequested { request }, InterpErrorOwnerForwardStorage::WritableInitializationRequested { request: request_storage }) => {
                InterpErrorOwnerFlight::WritableInitializationRequested { request: <WritableInitializationRequest as crate::resident_owner_transfer::Custody>::withdraw(request, request_storage) }
            }
            (InterpError::WritableInitializationFailed(f0), InterpErrorOwnerForwardStorage::WritableInitializationFailed {  }) => {
                InterpErrorOwnerFlight::WritableInitializationFailed(f0)
            }
            (InterpError::SelectedTracePatternSourceRequested { request }, InterpErrorOwnerForwardStorage::SelectedTracePatternSourceRequested {  }) => {
                InterpErrorOwnerFlight::SelectedTracePatternSourceRequested { request }
            }
            (InterpError::SelectedCallTraceEmissionRequested { request }, InterpErrorOwnerForwardStorage::SelectedCallTraceEmissionRequested {  }) => {
                InterpErrorOwnerFlight::SelectedCallTraceEmissionRequested { request }
            }
            (InterpError::SelectedSendRequested { request }, InterpErrorOwnerForwardStorage::SelectedSendRequested {  }) => {
                InterpErrorOwnerFlight::SelectedSendRequested { request }
            }
            (InterpError::SelectedSendOptionsPending { resume_ip }, InterpErrorOwnerForwardStorage::SelectedSendOptionsPending {  }) => {
                InterpErrorOwnerFlight::SelectedSendOptionsPending { resume_ip }
            }
            (InterpError::RuntimeDebuggerSendRequested { request }, InterpErrorOwnerForwardStorage::RuntimeDebuggerSendRequested {  }) => {
                InterpErrorOwnerFlight::RuntimeDebuggerSendRequested { request }
            }
            (InterpError::SelectedInetControlRequested { request }, InterpErrorOwnerForwardStorage::SelectedInetControlRequested {  }) => {
                InterpErrorOwnerFlight::SelectedInetControlRequested { request }
            }
            (InterpError::SelectedTraceSemanticService { resume_ip, allocation_retry }, InterpErrorOwnerForwardStorage::SelectedTraceSemanticService {  }) => {
                InterpErrorOwnerFlight::SelectedTraceSemanticService { resume_ip, allocation_retry }
            }
            (InterpError::SelectedTracePatternSourceFailed(f0), InterpErrorOwnerForwardStorage::SelectedTracePatternSourceFailed {  }) => {
                InterpErrorOwnerFlight::SelectedTracePatternSourceFailed(f0)
            }
            (InterpError::SelectedMatchSpecSourceFailed(f0), InterpErrorOwnerForwardStorage::SelectedMatchSpecSourceFailed {  }) => {
                InterpErrorOwnerFlight::SelectedMatchSpecSourceFailed(f0)
            }
            (InterpError::SelectedCallTraceEmissionFailed(f0), InterpErrorOwnerForwardStorage::SelectedCallTraceEmissionFailed {  }) => {
                InterpErrorOwnerFlight::SelectedCallTraceEmissionFailed(f0)
            }
            (InterpError::SelectedSendFailed(f0), InterpErrorOwnerForwardStorage::SelectedSendFailed {  }) => {
                InterpErrorOwnerFlight::SelectedSendFailed(f0)
            }
            (InterpError::InlineApplyContinuationRequired, InterpErrorOwnerForwardStorage::InlineApplyContinuationRequired {  }) => {
                InterpErrorOwnerFlight::InlineApplyContinuationRequired
            }
            (InterpError::InvalidLabel(f0), InterpErrorOwnerForwardStorage::InvalidLabel {  }) => {
                InterpErrorOwnerFlight::InvalidLabel(f0)
            }
            (InterpError::GuardFailedNoBranch, InterpErrorOwnerForwardStorage::GuardFailedNoBranch {  }) => {
                InterpErrorOwnerFlight::GuardFailedNoBranch
            }
            (InterpError::OwnedUncaughtException(f0), InterpErrorOwnerForwardStorage::OwnedUncaughtException {  }) => {
                InterpErrorOwnerFlight::OwnedUncaughtException(f0)
            }
            (InterpError::RegisterOutOfBounds { reg }, InterpErrorOwnerForwardStorage::RegisterOutOfBounds {  }) => {
                InterpErrorOwnerFlight::RegisterOutOfBounds { reg }
            }
            (InterpError::FunctionNotFound { name, arity }, InterpErrorOwnerForwardStorage::FunctionNotFound {  }) => {
                InterpErrorOwnerFlight::FunctionNotFound { name, arity }
            }
            (InterpError::WaitingForMessage { resume_ip }, InterpErrorOwnerForwardStorage::WaitingForMessage {  }) => {
                InterpErrorOwnerFlight::WaitingForMessage { resume_ip }
            }
            (InterpError::Yielded { resume_ip }, InterpErrorOwnerForwardStorage::Yielded {  }) => {
                InterpErrorOwnerFlight::Yielded { resume_ip }
            }
            (InterpError::InstructionService { resume_ip }, InterpErrorOwnerForwardStorage::InstructionService {  }) => {
                InterpErrorOwnerFlight::InstructionService { resume_ip }
            }
            (InterpError::ResidentSourceRetirementRequired { resume_ip }, InterpErrorOwnerForwardStorage::ResidentSourceRetirementRequired {  }) => {
                InterpErrorOwnerFlight::ResidentSourceRetirementRequired { resume_ip }
            }
            (InterpError::ResidentYieldingBifReady, InterpErrorOwnerForwardStorage::ResidentYieldingBifReady {  }) => {
                InterpErrorOwnerFlight::ResidentYieldingBifReady
            }
            (InterpError::OperandMaterializationRequested { request }, InterpErrorOwnerForwardStorage::OperandMaterializationRequested {  }) => {
                InterpErrorOwnerFlight::OperandMaterializationRequested { request }
            }
            (InterpError::OperandMaterializationFailed(f0), InterpErrorOwnerForwardStorage::OperandMaterializationFailed {  }) => {
                InterpErrorOwnerFlight::OperandMaterializationFailed(f0)
            }
            (InterpError::ListDeconstructionRequested { request }, InterpErrorOwnerForwardStorage::ListDeconstructionRequested {  }) => {
                InterpErrorOwnerFlight::ListDeconstructionRequested { request }
            }
            (InterpError::ListDeconstructionFailed(f0), InterpErrorOwnerForwardStorage::ListDeconstructionFailed {  }) => {
                InterpErrorOwnerFlight::ListDeconstructionFailed(f0)
            }
            (InterpError::TupleElementProjectionRequested { request }, InterpErrorOwnerForwardStorage::TupleElementProjectionRequested {  }) => {
                InterpErrorOwnerFlight::TupleElementProjectionRequested { request }
            }
            (InterpError::TupleElementProjectionFailed(f0), InterpErrorOwnerForwardStorage::TupleElementProjectionFailed {  }) => {
                InterpErrorOwnerFlight::TupleElementProjectionFailed(f0)
            }
            (InterpError::UpdateRecordMaterializationRequested { request }, InterpErrorOwnerForwardStorage::UpdateRecordMaterializationRequested {  }) => {
                InterpErrorOwnerFlight::UpdateRecordMaterializationRequested { request }
            }
            (InterpError::UpdateRecordMaterializationFailed(f0), InterpErrorOwnerForwardStorage::UpdateRecordMaterializationFailed {  }) => {
                InterpErrorOwnerFlight::UpdateRecordMaterializationFailed(f0)
            }
            (InterpError::PersistentTermSettlementRequested { request }, InterpErrorOwnerForwardStorage::PersistentTermSettlementRequested {  }) => {
                InterpErrorOwnerFlight::PersistentTermSettlementRequested { request }
            }
            (InterpError::PersistentTermSettlementFailed(f0), InterpErrorOwnerForwardStorage::PersistentTermSettlementFailed {  }) => {
                InterpErrorOwnerFlight::PersistentTermSettlementFailed(f0)
            }
            (InterpError::EtsSettlementRequested { request }, InterpErrorOwnerForwardStorage::EtsSettlementRequested {  }) => {
                InterpErrorOwnerFlight::EtsSettlementRequested { request }
            }
            (InterpError::EtsSettlementFailed(f0), InterpErrorOwnerForwardStorage::EtsSettlementFailed {  }) => {
                InterpErrorOwnerFlight::EtsSettlementFailed(f0)
            }
            (InterpError::ResidentReceiveRemovalRequested { request }, InterpErrorOwnerForwardStorage::ResidentReceiveRemovalRequested {  }) => {
                InterpErrorOwnerFlight::ResidentReceiveRemovalRequested { request }
            }
            (InterpError::ResidentReceiveService { resume_ip, allocation_retry }, InterpErrorOwnerForwardStorage::ResidentReceiveService {  }) => {
                InterpErrorOwnerFlight::ResidentReceiveService { resume_ip, allocation_retry }
            }
            (InterpError::ResidentReceiveFailed(f0), InterpErrorOwnerForwardStorage::ResidentReceiveFailed {  }) => {
                InterpErrorOwnerFlight::ResidentReceiveFailed(f0)
            }
            (InterpError::SelectValMaterializationRequested { request }, InterpErrorOwnerForwardStorage::SelectValMaterializationRequested {  }) => {
                InterpErrorOwnerFlight::SelectValMaterializationRequested { request }
            }
            (InterpError::SelectValMaterializationFailed(f0), InterpErrorOwnerForwardStorage::SelectValMaterializationFailed {  }) => {
                InterpErrorOwnerFlight::SelectValMaterializationFailed(f0)
            }
            (InterpError::PutRecordMaterializationRequested { request }, InterpErrorOwnerForwardStorage::PutRecordMaterializationRequested {  }) => {
                InterpErrorOwnerFlight::PutRecordMaterializationRequested { request }
            }
            (InterpError::PutRecordMaterializationFailed(f0), InterpErrorOwnerForwardStorage::PutRecordMaterializationFailed {  }) => {
                InterpErrorOwnerFlight::PutRecordMaterializationFailed(f0)
            }
            (InterpError::ModuleInfoMaterializationRequested { request }, InterpErrorOwnerForwardStorage::ModuleInfoMaterializationRequested {  }) => {
                InterpErrorOwnerFlight::ModuleInfoMaterializationRequested { request }
            }
            (InterpError::ModuleInfoMaterializationFailed(f0), InterpErrorOwnerForwardStorage::ModuleInfoMaterializationFailed {  }) => {
                InterpErrorOwnerFlight::ModuleInfoMaterializationFailed(f0)
            }
            (InterpError::ResidentExceptionMaterializationRequested { request }, InterpErrorOwnerForwardStorage::ResidentExceptionMaterializationRequested { request: request_storage }) => {
                InterpErrorOwnerFlight::ResidentExceptionMaterializationRequested { request: <ResidentExceptionMaterializationRequest as crate::resident_owner_transfer::Custody>::withdraw(request, request_storage) }
            }
            (InterpError::ResidentExceptionMaterializationFailed(f0), InterpErrorOwnerForwardStorage::ResidentExceptionMaterializationFailed {  }) => {
                InterpErrorOwnerFlight::ResidentExceptionMaterializationFailed(f0)
            }
            (InterpError::ResidentExceptionUnwindRequested { request }, InterpErrorOwnerForwardStorage::ResidentExceptionUnwindRequested { request: request_storage }) => {
                InterpErrorOwnerFlight::ResidentExceptionUnwindRequested { request: <ResidentExceptionUnwindRequest as crate::resident_owner_transfer::Custody>::withdraw(request, request_storage) }
            }
            (InterpError::ResidentExceptionUnwindFailed(f0), InterpErrorOwnerForwardStorage::ResidentExceptionUnwindFailed {  }) => {
                InterpErrorOwnerFlight::ResidentExceptionUnwindFailed(f0)
            }
            (InterpError::ResidentExceptionUncaughtReady { terminal }, InterpErrorOwnerForwardStorage::ResidentExceptionUncaughtReady {  }) => {
                InterpErrorOwnerFlight::ResidentExceptionUncaughtReady { terminal }
            }
            (InterpError::ResidentExceptionReady, InterpErrorOwnerForwardStorage::ResidentExceptionReady {  }) => {
                InterpErrorOwnerFlight::ResidentExceptionReady
            }
            (
                InterpError::StatelessBifDispatchRequested { request },
                InterpErrorOwnerForwardStorage::StatelessBifDispatchRequested {
                    request: request_storage,
                },
            ) => InterpErrorOwnerFlight::StatelessBifDispatchRequested {
                request: <ResidentStatelessBifRequest as crate::resident_owner_transfer::Custody>::withdraw(
                    request,
                    request_storage,
                ),
            },
            (InterpError::PutListConstructionRequested { request }, InterpErrorOwnerForwardStorage::PutListConstructionRequested {  }) => {
                InterpErrorOwnerFlight::PutListConstructionRequested { request }
            }
            (InterpError::PutTupleConstructionRequested { request }, InterpErrorOwnerForwardStorage::PutTupleConstructionRequested {  }) => {
                InterpErrorOwnerFlight::PutTupleConstructionRequested { request }
            }
            (InterpError::BinaryMatchConstructionRequested { request }, InterpErrorOwnerForwardStorage::BinaryMatchConstructionRequested {  }) => {
                InterpErrorOwnerFlight::BinaryMatchConstructionRequested { request }
            }
            (InterpError::ProcessBifSettlementReady, InterpErrorOwnerForwardStorage::ProcessBifSettlementReady {}) => {
                InterpErrorOwnerFlight::ProcessBifSettlementReady {}
            }
            (
                InterpError::StatelessBifSettlementReady { request, invocation },
                InterpErrorOwnerForwardStorage::StatelessBifSettlementReady {
                    invocation: invocation_storage,
                },
            ) => InterpErrorOwnerFlight::StatelessBifSettlementReady {
                request,
                invocation: <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::withdraw(
                    invocation,
                    invocation_storage,
                ),
            },
            (InterpError::ProcessBifPrepublicationFailed { failure }, InterpErrorOwnerForwardStorage::ProcessBifPrepublicationFailed {  }) => {
                InterpErrorOwnerFlight::ProcessBifPrepublicationFailed { failure }
            }
            (InterpError::ProcessBifNotHandled, InterpErrorOwnerForwardStorage::ProcessBifNotHandled {  }) => {
                InterpErrorOwnerFlight::ProcessBifNotHandled
            }
            (InterpError::ResidentPortSettlementRequested { request }, InterpErrorOwnerForwardStorage::ResidentPortSettlementRequested { request: request_storage }) => {
                InterpErrorOwnerFlight::ResidentPortSettlementRequested { request: <ResidentPortSettlementRequest as crate::resident_owner_transfer::Custody>::withdraw(request, request_storage) }
            }
            (InterpError::ResidentPortPrepublicationFailed { failure }, InterpErrorOwnerForwardStorage::ResidentPortPrepublicationFailed {  }) => {
                InterpErrorOwnerFlight::ResidentPortPrepublicationFailed { failure }
            }
            (InterpError::StatelessBifDispatchFailed(f0), InterpErrorOwnerForwardStorage::StatelessBifDispatchFailed {  }) => {
                InterpErrorOwnerFlight::StatelessBifDispatchFailed(f0)
            }
            (InterpError::ResidentIntrospectAdmissionFailed, InterpErrorOwnerForwardStorage::ResidentIntrospectAdmissionFailed {  }) => {
                InterpErrorOwnerFlight::ResidentIntrospectAdmissionFailed
            }
            (InterpError::ResidentInternalSystemTaskAdmissionFailed, InterpErrorOwnerForwardStorage::ResidentInternalSystemTaskAdmissionFailed {  }) => {
                InterpErrorOwnerFlight::ResidentInternalSystemTaskAdmissionFailed
            }
            (InterpError::ResidentInternalSystemTaskServiceBoundary, InterpErrorOwnerForwardStorage::ResidentInternalSystemTaskServiceBoundary {  }) => {
                InterpErrorOwnerFlight::ResidentInternalSystemTaskServiceBoundary
            }
            (InterpError::ResidentIntrospectServiceBoundary, InterpErrorOwnerForwardStorage::ResidentIntrospectServiceBoundary {  }) => {
                InterpErrorOwnerFlight::ResidentIntrospectServiceBoundary
            }
            (InterpError::ResidentSignalServiceBoundary, InterpErrorOwnerForwardStorage::ResidentSignalServiceBoundary {  }) => {
                InterpErrorOwnerFlight::ResidentSignalServiceBoundary
            }
            (InterpError::WaitingForTimeout { resume_ip, timeout_ip, timeout_ms }, InterpErrorOwnerForwardStorage::WaitingForTimeout {  }) => {
                InterpErrorOwnerFlight::WaitingForTimeout { resume_ip, timeout_ip, timeout_ms }
            }
            (InterpError::Trapped { resume_ip, future }, InterpErrorOwnerForwardStorage::Trapped {  }) => {
                InterpErrorOwnerFlight::Trapped { resume_ip, future }
            }
            (InterpError::CallablePurgePending { resume_ip }, InterpErrorOwnerForwardStorage::CallablePurgePending {  }) => {
                InterpErrorOwnerFlight::CallablePurgePending { resume_ip }
            }
            (InterpError::ModuleActivationPending { resume_ip }, InterpErrorOwnerForwardStorage::ModuleActivationPending {  }) => {
                InterpErrorOwnerFlight::ModuleActivationPending { resume_ip }
            }
            (InterpError::ModuleActivationRetryInstallFailed, InterpErrorOwnerForwardStorage::ModuleActivationRetryInstallFailed {  }) => {
                InterpErrorOwnerFlight::ModuleActivationRetryInstallFailed
            }
            (InterpError::Hibernate { continuation }, InterpErrorOwnerForwardStorage::Hibernate {  }) => {
                InterpErrorOwnerFlight::Hibernate { continuation }
            }
            (InterpError::ModuleNotLoaded { module, resume_ip }, InterpErrorOwnerForwardStorage::ModuleNotLoaded {  }) => {
                InterpErrorOwnerFlight::ModuleNotLoaded { module, resume_ip }
            }
            (InterpError::HaltCalled, InterpErrorOwnerForwardStorage::HaltCalled {  }) => {
                InterpErrorOwnerFlight::HaltCalled
            }
            (InterpError::OwnedExit { reason }, InterpErrorOwnerForwardStorage::OwnedExit {  }) => {
                InterpErrorOwnerFlight::OwnedExit { reason }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (InterpErrorOwnerFlight::NativeLocalCallEntryRequested(request), InterpErrorOwnerInverseStorage::NativeLocalCallEntryRequested {}) => InterpError::NativeLocalCallEntryRequested(request),
            #[cfg(feature = "scoped-transaction-jit")]
            (InterpErrorOwnerFlight::NativeTransactionEntryRequested(request), InterpErrorOwnerInverseStorage::NativeTransactionEntryRequested {}) => InterpError::NativeTransactionEntryRequested(request),
            (InterpErrorOwnerFlight::InstructionPointerOutOfRange { ip, module }, InterpErrorOwnerInverseStorage::InstructionPointerOutOfRange {  }) => {
                InterpError::InstructionPointerOutOfRange { ip, module }
            }
            (InterpErrorOwnerFlight::UnsupportedInstruction { opcode, name }, InterpErrorOwnerInverseStorage::UnsupportedInstruction {  }) => {
                InterpError::UnsupportedInstruction { opcode, name }
            }
            (InterpErrorOwnerFlight::ForeignActivatedOperand, InterpErrorOwnerInverseStorage::ForeignActivatedOperand {  }) => {
                InterpError::ForeignActivatedOperand
            }
            (InterpErrorOwnerFlight::MissingLexicalTermLender, InterpErrorOwnerInverseStorage::MissingLexicalTermLender {  }) => {
                InterpError::MissingLexicalTermLender
            }
            (InterpErrorOwnerFlight::LexicalSemanticWorkspaceRequested { resume_ip }, InterpErrorOwnerInverseStorage::LexicalSemanticWorkspaceRequested {  }) => {
                InterpError::LexicalSemanticWorkspaceRequested { resume_ip }
            }
            (InterpErrorOwnerFlight::MalformedLexicalOperand, InterpErrorOwnerInverseStorage::MalformedLexicalOperand {  }) => {
                InterpError::MalformedLexicalOperand
            }
            (InterpErrorOwnerFlight::LexicalSemanticService { resume_ip, allocation_retry }, InterpErrorOwnerInverseStorage::LexicalSemanticService {  }) => {
                InterpError::LexicalSemanticService { resume_ip, allocation_retry }
            }
            (InterpErrorOwnerFlight::LexicalSemanticRootRequested { resume_ip, admission }, InterpErrorOwnerInverseStorage::LexicalSemanticRootRequested {  }) => {
                InterpError::LexicalSemanticRootRequested { resume_ip, admission }
            }
            (InterpErrorOwnerFlight::LexicalSemanticFailure(f0), InterpErrorOwnerInverseStorage::LexicalSemanticFailure {  }) => {
                InterpError::LexicalSemanticFailure(f0)
            }
            (InterpErrorOwnerFlight::GetMapElementsSettlementRequested { request }, InterpErrorOwnerInverseStorage::GetMapElementsSettlementRequested {  }) => {
                InterpError::GetMapElementsSettlementRequested { request }
            }
            (InterpErrorOwnerFlight::GetMapElementsSettlementFailed(f0), InterpErrorOwnerInverseStorage::GetMapElementsSettlementFailed {  }) => {
                InterpError::GetMapElementsSettlementFailed(f0)
            }
            (InterpErrorOwnerFlight::MapUpdateSettlementRequested { request }, InterpErrorOwnerInverseStorage::MapUpdateSettlementRequested { request: request_storage }) => {
                InterpError::MapUpdateSettlementRequested { request: <MapUpdateSettlementRequest as crate::resident_owner_transfer::Custody>::restore(request, request_storage) }
            }
            (InterpErrorOwnerFlight::MapUpdateSettlementFailed(f0), InterpErrorOwnerInverseStorage::MapUpdateSettlementFailed {  }) => {
                InterpError::MapUpdateSettlementFailed(f0)
            }
            (InterpErrorOwnerFlight::ResidentNifInitSettlementRequested { request }, InterpErrorOwnerInverseStorage::ResidentNifInitSettlementRequested {  }) => {
                InterpError::ResidentNifInitSettlementRequested { request }
            }
            (InterpErrorOwnerFlight::ResidentNifInitSettlementFailed(f0), InterpErrorOwnerInverseStorage::ResidentNifInitSettlementFailed {  }) => {
                InterpError::ResidentNifInitSettlementFailed(f0)
            }
            (InterpErrorOwnerFlight::WritableConstructionSettlementRequested { request }, InterpErrorOwnerInverseStorage::WritableConstructionSettlementRequested { request: request_storage }) => {
                InterpError::WritableConstructionSettlementRequested { request: <WritableConstructionSettlementRequest as crate::resident_owner_transfer::Custody>::restore(request, request_storage) }
            }
            (InterpErrorOwnerFlight::WritableConstructionSettlementFailed(f0), InterpErrorOwnerInverseStorage::WritableConstructionSettlementFailed {  }) => {
                InterpError::WritableConstructionSettlementFailed(f0)
            }
            (InterpErrorOwnerFlight::WritableInitializationRequested { request }, InterpErrorOwnerInverseStorage::WritableInitializationRequested { request: request_storage }) => {
                InterpError::WritableInitializationRequested { request: <WritableInitializationRequest as crate::resident_owner_transfer::Custody>::restore(request, request_storage) }
            }
            (InterpErrorOwnerFlight::WritableInitializationFailed(f0), InterpErrorOwnerInverseStorage::WritableInitializationFailed {  }) => {
                InterpError::WritableInitializationFailed(f0)
            }
            (InterpErrorOwnerFlight::SelectedTracePatternSourceRequested { request }, InterpErrorOwnerInverseStorage::SelectedTracePatternSourceRequested {  }) => {
                InterpError::SelectedTracePatternSourceRequested { request }
            }
            (InterpErrorOwnerFlight::SelectedCallTraceEmissionRequested { request }, InterpErrorOwnerInverseStorage::SelectedCallTraceEmissionRequested {  }) => {
                InterpError::SelectedCallTraceEmissionRequested { request }
            }
            (InterpErrorOwnerFlight::SelectedSendRequested { request }, InterpErrorOwnerInverseStorage::SelectedSendRequested {  }) => {
                InterpError::SelectedSendRequested { request }
            }
            (InterpErrorOwnerFlight::SelectedSendOptionsPending { resume_ip }, InterpErrorOwnerInverseStorage::SelectedSendOptionsPending {  }) => {
                InterpError::SelectedSendOptionsPending { resume_ip }
            }
            (InterpErrorOwnerFlight::RuntimeDebuggerSendRequested { request }, InterpErrorOwnerInverseStorage::RuntimeDebuggerSendRequested {  }) => {
                InterpError::RuntimeDebuggerSendRequested { request }
            }
            (InterpErrorOwnerFlight::SelectedInetControlRequested { request }, InterpErrorOwnerInverseStorage::SelectedInetControlRequested {  }) => {
                InterpError::SelectedInetControlRequested { request }
            }
            (InterpErrorOwnerFlight::SelectedTraceSemanticService { resume_ip, allocation_retry }, InterpErrorOwnerInverseStorage::SelectedTraceSemanticService {  }) => {
                InterpError::SelectedTraceSemanticService { resume_ip, allocation_retry }
            }
            (InterpErrorOwnerFlight::SelectedTracePatternSourceFailed(f0), InterpErrorOwnerInverseStorage::SelectedTracePatternSourceFailed {  }) => {
                InterpError::SelectedTracePatternSourceFailed(f0)
            }
            (InterpErrorOwnerFlight::SelectedMatchSpecSourceFailed(f0), InterpErrorOwnerInverseStorage::SelectedMatchSpecSourceFailed {  }) => {
                InterpError::SelectedMatchSpecSourceFailed(f0)
            }
            (InterpErrorOwnerFlight::SelectedCallTraceEmissionFailed(f0), InterpErrorOwnerInverseStorage::SelectedCallTraceEmissionFailed {  }) => {
                InterpError::SelectedCallTraceEmissionFailed(f0)
            }
            (InterpErrorOwnerFlight::SelectedSendFailed(f0), InterpErrorOwnerInverseStorage::SelectedSendFailed {  }) => {
                InterpError::SelectedSendFailed(f0)
            }
            (InterpErrorOwnerFlight::InlineApplyContinuationRequired, InterpErrorOwnerInverseStorage::InlineApplyContinuationRequired {  }) => {
                InterpError::InlineApplyContinuationRequired
            }
            (InterpErrorOwnerFlight::InvalidLabel(f0), InterpErrorOwnerInverseStorage::InvalidLabel {  }) => {
                InterpError::InvalidLabel(f0)
            }
            (InterpErrorOwnerFlight::GuardFailedNoBranch, InterpErrorOwnerInverseStorage::GuardFailedNoBranch {  }) => {
                InterpError::GuardFailedNoBranch
            }
            (InterpErrorOwnerFlight::OwnedUncaughtException(f0), InterpErrorOwnerInverseStorage::OwnedUncaughtException {  }) => {
                InterpError::OwnedUncaughtException(f0)
            }
            (InterpErrorOwnerFlight::RegisterOutOfBounds { reg }, InterpErrorOwnerInverseStorage::RegisterOutOfBounds {  }) => {
                InterpError::RegisterOutOfBounds { reg }
            }
            (InterpErrorOwnerFlight::FunctionNotFound { name, arity }, InterpErrorOwnerInverseStorage::FunctionNotFound {  }) => {
                InterpError::FunctionNotFound { name, arity }
            }
            (InterpErrorOwnerFlight::WaitingForMessage { resume_ip }, InterpErrorOwnerInverseStorage::WaitingForMessage {  }) => {
                InterpError::WaitingForMessage { resume_ip }
            }
            (InterpErrorOwnerFlight::Yielded { resume_ip }, InterpErrorOwnerInverseStorage::Yielded {  }) => {
                InterpError::Yielded { resume_ip }
            }
            (InterpErrorOwnerFlight::InstructionService { resume_ip }, InterpErrorOwnerInverseStorage::InstructionService {  }) => {
                InterpError::InstructionService { resume_ip }
            }
            (InterpErrorOwnerFlight::ResidentSourceRetirementRequired { resume_ip }, InterpErrorOwnerInverseStorage::ResidentSourceRetirementRequired {  }) => {
                InterpError::ResidentSourceRetirementRequired { resume_ip }
            }
            (InterpErrorOwnerFlight::ResidentYieldingBifReady, InterpErrorOwnerInverseStorage::ResidentYieldingBifReady {  }) => {
                InterpError::ResidentYieldingBifReady
            }
            (InterpErrorOwnerFlight::OperandMaterializationRequested { request }, InterpErrorOwnerInverseStorage::OperandMaterializationRequested {  }) => {
                InterpError::OperandMaterializationRequested { request }
            }
            (InterpErrorOwnerFlight::OperandMaterializationFailed(f0), InterpErrorOwnerInverseStorage::OperandMaterializationFailed {  }) => {
                InterpError::OperandMaterializationFailed(f0)
            }
            (InterpErrorOwnerFlight::ListDeconstructionRequested { request }, InterpErrorOwnerInverseStorage::ListDeconstructionRequested {  }) => {
                InterpError::ListDeconstructionRequested { request }
            }
            (InterpErrorOwnerFlight::ListDeconstructionFailed(f0), InterpErrorOwnerInverseStorage::ListDeconstructionFailed {  }) => {
                InterpError::ListDeconstructionFailed(f0)
            }
            (InterpErrorOwnerFlight::TupleElementProjectionRequested { request }, InterpErrorOwnerInverseStorage::TupleElementProjectionRequested {  }) => {
                InterpError::TupleElementProjectionRequested { request }
            }
            (InterpErrorOwnerFlight::TupleElementProjectionFailed(f0), InterpErrorOwnerInverseStorage::TupleElementProjectionFailed {  }) => {
                InterpError::TupleElementProjectionFailed(f0)
            }
            (InterpErrorOwnerFlight::UpdateRecordMaterializationRequested { request }, InterpErrorOwnerInverseStorage::UpdateRecordMaterializationRequested {  }) => {
                InterpError::UpdateRecordMaterializationRequested { request }
            }
            (InterpErrorOwnerFlight::UpdateRecordMaterializationFailed(f0), InterpErrorOwnerInverseStorage::UpdateRecordMaterializationFailed {  }) => {
                InterpError::UpdateRecordMaterializationFailed(f0)
            }
            (InterpErrorOwnerFlight::PersistentTermSettlementRequested { request }, InterpErrorOwnerInverseStorage::PersistentTermSettlementRequested {  }) => {
                InterpError::PersistentTermSettlementRequested { request }
            }
            (InterpErrorOwnerFlight::PersistentTermSettlementFailed(f0), InterpErrorOwnerInverseStorage::PersistentTermSettlementFailed {  }) => {
                InterpError::PersistentTermSettlementFailed(f0)
            }
            (InterpErrorOwnerFlight::EtsSettlementRequested { request }, InterpErrorOwnerInverseStorage::EtsSettlementRequested {  }) => {
                InterpError::EtsSettlementRequested { request }
            }
            (InterpErrorOwnerFlight::EtsSettlementFailed(f0), InterpErrorOwnerInverseStorage::EtsSettlementFailed {  }) => {
                InterpError::EtsSettlementFailed(f0)
            }
            (InterpErrorOwnerFlight::ResidentReceiveRemovalRequested { request }, InterpErrorOwnerInverseStorage::ResidentReceiveRemovalRequested {  }) => {
                InterpError::ResidentReceiveRemovalRequested { request }
            }
            (InterpErrorOwnerFlight::ResidentReceiveService { resume_ip, allocation_retry }, InterpErrorOwnerInverseStorage::ResidentReceiveService {  }) => {
                InterpError::ResidentReceiveService { resume_ip, allocation_retry }
            }
            (InterpErrorOwnerFlight::ResidentReceiveFailed(f0), InterpErrorOwnerInverseStorage::ResidentReceiveFailed {  }) => {
                InterpError::ResidentReceiveFailed(f0)
            }
            (InterpErrorOwnerFlight::SelectValMaterializationRequested { request }, InterpErrorOwnerInverseStorage::SelectValMaterializationRequested {  }) => {
                InterpError::SelectValMaterializationRequested { request }
            }
            (InterpErrorOwnerFlight::SelectValMaterializationFailed(f0), InterpErrorOwnerInverseStorage::SelectValMaterializationFailed {  }) => {
                InterpError::SelectValMaterializationFailed(f0)
            }
            (InterpErrorOwnerFlight::PutRecordMaterializationRequested { request }, InterpErrorOwnerInverseStorage::PutRecordMaterializationRequested {  }) => {
                InterpError::PutRecordMaterializationRequested { request }
            }
            (InterpErrorOwnerFlight::PutRecordMaterializationFailed(f0), InterpErrorOwnerInverseStorage::PutRecordMaterializationFailed {  }) => {
                InterpError::PutRecordMaterializationFailed(f0)
            }
            (InterpErrorOwnerFlight::ModuleInfoMaterializationRequested { request }, InterpErrorOwnerInverseStorage::ModuleInfoMaterializationRequested {  }) => {
                InterpError::ModuleInfoMaterializationRequested { request }
            }
            (InterpErrorOwnerFlight::ModuleInfoMaterializationFailed(f0), InterpErrorOwnerInverseStorage::ModuleInfoMaterializationFailed {  }) => {
                InterpError::ModuleInfoMaterializationFailed(f0)
            }
            (InterpErrorOwnerFlight::ResidentExceptionMaterializationRequested { request }, InterpErrorOwnerInverseStorage::ResidentExceptionMaterializationRequested { request: request_storage }) => {
                InterpError::ResidentExceptionMaterializationRequested { request: <ResidentExceptionMaterializationRequest as crate::resident_owner_transfer::Custody>::restore(request, request_storage) }
            }
            (InterpErrorOwnerFlight::ResidentExceptionMaterializationFailed(f0), InterpErrorOwnerInverseStorage::ResidentExceptionMaterializationFailed {  }) => {
                InterpError::ResidentExceptionMaterializationFailed(f0)
            }
            (InterpErrorOwnerFlight::ResidentExceptionUnwindRequested { request }, InterpErrorOwnerInverseStorage::ResidentExceptionUnwindRequested { request: request_storage }) => {
                InterpError::ResidentExceptionUnwindRequested { request: <ResidentExceptionUnwindRequest as crate::resident_owner_transfer::Custody>::restore(request, request_storage) }
            }
            (InterpErrorOwnerFlight::ResidentExceptionUnwindFailed(f0), InterpErrorOwnerInverseStorage::ResidentExceptionUnwindFailed {  }) => {
                InterpError::ResidentExceptionUnwindFailed(f0)
            }
            (InterpErrorOwnerFlight::ResidentExceptionUncaughtReady { terminal }, InterpErrorOwnerInverseStorage::ResidentExceptionUncaughtReady {  }) => {
                InterpError::ResidentExceptionUncaughtReady { terminal }
            }
            (InterpErrorOwnerFlight::ResidentExceptionReady, InterpErrorOwnerInverseStorage::ResidentExceptionReady {  }) => {
                InterpError::ResidentExceptionReady
            }
            (
                InterpErrorOwnerFlight::StatelessBifDispatchRequested { request },
                InterpErrorOwnerInverseStorage::StatelessBifDispatchRequested {
                    request: request_storage,
                },
            ) => InterpError::StatelessBifDispatchRequested {
                request: <ResidentStatelessBifRequest as crate::resident_owner_transfer::Custody>::restore(
                    request,
                    request_storage,
                ),
            },
            (InterpErrorOwnerFlight::PutListConstructionRequested { request }, InterpErrorOwnerInverseStorage::PutListConstructionRequested {  }) => {
                InterpError::PutListConstructionRequested { request }
            }
            (InterpErrorOwnerFlight::PutTupleConstructionRequested { request }, InterpErrorOwnerInverseStorage::PutTupleConstructionRequested {  }) => {
                InterpError::PutTupleConstructionRequested { request }
            }
            (InterpErrorOwnerFlight::BinaryMatchConstructionRequested { request }, InterpErrorOwnerInverseStorage::BinaryMatchConstructionRequested {  }) => {
                InterpError::BinaryMatchConstructionRequested { request }
            }
            (InterpErrorOwnerFlight::ProcessBifSettlementReady {}, InterpErrorOwnerInverseStorage::ProcessBifSettlementReady {}) => {
                InterpError::ProcessBifSettlementReady
            }
            (
                InterpErrorOwnerFlight::StatelessBifSettlementReady { request, invocation },
                InterpErrorOwnerInverseStorage::StatelessBifSettlementReady {
                    invocation: invocation_storage,
                },
            ) => InterpError::StatelessBifSettlementReady {
                request,
                invocation: <ResidentStatelessBifInvocation as crate::resident_owner_transfer::Custody>::restore(
                    invocation,
                    invocation_storage,
                ),
            },
            (InterpErrorOwnerFlight::ProcessBifPrepublicationFailed { failure }, InterpErrorOwnerInverseStorage::ProcessBifPrepublicationFailed {  }) => {
                InterpError::ProcessBifPrepublicationFailed { failure }
            }
            (InterpErrorOwnerFlight::ProcessBifNotHandled, InterpErrorOwnerInverseStorage::ProcessBifNotHandled {  }) => {
                InterpError::ProcessBifNotHandled
            }
            (InterpErrorOwnerFlight::ResidentPortSettlementRequested { request }, InterpErrorOwnerInverseStorage::ResidentPortSettlementRequested { request: request_storage }) => {
                InterpError::ResidentPortSettlementRequested { request: <ResidentPortSettlementRequest as crate::resident_owner_transfer::Custody>::restore(request, request_storage) }
            }
            (InterpErrorOwnerFlight::ResidentPortPrepublicationFailed { failure }, InterpErrorOwnerInverseStorage::ResidentPortPrepublicationFailed {  }) => {
                InterpError::ResidentPortPrepublicationFailed { failure }
            }
            (InterpErrorOwnerFlight::StatelessBifDispatchFailed(f0), InterpErrorOwnerInverseStorage::StatelessBifDispatchFailed {  }) => {
                InterpError::StatelessBifDispatchFailed(f0)
            }
            (InterpErrorOwnerFlight::ResidentIntrospectAdmissionFailed, InterpErrorOwnerInverseStorage::ResidentIntrospectAdmissionFailed {  }) => {
                InterpError::ResidentIntrospectAdmissionFailed
            }
            (InterpErrorOwnerFlight::ResidentInternalSystemTaskAdmissionFailed, InterpErrorOwnerInverseStorage::ResidentInternalSystemTaskAdmissionFailed {  }) => {
                InterpError::ResidentInternalSystemTaskAdmissionFailed
            }
            (InterpErrorOwnerFlight::ResidentInternalSystemTaskServiceBoundary, InterpErrorOwnerInverseStorage::ResidentInternalSystemTaskServiceBoundary {  }) => {
                InterpError::ResidentInternalSystemTaskServiceBoundary
            }
            (InterpErrorOwnerFlight::ResidentIntrospectServiceBoundary, InterpErrorOwnerInverseStorage::ResidentIntrospectServiceBoundary {  }) => {
                InterpError::ResidentIntrospectServiceBoundary
            }
            (InterpErrorOwnerFlight::ResidentSignalServiceBoundary, InterpErrorOwnerInverseStorage::ResidentSignalServiceBoundary {  }) => {
                InterpError::ResidentSignalServiceBoundary
            }
            (InterpErrorOwnerFlight::WaitingForTimeout { resume_ip, timeout_ip, timeout_ms }, InterpErrorOwnerInverseStorage::WaitingForTimeout {  }) => {
                InterpError::WaitingForTimeout { resume_ip, timeout_ip, timeout_ms }
            }
            (InterpErrorOwnerFlight::Trapped { resume_ip, future }, InterpErrorOwnerInverseStorage::Trapped {  }) => {
                InterpError::Trapped { resume_ip, future }
            }
            (InterpErrorOwnerFlight::CallablePurgePending { resume_ip }, InterpErrorOwnerInverseStorage::CallablePurgePending {  }) => {
                InterpError::CallablePurgePending { resume_ip }
            }
            (InterpErrorOwnerFlight::ModuleActivationPending { resume_ip }, InterpErrorOwnerInverseStorage::ModuleActivationPending {  }) => {
                InterpError::ModuleActivationPending { resume_ip }
            }
            (InterpErrorOwnerFlight::ModuleActivationRetryInstallFailed, InterpErrorOwnerInverseStorage::ModuleActivationRetryInstallFailed {  }) => {
                InterpError::ModuleActivationRetryInstallFailed
            }
            (InterpErrorOwnerFlight::Hibernate { continuation }, InterpErrorOwnerInverseStorage::Hibernate {  }) => {
                InterpError::Hibernate { continuation }
            }
            (InterpErrorOwnerFlight::ModuleNotLoaded { module, resume_ip }, InterpErrorOwnerInverseStorage::ModuleNotLoaded {  }) => {
                InterpError::ModuleNotLoaded { module, resume_ip }
            }
            (InterpErrorOwnerFlight::HaltCalled, InterpErrorOwnerInverseStorage::HaltCalled {  }) => {
                InterpError::HaltCalled
            }
            (InterpErrorOwnerFlight::OwnedExit { reason }, InterpErrorOwnerInverseStorage::OwnedExit {  }) => {
                InterpError::OwnedExit { reason }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "move-only original owner custody remains inline to preserve allocation-free withdrawal and restoration"
)]
pub(crate) enum ResidentStatelessBifInvocationOwnerFlight {
    NotHandled,
    Synchronous {
        terminal: crate::resident_owner_transfer::Flight<ResidentStatelessBifStagedTerminal>,
        retained_pins: crate::resident_owner_transfer::Flight<Vec<Option<RegionSetPinnedTerm>>>,
    },
    Trap(dreamvm_error::TrapFuture),
    Yielding(crate::resident_owner_transfer::Flight<dreamvm_error::YieldingBifStart>),
    MailboxAwait(dreamvm_error::MailboxAwaitStart),
    ExitBuild(dreamvm_bif_traits::NativeExitBuild),
}

pub(crate) enum ResidentStatelessBifInvocationOwnerForwardStorage {
    NotHandled {},
    Synchronous {
        terminal: crate::resident_owner_transfer::Forward<ResidentStatelessBifStagedTerminal>,
        retained_pins: crate::resident_owner_transfer::Forward<Vec<Option<RegionSetPinnedTerm>>>,
    },
    Trap {},
    Yielding {
        f0: crate::resident_owner_transfer::Forward<dreamvm_error::YieldingBifStart>,
    },
    MailboxAwait {},
    ExitBuild {},
}

pub(crate) enum ResidentStatelessBifInvocationOwnerInverseStorage {
    NotHandled {},
    Synchronous {
        terminal: crate::resident_owner_transfer::Inverse<ResidentStatelessBifStagedTerminal>,
        retained_pins: crate::resident_owner_transfer::Inverse<Vec<Option<RegionSetPinnedTerm>>>,
    },
    Trap {},
    Yielding {
        f0: crate::resident_owner_transfer::Inverse<dreamvm_error::YieldingBifStart>,
    },
    MailboxAwait {},
    ExitBuild {},
}

impl crate::resident_owner_transfer::Custody for ResidentStatelessBifInvocation {
    type Flight = ResidentStatelessBifInvocationOwnerFlight;

    type Forward = ResidentStatelessBifInvocationOwnerForwardStorage;

    type Inverse = ResidentStatelessBifInvocationOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentStatelessBifInvocation::NotHandled => Ok((
                ResidentStatelessBifInvocationOwnerForwardStorage::NotHandled {},
                ResidentStatelessBifInvocationOwnerInverseStorage::NotHandled {},
            )),
            ResidentStatelessBifInvocation::Synchronous {
                terminal,
                retained_pins,
                ..
            } => {
                let (terminal_forward, terminal_inverse) = <ResidentStatelessBifStagedTerminal as crate::resident_owner_transfer::Custody>::prepare(terminal, scope, lease)?;
                let (retained_pins_forward, retained_pins_inverse) = <Vec<
                    Option<RegionSetPinnedTerm>,
                > as crate::resident_owner_transfer::Custody>::prepare(
                    retained_pins,
                    scope,
                    lease,
                )?;
                Ok((
                    ResidentStatelessBifInvocationOwnerForwardStorage::Synchronous {
                        terminal: terminal_forward,
                        retained_pins: retained_pins_forward,
                    },
                    ResidentStatelessBifInvocationOwnerInverseStorage::Synchronous {
                        terminal: terminal_inverse,
                        retained_pins: retained_pins_inverse,
                    },
                ))
            }
            ResidentStatelessBifInvocation::Trap(_) => Ok((
                ResidentStatelessBifInvocationOwnerForwardStorage::Trap {},
                ResidentStatelessBifInvocationOwnerInverseStorage::Trap {},
            )),
            ResidentStatelessBifInvocation::Yielding(f0) => {
                let (f0_forward, f0_inverse) = <dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::prepare(f0, scope, lease)?;
                Ok((
                    ResidentStatelessBifInvocationOwnerForwardStorage::Yielding { f0: f0_forward },
                    ResidentStatelessBifInvocationOwnerInverseStorage::Yielding { f0: f0_inverse },
                ))
            }
            ResidentStatelessBifInvocation::MailboxAwait(_) => Ok((
                ResidentStatelessBifInvocationOwnerForwardStorage::MailboxAwait {},
                ResidentStatelessBifInvocationOwnerInverseStorage::MailboxAwait {},
            )),
            ResidentStatelessBifInvocation::ExitBuild(_) => Ok((
                ResidentStatelessBifInvocationOwnerForwardStorage::ExitBuild {},
                ResidentStatelessBifInvocationOwnerInverseStorage::ExitBuild {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentStatelessBifInvocationOwnerFlight::NotHandled => {
                Ok(ResidentStatelessBifInvocationOwnerInverseStorage::NotHandled {})
            }
            ResidentStatelessBifInvocationOwnerFlight::Synchronous {
                terminal,
                retained_pins,
                ..
            } => {
                let terminal_storage = <ResidentStatelessBifStagedTerminal as crate::resident_owner_transfer::Custody>::prepare_restore(terminal, scope, lease)?;
                let retained_pins_storage = <Vec<Option<RegionSetPinnedTerm>> as crate::resident_owner_transfer::Custody>::prepare_restore(retained_pins, scope, lease)?;
                Ok(
                    ResidentStatelessBifInvocationOwnerInverseStorage::Synchronous {
                        terminal: terminal_storage,
                        retained_pins: retained_pins_storage,
                    },
                )
            }
            ResidentStatelessBifInvocationOwnerFlight::Trap(_) => {
                Ok(ResidentStatelessBifInvocationOwnerInverseStorage::Trap {})
            }
            ResidentStatelessBifInvocationOwnerFlight::Yielding(f0) => {
                <dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(ResidentStatelessBifInvocationOwnerInverseStorage::Yielding { f0: () })
            }
            ResidentStatelessBifInvocationOwnerFlight::MailboxAwait(_) => {
                Ok(ResidentStatelessBifInvocationOwnerInverseStorage::MailboxAwait {})
            }
            ResidentStatelessBifInvocationOwnerFlight::ExitBuild(_) => {
                Ok(ResidentStatelessBifInvocationOwnerInverseStorage::ExitBuild {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentStatelessBifInvocationOwnerFlight::NotHandled => Ok(()),
            ResidentStatelessBifInvocationOwnerFlight::Synchronous {
                terminal,
                retained_pins,
                ..
            } => {
                <ResidentStatelessBifStagedTerminal as crate::resident_owner_transfer::Custody>::validate_restore(terminal, scope, lease)?;
                <Vec<Option<RegionSetPinnedTerm>> as crate::resident_owner_transfer::Custody>::validate_restore(retained_pins, scope, lease)?;
                Ok(())
            }
            ResidentStatelessBifInvocationOwnerFlight::Trap(_) => Ok(()),
            ResidentStatelessBifInvocationOwnerFlight::Yielding(f0) => {
                <dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentStatelessBifInvocationOwnerFlight::MailboxAwait(_) => Ok(()),
            ResidentStatelessBifInvocationOwnerFlight::ExitBuild(_) => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentStatelessBifInvocation::NotHandled, ResidentStatelessBifInvocationOwnerForwardStorage::NotHandled {  }) => {
                ResidentStatelessBifInvocationOwnerFlight::NotHandled
            }
            (ResidentStatelessBifInvocation::Synchronous { terminal, retained_pins }, ResidentStatelessBifInvocationOwnerForwardStorage::Synchronous { terminal: terminal_storage, retained_pins: retained_pins_storage }) => {
                ResidentStatelessBifInvocationOwnerFlight::Synchronous { terminal: <ResidentStatelessBifStagedTerminal as crate::resident_owner_transfer::Custody>::withdraw(terminal, terminal_storage), retained_pins: <Vec<Option<RegionSetPinnedTerm>> as crate::resident_owner_transfer::Custody>::withdraw(retained_pins, retained_pins_storage) }
            }
            (ResidentStatelessBifInvocation::Trap(f0), ResidentStatelessBifInvocationOwnerForwardStorage::Trap {  }) => {
                ResidentStatelessBifInvocationOwnerFlight::Trap(f0)
            }
            (ResidentStatelessBifInvocation::Yielding(f0), ResidentStatelessBifInvocationOwnerForwardStorage::Yielding { f0: f0_storage }) => {
                ResidentStatelessBifInvocationOwnerFlight::Yielding(<dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentStatelessBifInvocation::MailboxAwait(f0), ResidentStatelessBifInvocationOwnerForwardStorage::MailboxAwait {  }) => {
                ResidentStatelessBifInvocationOwnerFlight::MailboxAwait(f0)
            }
            (ResidentStatelessBifInvocation::ExitBuild(f0), ResidentStatelessBifInvocationOwnerForwardStorage::ExitBuild {  }) => {
                ResidentStatelessBifInvocationOwnerFlight::ExitBuild(f0)
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentStatelessBifInvocationOwnerFlight::NotHandled, ResidentStatelessBifInvocationOwnerInverseStorage::NotHandled {  }) => {
                ResidentStatelessBifInvocation::NotHandled
            }
            (ResidentStatelessBifInvocationOwnerFlight::Synchronous { terminal, retained_pins }, ResidentStatelessBifInvocationOwnerInverseStorage::Synchronous { terminal: terminal_storage, retained_pins: retained_pins_storage }) => {
                ResidentStatelessBifInvocation::Synchronous { terminal: <ResidentStatelessBifStagedTerminal as crate::resident_owner_transfer::Custody>::restore(terminal, terminal_storage), retained_pins: <Vec<Option<RegionSetPinnedTerm>> as crate::resident_owner_transfer::Custody>::restore(retained_pins, retained_pins_storage) }
            }
            (ResidentStatelessBifInvocationOwnerFlight::Trap(f0), ResidentStatelessBifInvocationOwnerInverseStorage::Trap {  }) => {
                ResidentStatelessBifInvocation::Trap(f0)
            }
            (ResidentStatelessBifInvocationOwnerFlight::Yielding(f0), ResidentStatelessBifInvocationOwnerInverseStorage::Yielding { f0: f0_storage }) => {
                ResidentStatelessBifInvocation::Yielding(<dreamvm_error::YieldingBifStart as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentStatelessBifInvocationOwnerFlight::MailboxAwait(f0), ResidentStatelessBifInvocationOwnerInverseStorage::MailboxAwait {  }) => {
                ResidentStatelessBifInvocation::MailboxAwait(f0)
            }
            (ResidentStatelessBifInvocationOwnerFlight::ExitBuild(f0), ResidentStatelessBifInvocationOwnerInverseStorage::ExitBuild {  }) => {
                ResidentStatelessBifInvocation::ExitBuild(f0)
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

pub(crate) enum ResidentStatelessBifStagedTerminalOwnerFlight {
    GuardFailed,
    ReturnArgument(usize),
    ReturnTerm(crate::resident_owner_transfer::Flight<RegionSetPinnedTerm>),
    ReturnAtom(erly_symbols::Atom),
    ReturnSmall(i64),
    ReturnCurrentPid,
    ReturnNil,
    ReturnBuild {
        arguments: ResidentBuildArgumentSelection,
        pins: Box<[usize]>,
        plan: crate::resident_owner_transfer::Flight<PreparedTermBuildPlan>,
    },
    ReturnEtfDecode {
        input: dreamvm_term::RegionSetBinaryInput,
        options: dreamvm_error::YieldingEtfDecodeOptions,
        has_options: bool,
    },
    ReturnPreparedBuild(
        crate::resident_owner_transfer::Flight<dreamvm_gc::PreparedProcessRegionTermTailBuild>,
    ),
    Exception {
        spec: ExceptionSpec,
        value: crate::resident_owner_transfer::Flight<Option<RegionSetPinnedTerm>>,
    },
    UserRaise {
        class: dreamvm_error::Class,
        reason_argument: usize,
        top_frame_args_argument: Option<usize>,
        error_info_pin: Option<usize>,
        has_arglist: bool,
    },
}

pub(crate) enum ResidentStatelessBifStagedTerminalOwnerForwardStorage {
    GuardFailed {},
    ReturnArgument {},
    ReturnTerm {
        f0: crate::resident_owner_transfer::Forward<RegionSetPinnedTerm>,
    },
    ReturnAtom {},
    ReturnSmall {},
    ReturnCurrentPid {},
    ReturnNil {},
    ReturnBuild {
        plan: crate::resident_owner_transfer::Forward<PreparedTermBuildPlan>,
    },
    ReturnEtfDecode {},
    ReturnPreparedBuild {
        pending:
            crate::resident_owner_transfer::Forward<dreamvm_gc::PreparedProcessRegionTermTailBuild>,
    },
    Exception {
        value: crate::resident_owner_transfer::Forward<Option<RegionSetPinnedTerm>>,
    },
    UserRaise {},
}

pub(crate) enum ResidentStatelessBifStagedTerminalOwnerInverseStorage {
    GuardFailed {},
    ReturnArgument {},
    ReturnTerm {
        f0: crate::resident_owner_transfer::Inverse<RegionSetPinnedTerm>,
    },
    ReturnAtom {},
    ReturnSmall {},
    ReturnCurrentPid {},
    ReturnNil {},
    ReturnBuild {
        plan: crate::resident_owner_transfer::Inverse<PreparedTermBuildPlan>,
    },
    ReturnEtfDecode {},
    ReturnPreparedBuild {
        pending:
            crate::resident_owner_transfer::Inverse<dreamvm_gc::PreparedProcessRegionTermTailBuild>,
    },
    Exception {
        value: crate::resident_owner_transfer::Inverse<Option<RegionSetPinnedTerm>>,
    },
    UserRaise {},
}

impl crate::resident_owner_transfer::Custody for ResidentStatelessBifStagedTerminal {
    type Flight = ResidentStatelessBifStagedTerminalOwnerFlight;

    type Forward = ResidentStatelessBifStagedTerminalOwnerForwardStorage;

    type Inverse = ResidentStatelessBifStagedTerminalOwnerInverseStorage;

    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentStatelessBifStagedTerminal::GuardFailed => Ok((
                ResidentStatelessBifStagedTerminalOwnerForwardStorage::GuardFailed {},
                ResidentStatelessBifStagedTerminalOwnerInverseStorage::GuardFailed {},
            )),
            ResidentStatelessBifStagedTerminal::ReturnArgument(_) => Ok((
                ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnArgument {},
                ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnArgument {},
            )),
            ResidentStatelessBifStagedTerminal::ReturnTerm(f0) => {
                let (f0_forward, f0_inverse) =
                    <RegionSetPinnedTerm as crate::resident_owner_transfer::Custody>::prepare(
                        f0, scope, lease,
                    )?;
                Ok((
                    ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnTerm {
                        f0: f0_forward,
                    },
                    ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnTerm {
                        f0: f0_inverse,
                    },
                ))
            }
            ResidentStatelessBifStagedTerminal::ReturnAtom(_) => Ok((
                ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnAtom {},
                ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnAtom {},
            )),
            ResidentStatelessBifStagedTerminal::ReturnSmall(_) => Ok((
                ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnSmall {},
                ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnSmall {},
            )),
            ResidentStatelessBifStagedTerminal::ReturnCurrentPid => Ok((
                ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnCurrentPid {},
                ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnCurrentPid {},
            )),
            ResidentStatelessBifStagedTerminal::ReturnNil => Ok((
                ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnNil {},
                ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnNil {},
            )),
            ResidentStatelessBifStagedTerminal::ReturnBuild { plan, .. } => {
                let (plan_forward, plan_inverse) =
                    <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::prepare(
                        plan, scope, lease,
                    )?;
                Ok((
                    ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnBuild {
                        plan: plan_forward,
                    },
                    ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnBuild {
                        plan: plan_inverse,
                    },
                ))
            }
            // Cursor preparation can retain original argument coordinates and
            // the writer is not a transfer-qualified owner. Settle it on this
            // active thread before admitting resident movement.
            ResidentStatelessBifStagedTerminal::ReturnYoungCursor(_) => {
                Err(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::ThreadBound)
            }
            ResidentStatelessBifStagedTerminal::ReturnEtfDecode { .. } => Ok((
                ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnEtfDecode {},
                ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnEtfDecode {},
            )),
            ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(pending) => {
                let (forward, inverse) = <dreamvm_gc::PreparedProcessRegionTermTailBuild as crate::resident_owner_transfer::Custody>::prepare(pending, scope, lease)?;
                Ok((
                    ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnPreparedBuild {
                        pending: forward,
                    },
                    ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnPreparedBuild {
                        pending: inverse,
                    },
                ))
            }
            ResidentStatelessBifStagedTerminal::Exception { value, .. } => {
                let (value_forward, value_inverse) = <Option<RegionSetPinnedTerm> as crate::resident_owner_transfer::Custody>::prepare(value, scope, lease)?;
                Ok((
                    ResidentStatelessBifStagedTerminalOwnerForwardStorage::Exception {
                        value: value_forward,
                    },
                    ResidentStatelessBifStagedTerminalOwnerInverseStorage::Exception {
                        value: value_inverse,
                    },
                ))
            }
            ResidentStatelessBifStagedTerminal::UserRaise { .. } => Ok((
                ResidentStatelessBifStagedTerminalOwnerForwardStorage::UserRaise {},
                ResidentStatelessBifStagedTerminalOwnerInverseStorage::UserRaise {},
            )),
        }
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentStatelessBifStagedTerminalOwnerFlight::GuardFailed => {
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::GuardFailed {})
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnArgument(_) => {
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnArgument {})
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnTerm(f0) => {
                let f0_storage = <RegionSetPinnedTerm as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(
                    ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnTerm {
                        f0: f0_storage,
                    },
                )
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnAtom(_) => {
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnAtom {})
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnSmall(_) => {
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnSmall {})
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnCurrentPid => {
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnCurrentPid {})
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnNil => {
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnNil {})
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnBuild { plan, .. } => {
                <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnBuild { plan: () })
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnEtfDecode { .. } => {
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnEtfDecode {})
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnPreparedBuild(pending) => {
                <dreamvm_gc::PreparedProcessRegionTermTailBuild as crate::resident_owner_transfer::Custody>::prepare_restore(pending, scope, lease)?;
                Ok(
                    ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnPreparedBuild {
                        pending: (),
                    },
                )
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::Exception { value, .. } => {
                let value_storage = <Option<RegionSetPinnedTerm> as crate::resident_owner_transfer::Custody>::prepare_restore(value, scope, lease)?;
                Ok(
                    ResidentStatelessBifStagedTerminalOwnerInverseStorage::Exception {
                        value: value_storage,
                    },
                )
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::UserRaise { .. } => {
                Ok(ResidentStatelessBifStagedTerminalOwnerInverseStorage::UserRaise {})
            }
        }
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentStatelessBifStagedTerminalOwnerFlight::GuardFailed => Ok(()),
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnArgument(_) => Ok(()),
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnTerm(f0) => {
                <RegionSetPinnedTerm as crate::resident_owner_transfer::Custody>::validate_restore(
                    f0, scope, lease,
                )?;
                Ok(())
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnAtom(_) => Ok(()),
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnSmall(_) => Ok(()),
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnCurrentPid => Ok(()),
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnNil => Ok(()),
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnBuild { plan, .. } => {
                <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnEtfDecode { .. } => Ok(()),
            ResidentStatelessBifStagedTerminalOwnerFlight::ReturnPreparedBuild(pending) =>
                <dreamvm_gc::PreparedProcessRegionTermTailBuild as crate::resident_owner_transfer::Custody>::validate_restore(pending, scope, lease),
            ResidentStatelessBifStagedTerminalOwnerFlight::Exception { value, .. } => {
                <Option<RegionSetPinnedTerm> as crate::resident_owner_transfer::Custody>::validate_restore(value, scope, lease)?;
                Ok(())
            }
            ResidentStatelessBifStagedTerminalOwnerFlight::UserRaise { .. } => Ok(()),
        }
    }

    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (ResidentStatelessBifStagedTerminal::GuardFailed, ResidentStatelessBifStagedTerminalOwnerForwardStorage::GuardFailed {  }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::GuardFailed
            }
            (ResidentStatelessBifStagedTerminal::ReturnArgument(f0), ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnArgument {  }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnArgument(f0)
            }
            (ResidentStatelessBifStagedTerminal::ReturnTerm(f0), ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnTerm { f0: f0_storage }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnTerm(<RegionSetPinnedTerm as crate::resident_owner_transfer::Custody>::withdraw(f0, f0_storage))
            }
            (ResidentStatelessBifStagedTerminal::ReturnAtom(f0), ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnAtom {  }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnAtom(f0)
            }
            (ResidentStatelessBifStagedTerminal::ReturnSmall(f0), ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnSmall {  }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnSmall(f0)
            }
            (ResidentStatelessBifStagedTerminal::ReturnCurrentPid, ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnCurrentPid {  }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnCurrentPid
            }
            (ResidentStatelessBifStagedTerminal::ReturnNil, ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnNil {  }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnNil
            }
            (ResidentStatelessBifStagedTerminal::ReturnBuild { arguments, pins, plan }, ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnBuild { plan: plan_storage }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnBuild { arguments, pins, plan: <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::withdraw(plan, plan_storage) }
            }
            (ResidentStatelessBifStagedTerminal::ReturnEtfDecode { input, options, has_options }, ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnEtfDecode {}) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnEtfDecode { input, options, has_options }
            }
            (ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(pending), ResidentStatelessBifStagedTerminalOwnerForwardStorage::ReturnPreparedBuild { pending: storage }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::ReturnPreparedBuild(<dreamvm_gc::PreparedProcessRegionTermTailBuild as crate::resident_owner_transfer::Custody>::withdraw(pending, storage))
            }
            (ResidentStatelessBifStagedTerminal::Exception { spec, value }, ResidentStatelessBifStagedTerminalOwnerForwardStorage::Exception { value: value_storage }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::Exception { spec, value: <Option<RegionSetPinnedTerm> as crate::resident_owner_transfer::Custody>::withdraw(value, value_storage) }
            }
            (ResidentStatelessBifStagedTerminal::UserRaise { class, reason_argument, top_frame_args_argument, error_info_pin, has_arglist }, ResidentStatelessBifStagedTerminalOwnerForwardStorage::UserRaise {  }) => {
                ResidentStatelessBifStagedTerminalOwnerFlight::UserRaise { class, reason_argument, top_frame_args_argument, error_info_pin, has_arglist }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentStatelessBifStagedTerminalOwnerFlight::GuardFailed, ResidentStatelessBifStagedTerminalOwnerInverseStorage::GuardFailed {  }) => {
                ResidentStatelessBifStagedTerminal::GuardFailed
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnArgument(f0), ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnArgument {  }) => {
                ResidentStatelessBifStagedTerminal::ReturnArgument(f0)
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnTerm(f0), ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnTerm { f0: f0_storage }) => {
                ResidentStatelessBifStagedTerminal::ReturnTerm(<RegionSetPinnedTerm as crate::resident_owner_transfer::Custody>::restore(f0, f0_storage))
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnAtom(f0), ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnAtom {  }) => {
                ResidentStatelessBifStagedTerminal::ReturnAtom(f0)
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnSmall(f0), ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnSmall {  }) => {
                ResidentStatelessBifStagedTerminal::ReturnSmall(f0)
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnCurrentPid, ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnCurrentPid {  }) => {
                ResidentStatelessBifStagedTerminal::ReturnCurrentPid
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnNil, ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnNil {  }) => {
                ResidentStatelessBifStagedTerminal::ReturnNil
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnBuild { arguments, pins, plan }, ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnBuild { plan: plan_storage }) => {
                ResidentStatelessBifStagedTerminal::ReturnBuild { arguments, pins, plan: <PreparedTermBuildPlan as crate::resident_owner_transfer::Custody>::restore(plan, plan_storage) }
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnEtfDecode { input, options, has_options }, ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnEtfDecode {}) => {
                ResidentStatelessBifStagedTerminal::ReturnEtfDecode { input, options, has_options }
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::ReturnPreparedBuild(pending), ResidentStatelessBifStagedTerminalOwnerInverseStorage::ReturnPreparedBuild { pending: storage }) => {
                ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(<dreamvm_gc::PreparedProcessRegionTermTailBuild as crate::resident_owner_transfer::Custody>::restore(pending, storage))
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::Exception { spec, value }, ResidentStatelessBifStagedTerminalOwnerInverseStorage::Exception { value: value_storage }) => {
                ResidentStatelessBifStagedTerminal::Exception { spec, value: <Option<RegionSetPinnedTerm> as crate::resident_owner_transfer::Custody>::restore(value, value_storage) }
            }
            (ResidentStatelessBifStagedTerminalOwnerFlight::UserRaise { class, reason_argument, top_frame_args_argument, error_info_pin, has_arglist }, ResidentStatelessBifStagedTerminalOwnerInverseStorage::UserRaise {  }) => {
                ResidentStatelessBifStagedTerminal::UserRaise { class, reason_argument, top_frame_args_argument, error_info_pin, has_arglist }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}

/// Inert custody of the original post-dispatch outcome.
/// This carrier exposes no roots or dispatch authority. Whole resident
/// admission and the original heap install remain required before restoration.
#[doc(hidden)]
pub struct InterpErrorTransfer {
    inner: crate::resident_owner_transfer::Flight<InterpError>,
}

/// Preadmitted empty forward storage for original outcome custody.
#[doc(hidden)]
pub struct InterpErrorForward {
    inner: crate::resident_owner_transfer::Forward<InterpError>,
}

/// Original empty inverse storage retained on the source worker until ACK.
#[doc(hidden)]
pub struct InterpErrorInverse {
    inner: crate::resident_owner_transfer::Inverse<InterpError>,
}

impl InterpError {
    /// Qualify every retained holder and admit both directions before withdrawal.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (InterpErrorForward, InterpErrorInverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        <Self as crate::resident_owner_transfer::Custody>::prepare(self, scope, lease).map(
            |(forward, inverse)| {
                (
                    InterpErrorForward { inner: forward },
                    InterpErrorInverse { inner: inverse },
                )
            },
        )
    }

    /// Consume the original owner with its preadmitted forward storage.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(self, storage: InterpErrorForward) -> InterpErrorTransfer {
        InterpErrorTransfer {
            inner: <Self as crate::resident_owner_transfer::Custody>::withdraw(self, storage.inner),
        }
    }
}

impl InterpErrorTransfer {
    /// Qualify all original holders and admit destination inverse storage.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<InterpErrorInverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <InterpError as crate::resident_owner_transfer::Custody>::prepare_restore(
            &self.inner,
            scope,
            lease,
        )
        .map(|inner| InterpErrorInverse { inner })
    }

    /// Revalidate source inverse restoration without allocating.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <InterpError as crate::resident_owner_transfer::Custody>::validate_restore(
            &self.inner,
            scope,
            lease,
        )
    }

    /// Rejoin original outcome ownership after complete holder qualification.
    /// The caller must consume this storage in the same uncollected heap install
    /// transaction that admitted or validated it, before BEAM execution resumes.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(self, storage: InterpErrorInverse) -> InterpError {
        <InterpError as crate::resident_owner_transfer::Custody>::restore(self.inner, storage.inner)
    }
}
