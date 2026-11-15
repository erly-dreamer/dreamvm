//! Resident persistent_term holders and settlement.

use crate::*;

/// One selected `persistent_term` operation owned by the per-VM table.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPersistentTermOperation {
    GetAll,
    Get,
    GetDefault,
    Put,
    PutNew,
    Erase,
    Info,
}

/// Failure to preserve one selected persistent-term transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ResidentPersistentTermFailure {
    #[error("stale persistent-term request")]
    StaleRequest,
    #[error("persistent-term destination reservation failed")]
    DestinationReservation,
    #[error("persistent-term owner storage was refused")]
    Allocation,
    #[error("persistent-term source detach failed")]
    Detach,
    #[error("persistent-term table rejected its typed source")]
    Table,
    #[error("persistent-term result build failed")]
    Build,
    #[error("persistent-term complete root inventory was refused")]
    RootInventory,
    #[error("persistent-term result install failed")]
    HeapInstall,
}

/// Rootless exact-call request for a selected persistent-term transaction.
#[doc(hidden)]
#[must_use = "a persistent-term request must settle or terminate"]
pub struct ResidentPersistentTermRequest {
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    operation: ResidentPersistentTermOperation,
    destination: ResidentOperandDestination,
    generation: core::num::NonZeroU64,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for ResidentPersistentTermRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentPersistentTermRequest")
            .field("resume_ip", &self.resume_ip)
            .field("operation", &self.operation)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl ResidentPersistentTermRequest {
    /// Exact selected operation retained by this request.
    #[must_use]
    pub const fn operation(&self) -> ResidentPersistentTermOperation {
        self.operation
    }
}

pub(crate) const fn resident_persistent_term_source_count(
    operation: ResidentPersistentTermOperation,
) -> usize {
    match operation {
        ResidentPersistentTermOperation::GetAll | ResidentPersistentTermOperation::Info => 0,
        ResidentPersistentTermOperation::Get
        | ResidentPersistentTermOperation::GetDefault
        | ResidentPersistentTermOperation::Erase => 1,
        ResidentPersistentTermOperation::Put | ResidentPersistentTermOperation::PutNew => 2,
    }
}

// Detach and import sessions retain rollback ownership inline across capacity retries.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentPersistentTermStage {
    AwaitingDetach,
    Detaching(dreamvm_gc::ProcessOwnedTermCohortDetachSession),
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
        plan: Option<PreparedTermBuildPlan>,
    },
    Ready,
    Badarg,
}

pub(crate) struct ResidentPersistentTermHolderInner {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) operation: ResidentPersistentTermOperation,
    pub(crate) destination: ResidentOperandDestination,
    pub(crate) sources: Option<ResidentPersistentTermReadySources>,
    pub(crate) stage: ResidentPersistentTermStage,
}

crate::resident_owner_transfer::cold_custody_box! {
    pub(crate) struct ResidentPersistentTermHolder(pub(crate) ResidentPersistentTermHolderInner);
}

pub(crate) enum ResidentPersistentTermReadySources {
    Key(dreamvm_term::OwnedTerm),
    Pair(dreamvm_term::OwnedTermCohort),
}

/// Next scheduler-owned action for one selected persistent-term call.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPersistentTermAction {
    AdvanceDetach,
    Point,
    StartSnapshot,
    AdvanceSnapshot,
    StartInfo,
    AdvanceInfo,
    Import,
    Ready,
    Badarg,
}

/// Detached point-operation sources moved between the interpreter holder and
/// the scheduler-owned table call.
#[doc(hidden)]
#[must_use = "persistent-term point sources must be restored or consumed"]
pub enum ResidentPersistentTermPointSources {
    Key {
        operation: ResidentPersistentTermOperation,
        key: dreamvm_term::OwnedTerm,
    },
    Pair {
        operation: ResidentPersistentTermOperation,
        cohort: dreamvm_term::OwnedTermCohort,
    },
}

impl ResidentPersistentTermPointSources {
    #[must_use]
    pub const fn operation(&self) -> ResidentPersistentTermOperation {
        match self {
            Self::Key { operation, .. } | Self::Pair { operation, .. } => *operation,
        }
    }
}

/// Allocation-free post-table-mutation terminal for one selected point call.
#[doc(hidden)]
#[must_use = "a prepared persistent-term point target must publish exactly once"]
pub struct PreparedResidentPersistentTermPointTarget {
    generation: core::num::NonZeroU64,
    operation: ResidentPersistentTermOperation,
    destination: ResidentOperandDestination,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    /// Exact original persistent-term holder between source and result publication.
    ///
    /// Literal release captures this generation once before marking. Ready and
    /// error holders remain selected until their original instruction consumes
    /// the terminal, so their resident result roots are already in the normal
    /// complete inventory when this identity disappears.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_persistent_term_generation(&self) -> Option<core::num::NonZeroU64> {
        self.cold
            .resident_persistent_term
            .as_ref()
            .map(|holder| holder.generation)
    }

    fn validate_persistent_term_request(
        &self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<(), ResidentPersistentTermFailure> {
        let Some(holder) = self.cold.resident_persistent_term.as_ref() else {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        };
        let same_owner = self
            .dispatch_module
            .as_ref()
            .is_some_and(|owner| request.owner.same_owner(owner));
        if self.ip != request.resume_ip
            || !same_owner
            || holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.operation != request.operation
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.destination != request.destination
            || !self.prepared_operand_destination_matches(Register::X(0), request.destination)
        {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        }
        Ok(())
    }

    pub(crate) fn request_persistent_term_settlement(
        &mut self,
        owner: ExecutionModuleDispatchBorrow,
        operation: ResidentPersistentTermOperation,
    ) -> InterpError {
        if self.cold.resident_persistent_term.is_some() {
            return ResidentPersistentTermFailure::StaleRequest.into();
        }
        if self.cold.try_ensure_mut().is_none() {
            return ResidentPersistentTermFailure::Allocation.into();
        }
        let destination = match self.reserve_operand_destination(Register::X(0)) {
            Ok(destination) => destination,
            Err(_) => return ResidentPersistentTermFailure::DestinationReservation.into(),
        };
        let resume_ip = self.ip;
        let cold = self
            .cold
            .as_mut_opt()
            .expect("ProcessImplCold ensured before destination reservation");
        let generation = cold.next_resident_persistent_term_generation;
        cold.next_resident_persistent_term_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)
            .unwrap_or(core::num::NonZeroU64::MIN);
        cold.resident_persistent_term = Some(ResidentPersistentTermHolder::new_boxed(
            ResidentPersistentTermHolderInner {
                generation,
                resume_ip,
                owner: owner.shared_dispatch_borrow(),
                operation,
                destination,
                sources: None,
                stage: if resident_persistent_term_source_count(operation) == 0 {
                    ResidentPersistentTermStage::SourcesReady
                } else {
                    ResidentPersistentTermStage::AwaitingDetach
                },
            },
        ));
        InterpError::PersistentTermSettlementRequested {
            request: ResidentPersistentTermRequest {
                resume_ip,
                owner,
                operation,
                destination,
                generation,
                _thread_bound: core::marker::PhantomData,
            },
        }
    }

    /// Select the next bounded scheduler action without moving an owner.
    #[doc(hidden)]
    pub fn start_or_resume_persistent_term_settlement(
        &self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<ResidentPersistentTermAction, ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        let holder = self
            .cold
            .resident_persistent_term
            .as_ref()
            .ok_or(ResidentPersistentTermFailure::StaleRequest)?;
        match &holder.stage {
            ResidentPersistentTermStage::AwaitingDetach
            | ResidentPersistentTermStage::Detaching(_) => {
                Ok(ResidentPersistentTermAction::AdvanceDetach)
            }
            ResidentPersistentTermStage::SourcesReady => Ok(match holder.operation {
                ResidentPersistentTermOperation::GetAll => {
                    ResidentPersistentTermAction::StartSnapshot
                }
                ResidentPersistentTermOperation::Info => ResidentPersistentTermAction::StartInfo,
                ResidentPersistentTermOperation::Get
                | ResidentPersistentTermOperation::GetDefault
                | ResidentPersistentTermOperation::Put
                | ResidentPersistentTermOperation::PutNew
                | ResidentPersistentTermOperation::Erase => ResidentPersistentTermAction::Point,
            }),
            ResidentPersistentTermStage::Snapshot { .. } => {
                Ok(ResidentPersistentTermAction::AdvanceSnapshot)
            }
            ResidentPersistentTermStage::Info { .. }
            | ResidentPersistentTermStage::InfoReady { .. } => {
                Ok(ResidentPersistentTermAction::AdvanceInfo)
            }
            ResidentPersistentTermStage::OwnedResult(_) => Ok(ResidentPersistentTermAction::Import),
            ResidentPersistentTermStage::Import { .. } => Ok(ResidentPersistentTermAction::Import),
            ResidentPersistentTermStage::Ready => Ok(ResidentPersistentTermAction::Ready),
            ResidentPersistentTermStage::Badarg => Ok(ResidentPersistentTermAction::Badarg),
        }
    }

    /// Whether this request already owns its one bounded source detach.
    #[doc(hidden)]
    pub fn persistent_term_detach_installed(
        &self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<bool, ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        let holder = self
            .cold
            .resident_persistent_term
            .as_ref()
            .expect("validated holder");
        Ok(matches!(
            holder.stage,
            ResidentPersistentTermStage::Detaching(_)
        ))
    }

    /// Start one ordered source cohort under the exact process heap owner.
    #[doc(hidden)]
    pub fn start_persistent_term_detach(
        &mut self,
        request: &ResidentPersistentTermRequest,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentPersistentTermFailure,
    > {
        self.validate_persistent_term_request(request)?;
        let source_count = resident_persistent_term_source_count(request.operation);
        if source_count == 0
            || !matches!(
                self.cold
                    .resident_persistent_term
                    .as_ref()
                    .expect("validated holder")
                    .stage,
                ResidentPersistentTermStage::AwaitingDetach
            )
        {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        }
        let Some(roots) = self.x_regs.get(..source_count) else {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        };
        let roots = roots.to_vec();
        let detach = if matches!(
            request.operation,
            ResidentPersistentTermOperation::Put | ResidentPersistentTermOperation::PutNew
        ) {
            heap_scope.start_persistent_term_write_cohort_detach(lease, roots)
        } else {
            heap_scope.start_owned_term_cohort_detach(lease, roots)
        };
        let detach = match detach {
            Ok(detach) => detach,
            Err(failure) => return Ok(Err(failure)),
        };
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder")
            .stage = ResidentPersistentTermStage::Detaching(detach);
        Ok(Ok(()))
    }

    /// Lend the exact bounded source detach inside its owning holder.
    #[doc(hidden)]
    pub fn with_persistent_term_detach_mut<R>(
        &mut self,
        request: &ResidentPersistentTermRequest,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        let ResidentPersistentTermStage::Detaching(detach) = &mut self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder")
            .stage
        else {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        };
        Ok(use_detach(detach))
    }

    /// Withdraw a ready source detach for its immutable publication.
    #[doc(hidden)]
    pub fn take_persistent_term_detach(
        &mut self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentPersistentTermFailure>
    {
        self.validate_persistent_term_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        let stage = core::mem::replace(
            &mut holder.stage,
            ResidentPersistentTermStage::AwaitingDetach,
        );
        match stage {
            ResidentPersistentTermStage::Detaching(detach) => Ok(detach),
            stage => {
                holder.stage = stage;
                Err(ResidentPersistentTermFailure::StaleRequest)
            }
        }
    }

    /// Publish one completed source cohort in exact argument order.
    #[doc(hidden)]
    pub fn finish_persistent_term_detach(
        &mut self,
        request: &ResidentPersistentTermRequest,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), (ResidentPersistentTermFailure, dreamvm_term::OwnedTermCohort)> {
        if let Err(failure) = self.validate_persistent_term_request(request) {
            return Err((failure, cohort));
        }
        let source_count = resident_persistent_term_source_count(request.operation);
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        if !matches!(holder.stage, ResidentPersistentTermStage::AwaitingDetach)
            || cohort.len() != source_count
            || holder.sources.is_some()
        {
            return Err((ResidentPersistentTermFailure::StaleRequest, cohort));
        }
        holder.sources = Some(if source_count == 1 {
            let mut sources = cohort.into_terms();
            let source = sources
                .next()
                .expect("a one-source cohort retains its source");
            assert!(sources.next().is_none());
            ResidentPersistentTermReadySources::Key(source)
        } else {
            ResidentPersistentTermReadySources::Pair(cohort)
        });
        holder.stage = ResidentPersistentTermStage::SourcesReady;
        Ok(())
    }

    /// Move exact detached point sources into the table call.
    #[doc(hidden)]
    pub fn take_persistent_term_point_sources(
        &mut self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<ResidentPersistentTermPointSources, ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        if !matches!(holder.stage, ResidentPersistentTermStage::SourcesReady) {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        }
        let sources = holder
            .sources
            .take()
            .ok_or(ResidentPersistentTermFailure::StaleRequest)?;
        match (holder.operation, sources) {
            (
                operation @ (ResidentPersistentTermOperation::Get
                | ResidentPersistentTermOperation::GetDefault
                | ResidentPersistentTermOperation::Erase),
                ResidentPersistentTermReadySources::Key(key),
            ) => Ok(ResidentPersistentTermPointSources::Key { operation, key }),
            (
                operation @ (ResidentPersistentTermOperation::Put
                | ResidentPersistentTermOperation::PutNew),
                ResidentPersistentTermReadySources::Pair(cohort),
            ) => Ok(ResidentPersistentTermPointSources::Pair { operation, cohort }),
            (_, sources) => {
                holder.sources = Some(sources);
                Err(ResidentPersistentTermFailure::StaleRequest)
            }
        }
    }

    /// Restore an allocation-rejected point call without semantic replay.
    #[doc(hidden)]
    pub fn restore_persistent_term_point_sources(
        &mut self,
        request: &ResidentPersistentTermRequest,
        sources: ResidentPersistentTermPointSources,
    ) -> Result<(), ResidentPersistentTermPointSources> {
        if self.validate_persistent_term_request(request).is_err()
            || sources.operation() != request.operation
        {
            return Err(sources);
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        if !matches!(holder.stage, ResidentPersistentTermStage::SourcesReady)
            || holder.sources.is_some()
        {
            return Err(sources);
        }
        holder.sources = Some(match sources {
            ResidentPersistentTermPointSources::Key { key, .. } => {
                ResidentPersistentTermReadySources::Key(key)
            }
            ResidentPersistentTermPointSources::Pair { cohort, .. } => {
                ResidentPersistentTermReadySources::Pair(cohort)
            }
        });
        Ok(())
    }

    /// Prevalidate the allocation-free terminal before a point table mutation.
    #[doc(hidden)]
    pub fn prepare_persistent_term_point_target(
        &self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<PreparedResidentPersistentTermPointTarget, ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        let holder = self
            .cold
            .resident_persistent_term
            .as_ref()
            .expect("validated holder");
        if !matches!(holder.stage, ResidentPersistentTermStage::SourcesReady)
            || !matches!(
                holder.operation,
                ResidentPersistentTermOperation::Put
                    | ResidentPersistentTermOperation::PutNew
                    | ResidentPersistentTermOperation::Erase
            )
            || holder.sources.is_some()
        {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        }
        Ok(PreparedResidentPersistentTermPointTarget {
            generation: holder.generation,
            operation: holder.operation,
            destination: holder.destination,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Publish one prevalidated point result after the table commit.
    #[doc(hidden)]
    pub fn publish_persistent_term_point_result(
        &mut self,
        target: PreparedResidentPersistentTermPointTarget,
        result: ProcessWord,
    ) {
        let holder = self
            .cold
            .resident_persistent_term
            .as_ref()
            .expect("a prepared point target retains its holder");
        assert_eq!(holder.generation, target.generation);
        assert_eq!(holder.operation, target.operation);
        assert_eq!(holder.destination, target.destination);
        assert!(matches!(
            holder.stage,
            ResidentPersistentTermStage::SourcesReady
        ));
        assert!(holder.sources.is_none());
        *self.prepared_operand_destination_slot(target.destination) = result;
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("a prepared point target retains its holder")
            .stage = ResidentPersistentTermStage::Ready;
    }

    /// Publish one prevalidated `badarg` after the unchanged or committed table call.
    #[doc(hidden)]
    pub fn publish_persistent_term_point_badarg(
        &mut self,
        target: PreparedResidentPersistentTermPointTarget,
    ) {
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("a prepared point target retains its holder");
        assert_eq!(holder.generation, target.generation);
        assert_eq!(holder.operation, target.operation);
        assert_eq!(holder.destination, target.destination);
        assert!(matches!(
            holder.stage,
            ResidentPersistentTermStage::SourcesReady
        ));
        assert!(holder.sources.is_none());
        holder.stage = ResidentPersistentTermStage::Badarg;
    }

    fn persistent_term_existing_plan()
    -> Result<PreparedTermBuildPlan, ResidentPersistentTermFailure> {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let result = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(result)
        })
        .map_err(|_| ResidentPersistentTermFailure::Allocation)
    }

    /// Retain one table-owned lookup result for process import.
    #[doc(hidden)]
    pub fn install_persistent_term_owned_result(
        &mut self,
        request: &ResidentPersistentTermRequest,
        result: dreamvm_term::OwnedTerm,
    ) -> Result<(), (ResidentPersistentTermFailure, dreamvm_term::OwnedTerm)> {
        if let Err(failure) = self.validate_persistent_term_request(request) {
            return Err((failure, result));
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        if !matches!(holder.stage, ResidentPersistentTermStage::SourcesReady) {
            return Err((ResidentPersistentTermFailure::StaleRequest, result));
        }
        holder.stage = ResidentPersistentTermStage::OwnedResult(Some(result));
        Ok(())
    }

    /// Start a version-bound get/0 snapshot after exact root storage reserves.
    #[doc(hidden)]
    pub fn install_persistent_term_snapshot(
        &mut self,
        request: &ResidentPersistentTermRequest,
        cursor: dreamvm_term::ResidentPersistentTermSnapshot,
    ) -> Result<
        (),
        (
            ResidentPersistentTermFailure,
            dreamvm_term::ResidentPersistentTermSnapshot,
        ),
    > {
        if let Err(failure) = self.validate_persistent_term_request(request) {
            return Err((failure, cursor));
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        if !matches!(holder.stage, ResidentPersistentTermStage::SourcesReady)
            || holder.operation != ResidentPersistentTermOperation::GetAll
        {
            return Err((ResidentPersistentTermFailure::StaleRequest, cursor));
        }
        let root_count = match cursor.len().checked_mul(2) {
            Some(root_count) => root_count,
            None => return Err((ResidentPersistentTermFailure::Allocation, cursor)),
        };
        let mut roots = Vec::new();
        if roots.try_reserve_exact(root_count).is_err() || roots.capacity() != root_count {
            return Err((ResidentPersistentTermFailure::Allocation, cursor));
        }
        holder.stage = ResidentPersistentTermStage::Snapshot { cursor, roots };
        Ok(())
    }

    /// Advance one get/0 association and prepare its final list at End.
    #[doc(hidden)]
    pub fn advance_persistent_term_snapshot(
        &mut self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<bool, ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        let ResidentPersistentTermStage::Snapshot { cursor, roots } = &mut holder.stage else {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        };
        match cursor.next().map_err(|rejection| {
            if rejection.is_allocation() {
                ResidentPersistentTermFailure::Allocation
            } else {
                ResidentPersistentTermFailure::Table
            }
        })? {
            dreamvm_term::ResidentPersistentTermSnapshotStep::Pair { key, value, .. } => {
                assert!(roots.len() < roots.capacity());
                roots.push(key);
                roots.push(value);
                Ok(false)
            }
            dreamvm_term::ResidentPersistentTermSnapshotStep::End => {
                let root_count = roots.len();
                let pair_count = root_count / 2;
                let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
                    let mut list = builder.nil()?;
                    for pair in (0..pair_count).rev() {
                        let key = builder.existing(
                            roots
                                .get(pair * 2)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let value = builder.existing(
                            roots
                                .get(pair * 2 + 1)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let tuple = builder.tuple(&[key, value])?;
                        list = builder.cons(tuple, list)?;
                    }
                    builder.select_result(list)
                })
                .map_err(|_| ResidentPersistentTermFailure::Allocation)?;
                let owned = std::mem::take(roots);
                holder.stage = ResidentPersistentTermStage::Import {
                    owned: Some(owned),
                    plan: Some(plan),
                };
                Ok(true)
            }
        }
    }

    /// Start one version-bound bounded info traversal.
    #[doc(hidden)]
    pub fn install_persistent_term_info(
        &mut self,
        request: &ResidentPersistentTermRequest,
        cursor: dreamvm_term::ResidentPersistentTermInfoCursor,
    ) -> Result<
        (),
        (
            ResidentPersistentTermFailure,
            dreamvm_term::ResidentPersistentTermInfoCursor,
        ),
    > {
        if let Err(failure) = self.validate_persistent_term_request(request) {
            return Err((failure, cursor));
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        if !matches!(holder.stage, ResidentPersistentTermStage::SourcesReady)
            || holder.operation != ResidentPersistentTermOperation::Info
        {
            return Err((ResidentPersistentTermFailure::StaleRequest, cursor));
        }
        holder.stage = ResidentPersistentTermStage::Info { cursor };
        Ok(())
    }

    /// Advance bounded info work and prepare the final two-field map.
    #[doc(hidden)]
    pub fn advance_persistent_term_info(
        &mut self,
        request: &ResidentPersistentTermRequest,
        work_budget: usize,
    ) -> Result<(bool, usize), ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        if let ResidentPersistentTermStage::Info { cursor } = &mut holder.stage {
            match cursor.resume(work_budget).map_err(|rejection| {
                if rejection.is_allocation() {
                    ResidentPersistentTermFailure::Allocation
                } else {
                    ResidentPersistentTermFailure::Table
                }
            })? {
                dreamvm_term::ResidentPersistentTermInfoProgress::Pending { work_charged } => {
                    return Ok((false, work_charged));
                }
                dreamvm_term::ResidentPersistentTermInfoProgress::NeedCapacity {
                    work_charged,
                    required,
                } => {
                    cursor
                        .reserve_work_capacity(required)
                        .map_err(|rejection| {
                            if rejection.is_allocation() {
                                ResidentPersistentTermFailure::Allocation
                            } else {
                                ResidentPersistentTermFailure::Table
                            }
                        })?;
                    return Ok((false, work_charged));
                }
                dreamvm_term::ResidentPersistentTermInfoProgress::Ready {
                    count,
                    memory_bytes,
                    work_charged,
                } => {
                    holder.stage = ResidentPersistentTermStage::InfoReady {
                        count,
                        memory_bytes,
                    };
                    return Ok((false, work_charged));
                }
            }
        }
        let ResidentPersistentTermStage::InfoReady {
            count,
            memory_bytes,
        } = holder.stage
        else {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        };
        let count = u64::try_from(count).map_err(|_| ResidentPersistentTermFailure::Table)?;
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let count = builder.unsigned_integer(count)?;
            let memory = builder.unsigned_integer(memory_bytes)?;
            let result = builder.ordered_atom_map(&[
                (Atom::known("count"), count),
                (Atom::known("memory"), memory),
            ])?;
            builder.select_result(result)
        })
        .map_err(|_| ResidentPersistentTermFailure::Allocation)?;
        holder.stage = ResidentPersistentTermStage::Import {
            owned: Some(Vec::new()),
            plan: Some(plan),
        };
        Ok((true, 0))
    }

    /// Move one prepared import into the fused process-heap transaction.
    #[doc(hidden)]
    pub fn take_persistent_term_import(
        &mut self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<(Vec<dreamvm_term::OwnedTerm>, PreparedTermBuildPlan), ResidentPersistentTermFailure>
    {
        self.validate_persistent_term_request(request)?;
        if matches!(
            self.cold
                .resident_persistent_term
                .as_ref()
                .expect("validated holder")
                .stage,
            ResidentPersistentTermStage::OwnedResult(_)
        ) {
            let result = match &mut self
                .cold
                .as_mut_opt()
                .and_then(|cold| cold.resident_persistent_term.as_mut())
                .expect("validated holder")
                .stage
            {
                ResidentPersistentTermStage::OwnedResult(result) => result
                    .take()
                    .ok_or(ResidentPersistentTermFailure::StaleRequest)?,
                _ => unreachable!("the stage was checked above"),
            };
            let plan = match Self::persistent_term_existing_plan() {
                Ok(plan) => plan,
                Err(failure) => {
                    self.cold
                        .as_mut_opt()
                        .and_then(|cold| cold.resident_persistent_term.as_mut())
                        .expect("validated holder")
                        .stage = ResidentPersistentTermStage::OwnedResult(Some(result));
                    return Err(failure);
                }
            };
            let mut owned = Vec::new();
            if owned.try_reserve_exact(1).is_err() || owned.capacity() != 1 {
                self.cold
                    .as_mut_opt()
                    .and_then(|cold| cold.resident_persistent_term.as_mut())
                    .expect("validated holder")
                    .stage = ResidentPersistentTermStage::OwnedResult(Some(result));
                return Err(ResidentPersistentTermFailure::Allocation);
            }
            owned.push(result);
            self.cold
                .as_mut_opt()
                .and_then(|cold| cold.resident_persistent_term.as_mut())
                .expect("validated holder")
                .stage = ResidentPersistentTermStage::Import {
                owned: Some(owned),
                plan: Some(plan),
            };
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        let ResidentPersistentTermStage::Import { owned, plan } = &mut holder.stage else {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        };
        Ok((
            owned
                .take()
                .ok_or(ResidentPersistentTermFailure::StaleRequest)?,
            plan.take()
                .ok_or(ResidentPersistentTermFailure::StaleRequest)?,
        ))
    }

    /// Restore an allocation-rejected import without repeating table work.
    #[doc(hidden)]
    pub fn restore_persistent_term_import(
        &mut self,
        request: &ResidentPersistentTermRequest,
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), (Vec<dreamvm_term::OwnedTerm>, PreparedTermBuildPlan)> {
        if self.validate_persistent_term_request(request).is_err() {
            return Err((owned, plan));
        }
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder");
        let ResidentPersistentTermStage::Import {
            owned: slot,
            plan: plan_slot,
        } = &mut holder.stage
        else {
            return Err((owned, plan));
        };
        if slot.is_some() || plan_slot.is_some() {
            return Err((owned, plan));
        }
        *slot = Some(owned);
        *plan_slot = Some(plan);
        Ok(())
    }

    /// Publish one scalar or imported terminal at the reserved X0 slot.
    #[doc(hidden)]
    pub fn finish_persistent_term_result(
        &mut self,
        request: &ResidentPersistentTermRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        let destination = self
            .cold
            .resident_persistent_term
            .as_ref()
            .expect("validated holder")
            .destination;
        *self.prepared_operand_destination_slot(destination) = result;
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder")
            .stage = ResidentPersistentTermStage::Ready;
        Ok(())
    }

    /// Read the unchanged lexical default after a missing `get/2` lookup.
    #[doc(hidden)]
    pub fn persistent_term_default_word(
        &self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<ProcessWord, ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        if request.operation != ResidentPersistentTermOperation::GetDefault {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        }
        self.x_regs
            .get(1)
            .copied()
            .ok_or(ResidentPersistentTermFailure::StaleRequest)
    }

    /// Mark the unchanged-table badarg terminal for exception-only replay.
    #[doc(hidden)]
    pub fn finish_persistent_term_badarg(
        &mut self,
        request: &ResidentPersistentTermRequest,
    ) -> Result<(), ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(request)?;
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_persistent_term.as_mut())
            .expect("validated holder")
            .stage = ResidentPersistentTermStage::Badarg;
        Ok(())
    }

    /// Retire one exact holder after success or before fatal containment.
    #[doc(hidden)]
    pub fn abort_persistent_term_settlement(
        &mut self,
        request: ResidentPersistentTermRequest,
    ) -> Result<(), ResidentPersistentTermFailure> {
        self.validate_persistent_term_request(&request)?;
        if let Some(cold) = self.cold.as_mut_opt() {
            cold.resident_persistent_term = None;
        }
        Ok(())
    }

    /// Consume a same-IP success or badarg terminal.
    pub(crate) fn consume_persistent_term_terminal(
        &mut self,
        owner: &ExecutionModuleDispatchBorrow,
        operation: ResidentPersistentTermOperation,
    ) -> Result<Option<bool>, ResidentPersistentTermFailure> {
        let Some(holder) = self.cold.resident_persistent_term.as_ref() else {
            return Ok(None);
        };
        if holder.resume_ip != self.ip
            || holder.operation != operation
            || !holder.owner.same_dispatch_owner(owner)
        {
            return Err(ResidentPersistentTermFailure::StaleRequest);
        }
        let terminal = match holder.stage {
            ResidentPersistentTermStage::Ready => Some(true),
            ResidentPersistentTermStage::Badarg => Some(false),
            _ => None,
        };
        if terminal.is_some()
            && let Some(cold) = self.cold.as_mut_opt()
        {
            cold.resident_persistent_term = None;
        }
        Ok(terminal)
    }
}
