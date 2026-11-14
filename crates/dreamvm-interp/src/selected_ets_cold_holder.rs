//! Sole fallibly admitted storage for a selected ETS operation.
//!
//! Moving an owner between active and parked folds preserves its allocation
//! and every inventoried coordinate. Empty processes allocate no holder.

use super::{ResidentEtsFailure, ResidentEtsHolder};

#[derive(Default)]
pub(super) struct ResidentEtsOwner(Vec<ResidentEtsHolder>);

impl ResidentEtsOwner {
    pub(super) fn try_admit() -> Result<Self, ResidentEtsFailure> {
        let mut backing = Vec::new();
        backing
            .try_reserve_exact(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        Ok(Self(backing))
    }

    pub(super) fn install(&mut self, holder: ResidentEtsHolder) {
        assert!(self.0.is_empty() && self.0.capacity() >= 1);
        self.0.push(holder);
    }

    pub(super) fn is_some(&self) -> bool {
        !self.0.is_empty()
    }
    pub(super) fn is_none(&self) -> bool {
        self.0.is_empty()
    }
    pub(super) fn as_ref(&self) -> Option<&ResidentEtsHolder> {
        self.0.first()
    }
    pub(super) fn as_mut(&mut self) -> Option<&mut ResidentEtsHolder> {
        self.0.first_mut()
    }
    pub(super) fn iter(&self) -> std::slice::Iter<'_, ResidentEtsHolder> {
        self.0.iter()
    }
    pub(super) fn iter_mut(&mut self) -> std::slice::IterMut<'_, ResidentEtsHolder> {
        self.0.iter_mut()
    }
    pub(super) fn take(&mut self) -> Option<Self> {
        self.is_some().then(|| core::mem::take(self))
    }
}

impl core::ops::Deref for ResidentEtsOwner {
    type Target = ResidentEtsHolder;
    fn deref(&self) -> &Self::Target {
        self.as_ref()
            .expect("an occupied ETS owner retains its holder")
    }
}
impl core::ops::DerefMut for ResidentEtsOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut()
            .expect("an occupied ETS owner retains its holder")
    }
}

// Cancellation owns only immutable outputs projected before execution seats
// leave their original holder. No resolution or resume operation is exposed.
pub(super) struct CancellationSources {
    owner: super::ExecutionModuleDispatchBorrow,
    registry: std::sync::Arc<super::ResidentEtsRegistry>,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    batch: Option<super::selected_ets_insert::CancellationSources>,
    compile: Option<super::SelectedTraceMatchCompileWorkspace>,
    object_compile: Option<super::SelectedTraceMatchCompileWorkspace>,
    program: Option<std::sync::Arc<super::SelectedTraceMatchProgram>>,
    evaluation: Option<dreamvm_ets::SelectedEtsPatternMatchWorkspace>,
    candidate: Option<dreamvm_term::OwnedTerm>,
    retired: Option<dreamvm_term::OwnedTerm>,
    results: Vec<dreamvm_term::OwnedTerm>,
    counter: Option<super::ResidentEtsCounterSourceRetirement>,
    table: Option<std::sync::Arc<super::ResidentEtsTable>>,
    publication: Option<super::selected_ets_delete::Publication>,
    pagination: Option<super::ResidentEtsPagination>,
    stage: super::ResidentEtsStage,
}

impl CancellationSources {
    fn withdraw(holder: &mut ResidentEtsHolder) -> Self {
        let detach = holder
            .source_detach
            .take()
            .map(|(_, session)| session.into_cancellation());
        let batch = holder
            .insert_batch
            .take()
            .map(super::selected_ets_insert::Batch::into_cancellation);
        let counter =
            holder
                .counter
                .as_mut()
                .map(|counter| super::ResidentEtsCounterSourceRetirement {
                    match_compile: None,
                    match_program: None,
                    match_candidate: None,
                    match_retirement: None,
                    element_plan: counter.element_plan.take(),
                    stage: None,
                    input: counter.input.take(),
                    recipe: counter.recipe.take(),
                    plan: counter.plan.take(),
                    prepared_plan: counter.prepared_plan.take(),
                    decoded_values: counter
                        .operation_decode
                        .as_mut()
                        .map(|decode| core::mem::take(&mut decode.values)),
                    original_integers: Some(core::mem::take(&mut counter.original_integers)),
                });
        Self {
            owner: holder.owner.shared_dispatch_borrow(),
            registry: std::sync::Arc::clone(&holder.registry),
            detach,
            batch,
            compile: holder.match_compile.take(),
            object_compile: holder.match_object_compile.take(),
            program: holder.match_program.take(),
            evaluation: holder.match_evaluation.take(),
            candidate: holder.match_candidate.take(),
            retired: holder.match_retirement.take(),
            results: core::mem::take(&mut holder.match_results),
            counter,
            table: holder.select_delete_table.take(),
            publication: holder.select_delete.take(),
            pagination: holder.pagination.take(),
            stage: core::mem::replace(&mut holder.stage, super::ResidentEtsStage::Badarg),
        }
    }

    pub(super) fn retire(self) -> std::thread::Result<()> {
        let Self {
            owner,
            registry,
            detach,
            batch,
            compile,
            object_compile,
            program,
            evaluation,
            candidate,
            retired,
            results,
            counter,
            table,
            publication,
            pagination,
            stage,
        } = self;
        let mut incident = None;
        let mut record = |result: std::thread::Result<()>| {
            if let Err(error) = result {
                if incident.is_none() {
                    incident = Some(error);
                } else {
                    super::contain_inline_owned_drop(error);
                }
            }
        };
        macro_rules! retire {
            ($value:expr) => {
                record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop($value),
                )));
            };
        }
        if let Some(detach) = detach {
            record(detach.retire());
        }
        if let Some(batch) = batch {
            record(batch.retire());
        }
        retire!(compile);
        retire!(object_compile);
        retire!(program);
        retire!(evaluation);
        retire!(candidate);
        retire!(retired);
        for result in results {
            retire!(result);
        }
        if let Some(mut counter) = counter {
            retire!(counter.element_plan.take());
            retire!(counter.input.take());
            retire!(counter.recipe.take());
            retire!(counter.plan.take());
            retire!(counter.prepared_plan.take());
            retire!(counter.decoded_values.take());
            retire!(counter.original_integers.take());
        }
        if let Some(mut page) = pagination {
            retire!(page.last_key.take());
            retire!(page.resume_key.take());
            retire!(page.overflow.take());
            retire!(page.end_condition.take());
            retire!(page.program_reference.take());
            retire!(page);
        }
        retire!(publication);
        record(super::retire_resident_ets_source_stage(stage));
        retire!(table);
        retire!(owner);
        retire!(registry);
        incident.map_or(Ok(()), Err)
    }
}

impl super::ProcessImpl {
    pub(super) fn cancel_current_ets_holder(&mut self) {
        if let Some(mut owner) = self.resident_ets.take() {
            self.cancel_ets_owner(&mut owner);
        }
    }

    pub(super) fn cancel_ets_holders_from(&mut self, retained: usize) {
        self.cancel_current_ets_holder();
        while self.parked_resident_ets_folds.len() > retained {
            let mut owner = self
                .parked_resident_ets_folds
                .pop()
                .expect("a crossed fold retains its owner");
            self.cancel_ets_owner(&mut owner);
        }
    }

    fn cancel_ets_owner(&mut self, owner: &mut ResidentEtsOwner) {
        let holder = owner
            .as_mut()
            .expect("cancellation retains its original holder");
        let mut token = if let Some(token) = holder.retirement_token.take() {
            token
        } else {
            let token = self
                .pending_ets_clear_retirement
                .take()
                .expect("a loaned token is retained by its postlease receipt");
            assert!(token.generation == holder.generation && token.resume_ip == holder.resume_ip);
            token
        };
        assert!(token.cancellation.is_none());
        token.cancellation = Some(crate::resident::ets::box_array(
            CancellationSources::withdraw(holder),
        ));
        token.next = self
            .pending_ets_clear_retirement
            .take()
            .map(crate::resident::ets::box_array);
        self.pending_ets_clear_retirement = Some(token);
    }
}

pub(crate) struct CancellationSourcesOwnerFlight {
    owner: super::ExecutionModuleDispatchBorrow,
    registry: std::sync::Arc<super::ResidentEtsRegistry>,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    batch: Option<super::selected_ets_insert::CancellationSources>,
    compile: Option<super::SelectedTraceMatchCompileWorkspace>,
    object_compile: Option<super::SelectedTraceMatchCompileWorkspace>,
    program: Option<std::sync::Arc<super::SelectedTraceMatchProgram>>,
    evaluation: Option<dreamvm_ets::SelectedEtsPatternMatchWorkspace>,
    candidate: Option<dreamvm_term::OwnedTerm>,
    retired: Option<dreamvm_term::OwnedTerm>,
    results: Vec<dreamvm_term::OwnedTerm>,
    counter:
        crate::resident_owner_transfer::Flight<Option<super::ResidentEtsCounterSourceRetirement>>,
    table: Option<std::sync::Arc<super::ResidentEtsTable>>,
    publication: Option<super::selected_ets_delete::Publication>,
    pagination: Option<super::ResidentEtsPagination>,
    stage: crate::resident_owner_transfer::Flight<super::ResidentEtsStage>,
}
impl crate::resident_owner_transfer::Custody for CancellationSources {
    type Flight = CancellationSourcesOwnerFlight;
    type Forward = (
        crate::resident_owner_transfer::Forward<Option<super::ResidentEtsCounterSourceRetirement>>,
        crate::resident_owner_transfer::Forward<super::ResidentEtsStage>,
    );
    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<super::ResidentEtsCounterSourceRetirement>>,
        crate::resident_owner_transfer::Inverse<super::ResidentEtsStage>,
    );
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (counter_forward, counter_inverse) = <Option<
            super::ResidentEtsCounterSourceRetirement,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.counter, scope, lease
        )?;
        let (stage_forward, stage_inverse) =
            <super::ResidentEtsStage as crate::resident_owner_transfer::Custody>::prepare(
                &self.stage,
                scope,
                lease,
            )?;
        Ok((
            (counter_forward, stage_forward),
            (counter_inverse, stage_inverse),
        ))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let counter_storage = <Option<super::ResidentEtsCounterSourceRetirement> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.counter, scope, lease)?;
        let stage_storage =
            <super::ResidentEtsStage as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.stage,
                scope,
                lease,
            )?;
        Ok((counter_storage, stage_storage))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<super::ResidentEtsCounterSourceRetirement> as crate::resident_owner_transfer::Custody>::validate_restore(&source.counter, scope, lease)?;
        <super::ResidentEtsStage as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.stage,
            scope,
            lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (counter_storage, stage_storage) = storage;
        let CancellationSources {
            owner,
            registry,
            detach,
            batch,
            compile,
            object_compile,
            program,
            evaluation,
            candidate,
            retired,
            results,
            counter,
            table,
            publication,
            pagination,
            stage,
        } = self;
        CancellationSourcesOwnerFlight { owner, registry, detach, batch, compile, object_compile, program, evaluation, candidate, retired, results, counter: <Option<super::ResidentEtsCounterSourceRetirement> as crate::resident_owner_transfer::Custody>::withdraw(counter, counter_storage), table, publication, pagination, stage: <super::ResidentEtsStage as crate::resident_owner_transfer::Custody>::withdraw(stage, stage_storage) }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (counter_storage, stage_storage) = storage;
        let CancellationSourcesOwnerFlight {
            owner,
            registry,
            detach,
            batch,
            compile,
            object_compile,
            program,
            evaluation,
            candidate,
            retired,
            results,
            counter,
            table,
            publication,
            pagination,
            stage,
        } = source;
        CancellationSources { owner, registry, detach, batch, compile, object_compile, program, evaluation, candidate, retired, results, counter: <Option<super::ResidentEtsCounterSourceRetirement> as crate::resident_owner_transfer::Custody>::restore(counter, counter_storage), table, publication, pagination, stage: <super::ResidentEtsStage as crate::resident_owner_transfer::Custody>::restore(stage, stage_storage) }
    }
}

pub(crate) struct ResidentEtsOwnerOwnerFlight(
    crate::resident_owner_transfer::Flight<Vec<ResidentEtsHolder>>,
);
impl crate::resident_owner_transfer::Custody for ResidentEtsOwner {
    type Flight = ResidentEtsOwnerOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<Vec<ResidentEtsHolder>>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<Vec<ResidentEtsHolder>>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (f0_forward, f0_inverse) =
            <Vec<ResidentEtsHolder> as crate::resident_owner_transfer::Custody>::prepare(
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
            <Vec<ResidentEtsHolder> as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.0, scope, lease,
            )?;
        Ok((f0_storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Vec<ResidentEtsHolder> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.0, scope, lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (f0_storage,) = storage;
        let ResidentEtsOwner(f0) = self;
        ResidentEtsOwnerOwnerFlight(
            <Vec<ResidentEtsHolder> as crate::resident_owner_transfer::Custody>::withdraw(
                f0, f0_storage,
            ),
        )
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (f0_storage,) = storage;
        let ResidentEtsOwnerOwnerFlight(f0) = source;
        ResidentEtsOwner(
            <Vec<ResidentEtsHolder> as crate::resident_owner_transfer::Custody>::restore(
                f0, f0_storage,
            ),
        )
    }
}
