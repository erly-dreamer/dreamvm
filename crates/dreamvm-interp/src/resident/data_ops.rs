//! Resident data-operation requests and holders.

use crate::*;

/// Failure to preserve one atomic selected `update_record` transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum UpdateRecordMaterializationFailure {
    /// The request no longer names the same instruction and execution owner.
    #[error("stale update_record request")]
    StaleRequest,
    /// The destination or continuation could not be reserved before reading.
    #[error("update_record destination reservation failed")]
    DestinationReservation,
    /// Exact request, source-coordinate, or build-plan storage was refused.
    #[error("update_record preparation allocation failed")]
    Allocation,
    /// An activated operand does not belong to the retained execution owner.
    #[error("update_record operand has a foreign activated locus")]
    ForeignLocus,
    /// The prepared shallow tuple-update plan was rejected.
    #[error("update_record term build plan failed")]
    BuildPlan,
    /// The complete scheduler root inventory could not be admitted.
    #[error("update_record root inventory admission failed")]
    RootInventory,
    /// The fused resident and activated shallow build could not commit.
    #[error("update_record heap transaction failed")]
    HeapInstall,
}

/// Failure to preserve one exact resident `select_val` transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum SelectValMaterializationFailure {
    /// The request no longer names the cohort that reserved it.
    #[error("stale select_val materialization request")]
    StaleRequest,
    /// The process consumed every nonwrapping request generation.
    #[error("select_val materialization generation exhausted")]
    GenerationExhausted,
    /// A portable operand does not belong to the retained execution owner.
    #[error("select_val locus does not belong to its activated execution owner")]
    ForeignLocus,
    /// The complete unpublished source and case holder could not be reserved.
    #[error("select_val holder allocation failed")]
    HolderAllocation,
    /// An owner-qualified activated literal could not be selected.
    #[error("select_val activated literal is unavailable")]
    ActivatedLiteralUnavailable,
    /// The complete scheduler root inventory could not be admitted.
    #[error("select_val root inventory admission failed")]
    RootInventory,
    /// The prepared module-literal transaction could not commit.
    #[error("select_val module-literal install failed")]
    HeapInstall,
    /// The source or a validator-admitted case could not be projected.
    #[error("select_val scalar projection failed")]
    Projection,
    /// A case escaped the loader's admitted scalar families.
    #[error("select_val case is outside the admitted scalar families")]
    InvalidCaseFamily,
}

/// Failure to preserve one exact fresh native-record transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum PutRecordMaterializationFailure {
    /// The request no longer names the holder that reserved it.
    #[error("stale put_record materialization request")]
    StaleRequest,
    /// The process consumed every nonwrapping request generation.
    #[error("put_record materialization generation exhausted")]
    GenerationExhausted,
    /// One portable value does not belong to its retained activated owner.
    #[error("put_record value has a foreign activated locus")]
    ForeignLocus,
    /// Exact holder or recipe allocation failed.
    #[error("put_record holder allocation failed")]
    HolderAllocation,
    /// The destination register cannot be reserved.
    #[error("put_record destination reservation failed")]
    DestinationReservation,
    /// The portable record id is outside the validator-admitted shapes.
    #[error("put_record record id is not portable")]
    InvalidRecordId,
    /// The semantic plan could not be sealed.
    #[error("put_record term build plan failed")]
    BuildPlan,
    /// The complete scheduler root inventory could not be admitted.
    #[error("put_record root inventory admission failed")]
    RootInventory,
    /// The fused activated-default and resident-field build could not commit.
    #[error("put_record native-record install failed")]
    HeapInstall,
}

/// Rootless exact-owner request for one shallow `update_record` build.
///
/// Register coordinates remain scalar and activated values remain qualified
/// by the retained execution owner. The scheduler derives the resident root
/// map from its complete running inventory and imports the literal cohort in
/// the same private RegionSet transaction. No execution word crosses this
/// boundary or survives a capacity retry.
#[doc(hidden)]
#[must_use = "an update_record request must settle or terminate the resident"]
pub struct UpdateRecordMaterializationRequest {
    pub(crate) resume_ip: usize,
    pub(crate) continuation_ip: usize,
    pub(crate) destination: Register,
    pub(crate) prepared_destination: ResidentOperandDestination,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) registers: Box<[Register]>,
    activated: Box<[ResidentActivatedOperandCoordinate]>,
    recipe: UpdateRecordBuildRecipe,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for UpdateRecordMaterializationRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("UpdateRecordMaterializationRequest")
            .field("resume_ip", &self.resume_ip)
            .field("continuation_ip", &self.continuation_ip)
            .field("destination", &self.destination)
            .field("module", &self.owner.module().module_name())
            .field("resident_inputs", &self.registers.len())
            .field("activated_inputs", &self.activated.len())
            .field("arity", &self.recipe.arity)
            .finish_non_exhaustive()
    }
}

impl UpdateRecordMaterializationRequest {
    /// Exact logical register coordinates admitted by the semantic build.
    #[must_use]
    pub fn registers(&self) -> &[Register] {
        &self.registers
    }

    /// Prepare every exact-owner activated source under the withdrawn lease.
    ///
    /// # Errors
    ///
    /// Returns a storage refusal or rejects activated-image coordinates that
    /// do not belong to the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        prepare_resident_module_literal_batch(
            &self.owner,
            None,
            self.activated.iter().copied(),
            lease,
        )
    }

    /// Rebuild the sealed shallow-copy plan without consuming retry state.
    ///
    /// # Errors
    ///
    /// Returns `BuildPlan` if storage cannot be reserved or the retained source
    /// and update coordinates cannot form the tuple-update plan.
    pub fn prepare_plan(
        &self,
    ) -> Result<PreparedTermBuildPlan, UpdateRecordMaterializationFailure> {
        self.recipe.prepare_plan()
    }
}

/// Allocation-free publication credit for one validated tuple update.
#[doc(hidden)]
#[must_use = "a prepared update_record target must publish exactly once"]
pub struct PreparedUpdateRecordMaterializationTarget {
    pub(crate) continuation_ip: usize,
    pub(crate) prepared_destination: ResidentOperandDestination,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Typed pre-side-effect request for one complete `select_val` cohort.
///
/// The activated values are ordered as an optional literal source followed by
/// every case in bytecode order. Qualification occurs through the exact
/// execution generation before this move-only request reaches the scheduler.
#[doc(hidden)]
#[must_use = "a select_val request must publish or terminate the resident"]
pub struct SelectValMaterializationRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) literal_source: bool,
    pub(crate) case_count: usize,
    pub(crate) values: Box<[ResidentActivatedOperandCoordinate]>,
    pub(crate) _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for SelectValMaterializationRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SelectValMaterializationRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("module", &self.owner.module().module_name())
            .field("case_count", &self.case_count)
            .finish_non_exhaustive()
    }
}

impl SelectValMaterializationRequest {
    /// Prepare the exact ordered coordinate cohort under the run lease.
    ///
    /// # Errors
    ///
    /// Returns a storage refusal or rejects activated-image coordinates that
    /// do not belong to the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        prepare_resident_module_literal_batch(&self.owner, None, self.values.iter().copied(), lease)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PutRecordMaterializationKind {
    Record,
    Exception,
}

pub(crate) enum PutRecordBuildRecipe {
    BadRecord,
    FieldException {
        tag: Atom,
        module: Atom,
        name: Atom,
        field: Atom,
    },
    Record {
        module: Atom,
        name: Atom,
        is_exported: bool,
        fields: Box<[(Atom, usize)]>,
        definition: usize,
        local_root_count: usize,
    },
    RecordUpdate {
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_count: usize,
        updates: Box<[(usize, usize)]>,
        local_root_count: usize,
    },
}

impl PutRecordBuildRecipe {
    fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, PutRecordMaterializationFailure> {
        let plan = match self {
            Self::BadRecord => PreparedTermBuildPlan::build(1, |builder, roots| {
                let id = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let tag = builder.atom(Atom::known("badrecord"))?;
                let reason = builder.tuple(&[tag, id])?;
                builder.select_result(reason)
            }),
            Self::FieldException {
                tag,
                module,
                name,
                field,
            } => PreparedTermBuildPlan::build(0, |builder, _roots| {
                let module = builder.atom(module.clone())?;
                let name = builder.atom(name.clone())?;
                let id = builder.tuple(&[module, name])?;
                let field = builder.atom(field.clone())?;
                let fvalue = builder.tuple(&[id, field])?;
                let tag = builder.atom(tag.clone())?;
                let reason = builder.tuple(&[tag, fvalue])?;
                builder.select_result(reason)
            }),
            Self::Record {
                module,
                name,
                is_exported,
                fields,
                definition,
                local_root_count,
            } => PreparedTermBuildPlan::build(*local_root_count, |builder, roots| {
                let module = builder.atom(module.clone())?;
                let name = builder.atom(name.clone())?;
                let mut built_fields = Vec::new();
                built_fields
                    .try_reserve_exact(fields.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if built_fields.capacity() != fields.len() {
                    return Err(RegionSetTermBuildRejection::Allocation);
                }
                for (field, ordinal) in fields.iter() {
                    let field = builder.atom(field.clone())?;
                    let value = builder.existing(
                        roots
                            .get(*ordinal)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    built_fields.push((field, value));
                }
                let definition = builder.existing(
                    roots
                        .get(*definition)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let record = builder.native_record_with_definition(
                    module,
                    name,
                    *is_exported,
                    &built_fields,
                    definition,
                )?;
                builder.select_result(record)
            }),
            Self::RecordUpdate {
                module,
                name,
                is_exported,
                field_count,
                updates,
                local_root_count,
            } => PreparedTermBuildPlan::build(*local_root_count, |builder, roots| {
                let source = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let mut built_updates = Vec::new();
                built_updates
                    .try_reserve_exact(updates.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if built_updates.capacity() != updates.len() {
                    return Err(RegionSetTermBuildRejection::Allocation);
                }
                for (field, ordinal) in updates.iter().copied() {
                    let value = builder.existing(
                        roots
                            .get(ordinal)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    built_updates.push((field, value));
                }
                let record = builder.native_record_update(
                    source,
                    module.clone(),
                    name.clone(),
                    *is_exported,
                    *field_count,
                    &built_updates,
                )?;
                builder.select_result(record)
            }),
        };
        plan.map_err(|_| PutRecordMaterializationFailure::BuildPlan)
    }
}

/// Typed pre-side-effect request for one fresh resident native record.
#[doc(hidden)]
#[must_use = "a put_record request must publish or terminate the resident"]
pub struct PutRecordMaterializationRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) destination: Register,
    pub(crate) execution_owner: ExecutionModuleDispatchBorrow,
    pub(crate) definition_owner: Option<ExecutionModuleDispatchBorrow>,
    pub(crate) existing_input_count: usize,
    pub(crate) kind: PutRecordMaterializationKind,
    pub(crate) activated: Box<[ResidentActivatedOperandCoordinate]>,
    pub(crate) recipe: PutRecordBuildRecipe,
    pub(crate) _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for PutRecordMaterializationRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PutRecordMaterializationRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("destination", &self.destination)
            .field("existing_input_count", &self.existing_input_count)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl PutRecordMaterializationRequest {
    /// Prepare supplied literals and defaults through their exact owners.
    ///
    /// # Errors
    ///
    /// Returns a storage refusal or rejects activated-image coordinates that
    /// do not belong to the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        prepare_resident_module_literal_batch(
            &self.execution_owner,
            self.definition_owner.as_ref(),
            self.activated.iter().copied(),
            lease,
        )
    }

    /// Rebuild the semantic record plan without consuming this retry carrier.
    ///
    /// # Errors
    ///
    /// Returns a build-plan failure if storage or retained input coordinates
    /// cannot form the requested record or exception.
    pub fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, PutRecordMaterializationFailure> {
        self.recipe.prepare_plan()
    }

    /// Number of resident holder inputs consumed by the semantic build.
    #[must_use]
    pub fn existing_input_count(&self) -> usize {
        self.existing_input_count
    }

    /// Whether this transaction constructs the native record or its exception.
    #[must_use]
    pub fn constructs_exception(&self) -> bool {
        self.kind == PutRecordMaterializationKind::Exception
    }
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn reserve_operand_destination(
        &mut self,
        destination: Register,
    ) -> Result<ResidentOperandDestination, InterpError> {
        match destination {
            Register::X(index) => {
                let index = usize::from(index);
                if index >= X_REG_COUNT {
                    return Err(InterpError::RegisterOutOfBounds { reg: destination });
                }
                let required_len = index
                    .checked_add(1)
                    .ok_or(OperandMaterializationFailure::DestinationReservation)?;
                if self.x_regs.capacity() < required_len {
                    self.x_regs
                        .try_reserve_exact(required_len - self.x_regs.len())
                        .map_err(|_| OperandMaterializationFailure::DestinationReservation)?;
                }
                if self.x_regs.capacity() < required_len {
                    return Err(OperandMaterializationFailure::DestinationReservation.into());
                }
                Ok(ResidentOperandDestination::X {
                    index,
                    required_len,
                })
            }
            Register::Y(index) => {
                let index = usize::from(index);
                if index >= self.y_top {
                    return Err(InterpError::RegisterOutOfBounds { reg: destination });
                }
                Ok(ResidentOperandDestination::Y {
                    physical_index: self.y_top - 1 - index,
                })
            }
        }
    }

    pub(crate) fn prepared_operand_destination_matches(
        &self,
        register: Register,
        prepared: ResidentOperandDestination,
    ) -> bool {
        match (register, prepared) {
            (
                Register::X(register),
                ResidentOperandDestination::X {
                    index,
                    required_len,
                },
            ) => {
                usize::from(register) == index
                    && required_len == index + 1
                    && required_len <= self.x_regs.capacity()
            }
            (Register::Y(register), ResidentOperandDestination::Y { physical_index }) => {
                let logical = usize::from(register);
                logical < self.y_top && physical_index == self.y_top - 1 - logical
            }
            _ => false,
        }
    }

    fn reserve_list_deconstruction_destination(
        &mut self,
        head: Option<Register>,
        tail: Option<Register>,
    ) -> Result<ListDeconstructionDestination, InterpError> {
        match (head, tail) {
            (Some(register), None) => Ok(ListDeconstructionDestination::Head {
                register,
                prepared: self.reserve_operand_destination(register)?,
            }),
            (None, Some(register)) => Ok(ListDeconstructionDestination::Tail {
                register,
                prepared: self.reserve_operand_destination(register)?,
            }),
            (Some(head_register), Some(tail_register)) => {
                let head_prepared = self.reserve_operand_destination(head_register)?;
                let tail_prepared = self.reserve_operand_destination(tail_register)?;
                Ok(ListDeconstructionDestination::HeadTail {
                    head_register,
                    head_prepared,
                    tail_register,
                    tail_prepared,
                })
            }
            (None, None) => Err(ListDeconstructionFailure::DestinationReservation.into()),
        }
    }

    pub(crate) fn commit_list_deconstruction(
        &mut self,
        target: PreparedListDeconstructionTarget,
        head: ProcessWord,
        tail: ProcessWord,
    ) {
        match target.destination {
            ListDeconstructionDestination::Head { prepared, .. } => {
                *self.prepared_operand_destination_slot(prepared) = head;
            }
            ListDeconstructionDestination::Tail { prepared, .. } => {
                *self.prepared_operand_destination_slot(prepared) = tail;
            }
            ListDeconstructionDestination::HeadTail {
                head_prepared,
                tail_prepared,
                ..
            } => {
                *self.prepared_operand_destination_slot(head_prepared) = head;
                *self.prepared_operand_destination_slot(tail_prepared) = tail;
            }
        }
        self.ip = target.continuation_ip;
    }

    pub(crate) fn commit_tuple_element_projection(
        &mut self,
        target: PreparedTupleElementProjectionTarget,
        value: ProcessWord,
    ) {
        *self.prepared_operand_destination_slot(target.prepared_destination) = value;
        self.ip = target.continuation_ip;
    }

    pub(crate) fn commit_update_record_materialization(
        &mut self,
        target: PreparedUpdateRecordMaterializationTarget,
        value: ProcessWord,
    ) {
        *self.prepared_operand_destination_slot(target.prepared_destination) = value;
        self.ip = target.continuation_ip;
    }

    pub(crate) fn tuple_element_source_error(index_out_of_bounds: bool) -> InterpError {
        InterpError::UnsupportedInstruction {
            opcode: 66,
            name: if index_out_of_bounds {
                "get_tuple_element: index out of bounds"
            } else {
                "get_tuple_element: source is not a tuple"
            },
        }
    }

    /// Execute one selected `get_hd`, `get_tl`, or `get_list` source.
    ///
    /// Resident sources project under the sole live process term context.
    /// Activated conses return a rootless scheduler request after every
    /// destination has been reserved. A mismatch constructs its resident
    /// `badmatch` request only after the lexical source borrow has ended.
    pub(crate) fn selected_list_deconstruction(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        owner: &ExecutionModuleDispatchBorrow,
        source: &Operand,
        head: Option<Register>,
        tail: Option<Register>,
    ) -> Result<(), InterpError> {
        let destination = self.reserve_list_deconstruction_destination(head, tail)?;
        let continuation_ip = self
            .ip
            .checked_add(1)
            .ok_or(ListDeconstructionFailure::DestinationReservation)?;
        match source {
            Operand::Literal(value) => {
                let selected = owner
                    .activated_module()
                    .operand(value)
                    .map_err(|_| ListDeconstructionFailure::ForeignLocus)?;
                let is_cons = selected
                    .with_term_ref(|term| {
                        term.with_cons(|_, _| ())
                            .map(|projection| projection.is_some())
                    })
                    .map_err(|_| ListDeconstructionFailure::ForeignLocus)?
                    .map_err(|_| InterpError::MalformedLexicalOperand)?;
                if !is_cons {
                    return Err(self
                        .request_tagged_operand_error_materialization(
                            source,
                            owner.shared_dispatch_borrow(),
                            "badmatch",
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                }
                Err(InterpError::ListDeconstructionRequested {
                    request: ListDeconstructionRequest {
                        resume_ip: self.ip,
                        continuation_ip,
                        owner: owner.shared_dispatch_borrow(),
                        value: **value,
                        destination,
                        _thread_bound: core::marker::PhantomData,
                    },
                })
            }
            Operand::Register(register) => {
                let mut source_slot = match *register {
                    Register::X(index) => {
                        let index = usize::from(index);
                        if let Some(source) = self.x_regs.get(index) {
                            *source
                        } else if index < X_REG_COUNT {
                            self.nil_word
                        } else {
                            return Err(InterpError::RegisterOutOfBounds { reg: *register });
                        }
                    }
                    Register::Y(index) => {
                        let index = usize::from(index);
                        if index >= self.y_top {
                            return Err(InterpError::RegisterOutOfBounds { reg: *register });
                        }
                        self.y_stack[self.y_top - 1 - index]
                    }
                };
                let mut head_slot = self.nil_word;
                let projected = terms
                    .project_list_cell_into(&mut source_slot, &mut head_slot)
                    .map_err(|_| InterpError::MalformedLexicalOperand)?;
                if projected != dreamvm_term::RegionSetResidentListCell::Cons {
                    return Err(self
                        .request_tagged_operand_error_materialization(
                            source,
                            owner.shared_dispatch_borrow(),
                            "badmatch",
                        )
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
                }
                self.commit_list_deconstruction(
                    PreparedListDeconstructionTarget {
                        continuation_ip,
                        destination,
                        _thread_bound: core::marker::PhantomData,
                    },
                    head_slot,
                    source_slot,
                );
                Ok(())
            }
        }
    }

    /// Execute one selected `get_tuple_element` source.
    ///
    /// Destination capacity and the continuation are reserved before the
    /// source is inspected. Resident sources project through the sole process
    /// term context. Activated sources leave one rootless exact-owner request
    /// for the scheduler's complete running inventory.
    pub(crate) fn selected_tuple_element_projection(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        owner: &ExecutionModuleDispatchBorrow,
        source: &Operand,
        index: usize,
        destination: Register,
    ) -> Result<(), InterpError> {
        let prepared_destination = self.reserve_operand_destination(destination)?;
        let continuation_ip = self
            .ip
            .checked_add(1)
            .ok_or(TupleElementProjectionFailure::DestinationReservation)?;
        match source {
            Operand::Literal(value) => {
                let selected = owner
                    .activated_module()
                    .operand(value)
                    .map_err(|_| TupleElementProjectionFailure::ForeignLocus)?;
                let projection = selected
                    .with_term_ref(|term| term.with_tuple_element(index, |_| ()))
                    .map_err(|_| TupleElementProjectionFailure::ForeignLocus)?;
                match projection {
                    Ok(Some(())) => {}
                    Ok(None) => return Err(Self::tuple_element_source_error(false)),
                    Err(
                        dreamvm_term::RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                            ..
                        },
                    ) => return Err(Self::tuple_element_source_error(true)),
                    Err(_) => return Err(InterpError::MalformedLexicalOperand),
                }
                Err(InterpError::TupleElementProjectionRequested {
                    request: TupleElementProjectionRequest {
                        resume_ip: self.ip,
                        continuation_ip,
                        owner: owner.shared_dispatch_borrow(),
                        value: **value,
                        index,
                        destination,
                        prepared_destination,
                        _thread_bound: core::marker::PhantomData,
                    },
                })
            }
            Operand::Register(register) => {
                let source = match *register {
                    Register::X(index) => {
                        let index = usize::from(index);
                        if let Some(source) = self.x_regs.get(index) {
                            *source
                        } else if index < X_REG_COUNT {
                            self.nil_word
                        } else {
                            return Err(InterpError::RegisterOutOfBounds { reg: *register });
                        }
                    }
                    Register::Y(index) => {
                        let index = usize::from(index);
                        if index >= self.y_top {
                            return Err(InterpError::RegisterOutOfBounds { reg: *register });
                        }
                        self.y_stack[self.y_top - 1 - index]
                    }
                };
                let mut output = self.nil_word;
                let mut projection = None;
                terms
                    .with_term_ref(source, &mut |term| {
                        projection = Some(term.project_tuple_element_into(index, &mut output));
                    })
                    .map_err(|_| InterpError::MalformedLexicalOperand)?;
                match projection.expect("one qualified tuple projection reader") {
                    Ok(true) => {}
                    Ok(false) => return Err(Self::tuple_element_source_error(false)),
                    Err(
                        dreamvm_term::RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                            ..
                        },
                    ) => return Err(Self::tuple_element_source_error(true)),
                    Err(_) => return Err(InterpError::MalformedLexicalOperand),
                }
                self.commit_tuple_element_projection(
                    PreparedTupleElementProjectionTarget {
                        continuation_ip,
                        prepared_destination,
                        _thread_bound: core::marker::PhantomData,
                    },
                    output,
                );
                Ok(())
            }
        }
    }

    /// Execute one selected `get_record_elements` batch.
    ///
    /// All destination capacity and both control-flow terminals are prepared
    /// before the sole resident projection. The projection fills unpublished
    /// scratch only after every field exists, so aliases, duplicate
    /// destinations, and a fail branch cannot expose a partial write.
    pub(crate) fn selected_native_record_elements(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        owner: &ExecutionModuleDispatchBorrow,
        fail: Label,
        source: &Operand,
        elements: &[(Operand, Register)],
    ) -> Result<(), InterpError> {
        if fail == Label::NO_FAIL {
            return Err(InterpError::GuardFailedNoBranch);
        }
        let fail_ip = resolve_label(owner.module(), fail)?;
        let continuation_ip = self
            .ip
            .checked_add(1)
            .ok_or(OperandMaterializationFailure::DestinationReservation)?;
        let count = elements.len();
        let mut fields = Vec::new();
        let mut destinations = Vec::new();
        let mut outputs = Vec::new();
        fields
            .try_reserve_exact(count)
            .map_err(|_| OperandMaterializationFailure::DestinationReservation)?;
        destinations
            .try_reserve_exact(count)
            .map_err(|_| OperandMaterializationFailure::DestinationReservation)?;
        outputs
            .try_reserve_exact(count)
            .map_err(|_| OperandMaterializationFailure::DestinationReservation)?;
        if fields.capacity() != count
            || destinations.capacity() != count
            || outputs.capacity() != count
        {
            return Err(OperandMaterializationFailure::DestinationReservation.into());
        }
        for (field, destination) in elements {
            let Operand::Literal(field) = field else {
                return Err(InterpError::MalformedLexicalOperand);
            };
            let ModuleValue::Atom(field) = field.as_ref() else {
                return Err(InterpError::MalformedLexicalOperand);
            };
            fields.push(owner.atom(*field).clone());
            destinations.push((
                *destination,
                self.reserve_operand_destination(*destination)?,
            ));
            outputs.push(self.nil_word);
        }

        let source = match source {
            Operand::Register(Register::X(index)) => {
                let register = *index;
                let index = usize::from(register);
                if let Some(source) = self.x_regs.get(index) {
                    *source
                } else if index < X_REG_COUNT {
                    self.nil_word
                } else {
                    return Err(InterpError::RegisterOutOfBounds {
                        reg: Register::X(register),
                    });
                }
            }
            Operand::Register(Register::Y(index)) => {
                let register = *index;
                let index = usize::from(register);
                if index >= self.y_top {
                    return Err(InterpError::RegisterOutOfBounds {
                        reg: Register::Y(register),
                    });
                }
                self.y_stack[self.y_top - 1 - index]
            }
            Operand::Literal(_) => return Err(InterpError::MalformedLexicalOperand),
        };
        let matched = terms
            .project_native_record_fields_into(source, &fields, &mut outputs)
            .map_err(|_| InterpError::MalformedLexicalOperand)?;
        if !matched {
            self.ip = fail_ip;
            return Ok(());
        }
        for ((_, prepared), value) in destinations.into_iter().zip(outputs) {
            *self.prepared_operand_destination_slot(prepared) = value;
        }
        self.ip = continuation_ip;
        Ok(())
    }

    /// Execute one selected `get_record_field` transaction.
    ///
    /// The destination and both control-flow outcomes are prepared before one
    /// resident projection. A failed guard branches without mutation. A
    /// raising form enters the existing resident exception transaction only
    /// after the lexical read has ended.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn selected_native_record_field(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: &dreamvm_atom_table::AtomTable,
        owner: &ExecutionModuleDispatchBorrow,
        fail: Label,
        source: &Operand,
        id: &Operand,
        field: &Operand,
        destination: Register,
    ) -> Result<(), InterpError> {
        let fail_ip = if fail == Label::NO_FAIL {
            None
        } else {
            Some(resolve_label(owner.module(), fail)?)
        };
        let continuation_ip = self
            .ip
            .checked_add(1)
            .ok_or(OperandMaterializationFailure::DestinationReservation)?;
        let prepared_destination = self.reserve_operand_destination(destination)?;

        let Operand::Literal(id) = id else {
            return Err(InterpError::MalformedLexicalOperand);
        };
        let identity = match id.as_ref() {
            ModuleValue::Atom(name) => {
                let name = owner.atom(*name).clone();
                if name.atom().as_str() == "_" {
                    dreamvm_term::RegionSetNativeRecordFieldIdentity::Any
                } else {
                    dreamvm_term::RegionSetNativeRecordFieldIdentity::Local(name)
                }
            }
            ModuleValue::Image(index) => match owner.module().literal_image.get(*index) {
                Some(PortableModuleTermRef::Etf(erly_etf::Term::Tuple(pair)))
                    if pair.len() == 2 =>
                {
                    match (&pair[0], &pair[1]) {
                        (erly_etf::Term::Atom(module), erly_etf::Term::Atom(name)) => {
                            dreamvm_term::RegionSetNativeRecordFieldIdentity::External {
                                module: atom_table
                                    .by_name(module.as_str())
                                    .ok_or(InterpError::MalformedLexicalOperand)?,
                                name: atom_table
                                    .by_name(name.as_str())
                                    .ok_or(InterpError::MalformedLexicalOperand)?,
                            }
                        }
                        _ => return Err(InterpError::MalformedLexicalOperand),
                    }
                }
                _ => return Err(InterpError::MalformedLexicalOperand),
            },
            ModuleValue::Small(_) | ModuleValue::Nil => {
                return Err(InterpError::MalformedLexicalOperand);
            }
        };
        let Operand::Literal(field) = field else {
            return Err(InterpError::MalformedLexicalOperand);
        };
        let ModuleValue::Atom(field) = field.as_ref() else {
            return Err(InterpError::MalformedLexicalOperand);
        };
        let field = owner.atom(*field).clone();
        let source_word = match source {
            Operand::Register(Register::X(index)) => {
                let register = *index;
                let index = usize::from(register);
                if let Some(source) = self.x_regs.get(index) {
                    *source
                } else if index < X_REG_COUNT {
                    self.nil_word
                } else {
                    return Err(InterpError::RegisterOutOfBounds {
                        reg: Register::X(register),
                    });
                }
            }
            Operand::Register(Register::Y(index)) => {
                let register = *index;
                let index = usize::from(register);
                if index >= self.y_top {
                    return Err(InterpError::RegisterOutOfBounds {
                        reg: Register::Y(register),
                    });
                }
                self.y_stack[self.y_top - 1 - index]
            }
            Operand::Literal(_) => return Err(InterpError::MalformedLexicalOperand),
        };
        let mut output = self.nil_word;
        let projection = terms
            .project_native_record_field_into(source_word, &identity, &field, &mut output)
            .map_err(|_| InterpError::MalformedLexicalOperand)?;
        match projection {
            dreamvm_term::RegionSetNativeRecordFieldProjection::Matched => {
                *self.prepared_operand_destination_slot(prepared_destination) = output;
                self.ip = continuation_ip;
                Ok(())
            }
            dreamvm_term::RegionSetNativeRecordFieldProjection::BadRecord => {
                if let Some(fail_ip) = fail_ip {
                    self.ip = fail_ip;
                    return Ok(());
                }
                Err(self
                    .request_tagged_operand_error_materialization(
                        source,
                        owner.shared(),
                        "badrecord",
                    )
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
            }
            dreamvm_term::RegionSetNativeRecordFieldProjection::Missing { module, name } => {
                if let Some(fail_ip) = fail_ip {
                    self.ip = fail_ip;
                    return Ok(());
                }
                Err(self
                    .request_native_record_field_error_materialization(
                        module.atom().clone(),
                        name.atom().clone(),
                        field.atom().clone(),
                    )
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
            }
        }
    }

    /// Prepare one selected shallow tuple update without exporting words.
    ///
    /// Coordinate storage allocation and canonicalization complete before the
    /// lexical shape read. The request retains exact register and activated
    /// coordinates plus a checked scalar recipe. The consumer prepares and
    /// validates its source-free build plan before any installation effect.
    pub(crate) fn selected_update_record_materialization(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        owner: ExecutionModuleDispatchBorrow,
        arity: usize,
        source: &Operand,
        destination: Register,
        updates: &[(u32, Operand)],
    ) -> Result<(), InterpError> {
        #[derive(Clone, Copy)]
        enum Coordinate {
            Register(usize),
            Activated(usize),
        }

        let prepared_destination = self.reserve_operand_destination(destination)?;
        let continuation_ip = self
            .ip
            .checked_add(1)
            .ok_or(UpdateRecordMaterializationFailure::DestinationReservation)?;
        let input_count = updates
            .len()
            .checked_add(1)
            .ok_or(UpdateRecordMaterializationFailure::Allocation)?;
        let mut coordinates = Vec::new();
        coordinates
            .try_reserve_exact(input_count)
            .map_err(|_| UpdateRecordMaterializationFailure::Allocation)?;
        if coordinates.capacity() != input_count {
            return Err(UpdateRecordMaterializationFailure::Allocation.into());
        }
        let mut registers = Vec::new();
        registers
            .try_reserve_exact(input_count)
            .map_err(|_| UpdateRecordMaterializationFailure::Allocation)?;
        let mut activated = Vec::new();
        activated
            .try_reserve_exact(input_count)
            .map_err(|_| UpdateRecordMaterializationFailure::Allocation)?;
        let mut push_coordinate = |operand: &Operand| {
            let coordinate = match operand {
                Operand::Register(register) => {
                    let index = registers
                        .iter()
                        .position(|candidate| candidate == register)
                        .unwrap_or_else(|| {
                            let index = registers.len();
                            registers.push(*register);
                            index
                        });
                    Coordinate::Register(index)
                }
                Operand::Literal(value) => {
                    let index = activated
                        .iter()
                        .position(|candidate: &ResidentActivatedOperandCoordinate| {
                            matches!(candidate, ResidentActivatedOperandCoordinate::Literal { owner: ResidentActivatedOperandOwner::Execution, value: candidate } if *candidate == **value)
                        })
                        .unwrap_or_else(|| {
                            let index = activated.len();
                            activated.push(ResidentActivatedOperandCoordinate::Literal {
                                owner: ResidentActivatedOperandOwner::Execution,
                                value: **value,
                            });
                            index
                        });
                    Coordinate::Activated(index)
                }
            };
            coordinates.push(coordinate);
        };
        push_coordinate(source);
        for (_, value) in updates {
            push_coordinate(value);
        }

        let ordinal = |coordinate: Coordinate| match coordinate {
            Coordinate::Register(index) => Some(index),
            Coordinate::Activated(index) => registers.len().checked_add(index),
        };
        let source_ordinal =
            ordinal(coordinates[0]).ok_or(UpdateRecordMaterializationFailure::Allocation)?;
        let mut recipe_updates = Vec::new();
        recipe_updates
            .try_reserve_exact(updates.len())
            .map_err(|_| UpdateRecordMaterializationFailure::Allocation)?;
        if recipe_updates.capacity() != updates.len() {
            return Err(UpdateRecordMaterializationFailure::Allocation.into());
        }
        for ((offset, _), coordinate) in updates.iter().zip(&coordinates[1..]) {
            let Some(field) = usize::try_from(*offset)
                .ok()
                .and_then(|offset| offset.checked_sub(1))
                .filter(|field| *field < arity)
            else {
                return Err(self
                    .request_error_atom_materialization("badarg")
                    .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
            };
            let value =
                ordinal(*coordinate).ok_or(UpdateRecordMaterializationFailure::Allocation)?;
            recipe_updates.push((field, value));
        }
        let local_root_count = registers
            .len()
            .checked_add(activated.len())
            .ok_or(UpdateRecordMaterializationFailure::Allocation)?;
        let registers = registers.into_boxed_slice();
        let activated = activated.into_boxed_slice();
        let recipe = UpdateRecordBuildRecipe {
            arity,
            source: source_ordinal,
            updates: recipe_updates.into_boxed_slice(),
            local_root_count,
        };

        let source_matches =
            with_lexical_operand(source, self, owner.activated_module(), terms, |term| {
                term.tuple_arity()
                    .map(|observed| observed == Some(arity))
                    .map_err(|_| InterpError::MalformedLexicalOperand)
            })?;
        if !source_matches {
            return Err(self
                .request_error_atom_materialization("badarg")
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
        }

        Err(InterpError::UpdateRecordMaterializationRequested {
            request: UpdateRecordMaterializationRequest {
                resume_ip: self.ip,
                continuation_ip,
                destination,
                prepared_destination,
                owner,
                registers,
                activated,
                recipe,
                _thread_bound: core::marker::PhantomData,
            },
        })
    }
}
