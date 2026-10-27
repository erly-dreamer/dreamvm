//! Resident writable-binary construction.

use crate::*;

/// One admitted `bs_create_bin` operand after entry-time register snapshot.
pub(crate) enum ResidentWritableOperandLocus {
    /// Holder-root ordinal rewritten by every stopped owner replacement.
    Resident(usize),
    /// Exact immutable operand position under the retained instruction owner.
    Activated,
}

pub(crate) fn visit_resident_writable_segment_operands(
    segment: &BsConstructSegment,
    mut visit: impl FnMut(&Operand),
) {
    match segment {
        BsConstructSegment::Integer { size, value, .. }
        | BsConstructSegment::Float { size, value, .. } => {
            visit(size);
            visit(value);
        }
        BsConstructSegment::Binary { size, value, .. } => {
            if let Some(size) = size {
                visit(size);
            }
            visit(value);
        }
        BsConstructSegment::Utf8 { value, .. }
        | BsConstructSegment::Utf16 { value, .. }
        | BsConstructSegment::Utf32 { value, .. }
        | BsConstructSegment::Append { value, .. } => visit(value),
        BsConstructSegment::String { .. } => {}
    }
}

/// One deferred post-sizing segment failure with its exact offender locus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResidentWritableBuildFailure {
    pub(crate) segment: usize,
    pub(crate) type_atom: &'static str,
    pub(crate) error_atom: &'static str,
    pub(crate) offender: ResidentWritableFailureOffender,
    pub(crate) system_limit: bool,
}

/// EEP-54 offender source retained after an irreversible append.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentWritableFailureOffender {
    /// Arbitrary resident or activated operand retained by the holder.
    Operand(usize),
    /// Allocation-free resolved scalar such as an invalid float width.
    ResolvedSmall(i64),
}

/// Exact continuation stage for one selected writable construction.
pub(crate) enum ResidentWritableConstructionStage {
    /// Entry-time destinations and operands are retained, with no heap effect.
    Admitted,
    /// Sizing or source validation failed before any writable effect.
    PreAppendFailure {
        failure: ResidentWritableBuildFailure,
    },
    /// Sizing and exact host capacity are complete; no put has been run.
    SizedReady {
        leading_append: WritableConstructionLeadingAppend,
        source_bits: u64,
        tail_bits: u64,
        placeholder: Option<OwnedBitstringBytes>,
        builder: BinaryBuilder,
        resolved_bits: Vec<Option<usize>>,
        next_segment: usize,
        next_operand: usize,
        phase_one_copied_bits: u64,
    },
    /// Phase one committed writer state and copied-bit charge exactly once.
    PostAppend {
        source_bits: u64,
        tail_bits: u64,
        builder: BinaryBuilder,
        resolved_bits: Vec<Option<usize>>,
        next_segment: usize,
        next_operand: usize,
        finish: WritableConstructionFinishDisposition,
        retirement_incident: bool,
    },
    /// Ordered puts and writer finalization completed once. The same rooted
    /// writer retains the small immutable payload until destination installation.
    FreshInline,
    /// One ordered put rejected after phase one; no put may replay.
    PostAppendFailure {
        failure: ResidentWritableBuildFailure,
    },
}

/// Publication law selected by the irreversible writable phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WritableConstructionFinishDisposition {
    /// Checked zero append returns the exact source after later validators.
    CheckedZeroIdentity,
    /// Append or private-zero construction publishes the current writer.
    ActiveWriter,
    /// Ordinary fresh construction retires its temporary exact-capacity writer.
    FreshOrdinary,
}

/// Exact leading-append authority carried across the scheduler boundary.
///
/// `None` is an ordinary fresh construction, not an append with an empty
/// source. Activated append sources are immutable under the retained
/// instruction owner, while resident sources name one holder-local root that
/// the scheduler translates through the writable root category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WritableConstructionLeadingAppend {
    None,
    Resident {
        source_root_ordinal: usize,
        mode: RegionSetWritableAppendMode,
    },
    Activated {
        mode: RegionSetWritableAppendMode,
    },
}

/// Complete resident authority for one selected writable construction.
pub(crate) struct ResidentWritableConstructionHolder {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) fail: Label,
    pub(crate) destination: Register,
    pub(crate) dst: ResidentOperandDestination,
    pub(crate) live: usize,
    pub(crate) utf_sizing: dispatch::binary::OtpUtfSizingContext,
    pub(crate) destination_root_ordinal: usize,
    pub(crate) operands: Box<[ResidentWritableOperandLocus]>,
    pub(crate) roots: Box<[ProcessWord]>,
    pub(crate) phase_one_writer: ProcessWord,
    pub(crate) stage: ResidentWritableConstructionStage,
}

/// Reversible phase-one payload and scalar coordinates for one writable build.
#[doc(hidden)]
#[must_use = "phase one must commit or restore its exact placeholder"]
pub struct WritableConstructionPhaseOne {
    pub leading_append: WritableConstructionLeadingAppend,
    pub activated_source: Option<WritableConstructionActivatedSource>,
    pub source_bits: u64,
    pub tail_bits: u64,
    pub placeholder: Option<OwnedBitstringBytes>,
    pub phase_one_copied_bits: u64,
    pub finish: WritableConstructionFinishDisposition,
}

/// Exact immutable activated append source retained across phase one.
#[doc(hidden)]
pub struct WritableConstructionActivatedSource {
    owner: ExecutionModuleDispatchBorrow,
    pub(crate) value: ModuleValue,
}

/// Outcome of the reversible writable sizing and source-validation pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WritableConstructionPreparation {
    Ready,
    /// Phase one and every put already completed; only inline publication remains.
    FinalizationReady,
    SemanticFailure,
}

/// Terminal reached by one non-yielding postappend pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WritableConstructionPostAppendOutcome {
    Installed,
    /// The original completed source requires canonical inline installation.
    FreshInlineReady,
    Branched,
    ExceptionRequired,
}

impl WritableConstructionActivatedSource {
    /// Prepare this one qualified owner role under the withdrawn run lease.
    ///
    /// # Errors
    ///
    /// Returns a storage refusal or rejects activated-image coordinates that
    /// do not belong to the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        let coordinates = [ResidentActivatedOperandCoordinate::Literal {
            owner: ResidentActivatedOperandOwner::Execution,
            value: self.value,
        }];
        prepare_resident_module_literal_batch(&self.owner, None, coordinates.iter().copied(), lease)
    }
}

/// One-shot destination for the committed unpublished writable writer.
#[doc(hidden)]
#[must_use = "a committed writable writer must publish into its holder"]
pub struct WritableConstructionBuildResultPartition<'slot> {
    slot: &'slot mut ProcessWord,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl WritableConstructionBuildResultPartition<'_> {
    /// Publish one committed writer without exposing its execution word.
    pub fn publish(self, result: dreamvm_gc::ProcessBuiltTerm) {
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(self.slot);
        drop(literal_area_admissions);
    }
}

/// Rootless one-shot request for the scheduler-owned writable settlement.
#[doc(hidden)]
#[must_use = "a writable construction request must settle or retire"]
pub struct WritableConstructionSettlementRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) live: usize,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Rootless scheduler request for one `bs_init_writable` accumulator.
///
/// The scalar capacity is frozen while X0 is lent lexically. No execution
/// word or mutable binary authority leaves the interpreter. The scheduler
/// retains the exact initialized register extents so every allocation retry
/// repeats under the same complete running inventory.
#[doc(hidden)]
#[must_use = "a writable initialization request must publish or terminate"]
pub struct WritableInitializationRequest {
    pub(crate) resume_ip: usize,
    pub(crate) capacity: usize,
    pub(crate) x_extent: usize,
    pub(crate) y_extent: usize,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl core::fmt::Debug for WritableInitializationRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("WritableInitializationRequest")
            .field("resume_ip", &self.resume_ip)
            .field("capacity", &self.capacity)
            .field("x_extent", &self.x_extent)
            .field("y_extent", &self.y_extent)
            .finish()
    }
}

impl WritableInitializationRequest {
    /// Exact allocation hint after OTP i60 classification.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Complete initialized X-register extent at opcode admission.
    #[must_use]
    pub const fn x_extent(&self) -> usize {
        self.x_extent
    }

    /// Complete initialized Y-stack extent at opcode admission.
    #[must_use]
    pub const fn y_extent(&self) -> usize {
        self.y_extent
    }
}

/// Failure of one selected `bs_init_writable` heap transaction.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[doc(hidden)]
pub enum WritableInitializationFailure {
    #[error("stale writable initialization request")]
    StaleRequest,
    #[error("writable initialization allocation failed")]
    Allocation,
    #[error("writable initialization root inventory rejected")]
    RootInventory,
    #[error("writable initialization heap install rejected")]
    HeapInstall,
}

impl core::fmt::Debug for WritableConstructionSettlementRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("WritableConstructionSettlementRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("live", &self.live)
            .finish()
    }
}

impl WritableConstructionSettlementRequest {
    /// Exact OTP live X prefix retained by this instruction.
    #[doc(hidden)]
    #[must_use]
    pub const fn live(&self) -> usize {
        self.live
    }
}

/// Failure of one selected writable construction settlement.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[doc(hidden)]
pub enum WritableConstructionSettlementFailure {
    #[error("writable construction waits for the original encode read claim")]
    EncodeFenced,
    #[error("stale writable construction request")]
    StaleRequest,
    #[error("writable construction admission allocation failed")]
    Allocation,
    #[error("writable construction root inventory rejected")]
    RootInventory,
    #[error("writable construction heap install rejected")]
    HeapInstall,
    #[error("writable construction postcommit invariant failed")]
    PostcommitInvariant,
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    /// Retire one exact writable construction that cannot reach a scheduler.
    ///
    /// Inline apply uses this terminal before translating scheduler control to
    /// `inline_apply_suspended`. Dropping the holder retires every operand root,
    /// move-only host payload, and any unpublished postappend writer together.
    #[doc(hidden)]
    pub fn abort_writable_construction_settlement(
        &mut self,
        request: WritableConstructionSettlementRequest,
    ) -> Result<(), WritableConstructionSettlementFailure> {
        let holder = self
            .resident_writable_construction
            .as_ref()
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || self.ip != request.resume_ip
        {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        let destination = holder.dst;
        let restored = holder
            .roots
            .get(holder.destination_root_ordinal)
            .copied()
            .ok_or(WritableConstructionSettlementFailure::PostcommitInvariant)?;
        *self.prepared_operand_destination_slot(destination) = restored;
        self.resident_writable_construction = None;
        Ok(())
    }

    /// Validate one rootless `bs_init_writable` request before heap mutation.
    #[doc(hidden)]
    pub fn prepare_writable_initialization(
        &self,
        request: &WritableInitializationRequest,
    ) -> Result<(), WritableInitializationFailure> {
        if self.ip != request.resume_ip
            || self.x_regs.len() != request.x_extent
            || self.y_top != request.y_extent
            || self.x_regs.is_empty()
        {
            return Err(WritableInitializationFailure::StaleRequest);
        }
        Ok(())
    }

    /// Publish the installed accumulator into X0 and advance exactly once.
    #[doc(hidden)]
    pub fn finish_writable_initialization(
        &mut self,
        request: WritableInitializationRequest,
        result: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), WritableInitializationFailure> {
        self.prepare_writable_initialization(&request)?;
        let next_ip = self
            .ip
            .checked_add(1)
            .ok_or(WritableInitializationFailure::HeapInstall)?;
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(&mut self.x_regs[0]);
        self.ip = next_ip;
        drop(literal_area_admissions);
        Ok(())
    }

    /// Select the catchable OTP `system_limit` terminal for an oversized hint.
    #[doc(hidden)]
    pub fn request_writable_initialization_system_limit(
        &mut self,
        request: &WritableInitializationRequest,
    ) -> Result<InterpError, WritableInitializationFailure> {
        self.prepare_writable_initialization(request)?;
        let requested =
            self.request_system_limit_materialization()
                .map_err(|failure| match failure {
                    ResidentExceptionMaterializationFailure::BuildPlan => {
                        WritableInitializationFailure::Allocation
                    }
                    _ => WritableInitializationFailure::HeapInstall,
                })?;
        let InterpError::ResidentExceptionMaterializationRequested { mut request } = requested
        else {
            return Err(WritableInitializationFailure::HeapInstall);
        };
        let pending = self
            .pending_resident_exception_materialization
            .as_mut()
            .ok_or(WritableInitializationFailure::HeapInstall)?;
        if pending.generation != request.generation
            || pending.retry_writable_initialization
            || pending.retire_writable_construction.is_some()
        {
            return Err(WritableInitializationFailure::HeapInstall);
        }
        pending.retry_writable_initialization = true;
        request.retry_writable_initialization = true;
        Ok(InterpError::ResidentExceptionMaterializationRequested { request })
    }

    /// Complete the reversible sizing pass for one exact writable request.
    #[doc(hidden)]
    pub fn prepare_writable_construction_settlement(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        request: &WritableConstructionSettlementRequest,
    ) -> Result<WritableConstructionPreparation, WritableConstructionSettlementFailure> {
        dispatch::binary::prepare_selected_writable_construction(self, terms, request)
    }

    /// Take the exact phase-one payload while retaining every later put root.
    #[doc(hidden)]
    pub fn take_writable_construction_phase_one(
        &mut self,
        request: &WritableConstructionSettlementRequest,
    ) -> Result<WritableConstructionPhaseOne, WritableConstructionSettlementFailure> {
        let holder = self
            .resident_writable_construction
            .as_mut()
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || self.ip != request.resume_ip
        {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        let ResidentWritableConstructionStage::SizedReady {
            leading_append,
            source_bits,
            tail_bits,
            placeholder,
            phase_one_copied_bits,
            ..
        } = &mut holder.stage
        else {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        };
        let payload = placeholder
            .take()
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
        let finish = match *leading_append {
            WritableConstructionLeadingAppend::None => {
                WritableConstructionFinishDisposition::FreshOrdinary
            }
            WritableConstructionLeadingAppend::Resident { mode, .. }
            | WritableConstructionLeadingAppend::Activated { mode } => {
                if mode == RegionSetWritableAppendMode::Checked && *tail_bits == 0 {
                    WritableConstructionFinishDisposition::CheckedZeroIdentity
                } else {
                    WritableConstructionFinishDisposition::ActiveWriter
                }
            }
        };
        let activated_source = match *leading_append {
            WritableConstructionLeadingAppend::Activated { .. } => {
                let dreamvm_ir::Instruction::BsCreateBin { segments, .. } = holder
                    .owner
                    .module()
                    .instructions
                    .get(holder.resume_ip)
                    .ok_or(WritableConstructionSettlementFailure::StaleRequest)?
                else {
                    return Err(WritableConstructionSettlementFailure::StaleRequest);
                };
                let Some(BsConstructSegment::Append {
                    value: Operand::Literal(value),
                    ..
                }) = segments.first()
                else {
                    return Err(WritableConstructionSettlementFailure::StaleRequest);
                };
                Some(WritableConstructionActivatedSource {
                    owner: holder.owner.shared_dispatch_borrow(),
                    value: **value,
                })
            }
            WritableConstructionLeadingAppend::None
            | WritableConstructionLeadingAppend::Resident { .. } => None,
        };
        Ok(WritableConstructionPhaseOne {
            leading_append: *leading_append,
            activated_source,
            source_bits: *source_bits,
            tail_bits: *tail_bits,
            placeholder: Some(payload),
            phase_one_copied_bits: *phase_one_copied_bits,
            finish,
        })
    }

    /// Pin the exact retained resident append source while its payload is loaned.
    ///
    /// # Errors
    ///
    /// Returns a stale request, allocation or heap qualification failure
    /// without changing the retained writable holder.
    #[doc(hidden)]
    pub fn pin_writable_construction_append_source(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        request: &WritableConstructionSettlementRequest,
        source_root_ordinal: usize,
    ) -> Result<dreamvm_term::RegionSetPinnedTerm, WritableConstructionSettlementFailure> {
        use WritableConstructionSettlementFailure as Failure;
        let holder = self
            .resident_writable_construction
            .as_ref()
            .ok_or(Failure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || self.ip != request.resume_ip
        {
            return Err(Failure::StaleRequest);
        }
        let ResidentWritableConstructionStage::SizedReady {
            leading_append,
            placeholder,
            ..
        } = &holder.stage
        else {
            return Err(Failure::StaleRequest);
        };
        if placeholder.is_some()
            || !matches!(leading_append,
            WritableConstructionLeadingAppend::Resident { source_root_ordinal: expected, .. } if *expected == source_root_ordinal)
        {
            return Err(Failure::StaleRequest);
        }
        let source = *holder
            .roots
            .get(source_root_ordinal)
            .ok_or(Failure::StaleRequest)?;
        scope
            .with_term_ref(source, |source| {
                dreamvm_gc::ProcessTermScope::pin_term_ref(&source)
            })
            .map_err(|_| Failure::HeapInstall)?
            .map_err(|failure| match failure {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => Failure::Allocation,
                _ => Failure::HeapInstall,
            })
    }

    /// Restore one uncommitted phase-one payload for unchanged-IP retry.
    #[doc(hidden)]
    pub fn restore_writable_construction_phase_one(
        &mut self,
        request: &WritableConstructionSettlementRequest,
        mut phase_one: WritableConstructionPhaseOne,
    ) -> Result<(), WritableConstructionSettlementFailure> {
        let holder = self
            .resident_writable_construction
            .as_mut()
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || self.ip != request.resume_ip
        {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        let ResidentWritableConstructionStage::SizedReady { placeholder, .. } = &mut holder.stage
        else {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        };
        if placeholder.is_some() {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        *placeholder = phase_one.placeholder.take();
        if placeholder.is_none() {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        Ok(())
    }

    /// Convert a lower resident-append limit rejection into the exact
    /// pre-effect BEAM semantic terminal.
    ///
    /// The lower transaction has already returned the unconsumed tail and
    /// left every root unchanged. This transition therefore occurs only
    /// after [`Self::restore_writable_construction_phase_one`] has restored
    /// the reversible payload.
    #[doc(hidden)]
    pub fn record_writable_append_system_limit(
        &mut self,
        request: &WritableConstructionSettlementRequest,
    ) -> Result<(), WritableConstructionSettlementFailure> {
        let holder = self
            .resident_writable_construction
            .as_mut()
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || self.ip != request.resume_ip
            || !matches!(
                holder.stage,
                ResidentWritableConstructionStage::SizedReady {
                    leading_append: WritableConstructionLeadingAppend::Resident { .. },
                    placeholder: Some(_),
                    ..
                }
            )
        {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        let dreamvm_ir::Instruction::BsCreateBin { segments, .. } = holder
            .owner
            .module()
            .instructions
            .get(holder.resume_ip)
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?
        else {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        };
        let Some(BsConstructSegment::Append { seg, .. }) = segments.first() else {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        };
        holder.stage = ResidentWritableConstructionStage::PreAppendFailure {
            failure: ResidentWritableBuildFailure {
                segment: *seg as usize,
                type_atom: "binary",
                error_atom: "size",
                offender: ResidentWritableFailureOffender::Operand(0),
                system_limit: true,
            },
        };
        Ok(())
    }

    /// Borrow the sole unpublished writer slot after an irreversible commit.
    #[doc(hidden)]
    pub fn writable_construction_result_partition(
        &mut self,
        request: &WritableConstructionSettlementRequest,
    ) -> Result<WritableConstructionBuildResultPartition<'_>, WritableConstructionSettlementFailure>
    {
        let holder = self
            .resident_writable_construction
            .as_mut()
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || !matches!(
                holder.stage,
                ResidentWritableConstructionStage::SizedReady {
                    placeholder: None,
                    ..
                }
            )
        {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        Ok(WritableConstructionBuildResultPartition {
            slot: &mut holder.phase_one_writer,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Latch phase one, including its exact copied-bit charge, once.
    #[doc(hidden)]
    pub fn commit_writable_construction_phase_one(
        &mut self,
        request: &WritableConstructionSettlementRequest,
        phase_one: WritableConstructionPhaseOne,
        lower_copied_bits: u64,
        retirement_incident: bool,
    ) -> Result<(), WritableConstructionSettlementFailure> {
        let holder = self
            .resident_writable_construction
            .as_mut()
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || phase_one.placeholder.is_some()
            || !matches!(
                holder.stage,
                ResidentWritableConstructionStage::SizedReady {
                    placeholder: None,
                    ..
                }
            )
        {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        let stage = core::mem::replace(
            &mut holder.stage,
            ResidentWritableConstructionStage::Admitted,
        );
        let ResidentWritableConstructionStage::SizedReady {
            source_bits,
            tail_bits,
            builder,
            resolved_bits,
            next_segment,
            next_operand,
            placeholder: None,
            ..
        } = stage
        else {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        };
        holder.stage = ResidentWritableConstructionStage::PostAppend {
            source_bits,
            tail_bits,
            builder,
            resolved_bits,
            next_segment,
            next_operand,
            finish: phase_one.finish,
            retirement_incident,
        };
        let copied_bits = lower_copied_bits
            .checked_add(phase_one.phase_one_copied_bits)
            .ok_or(WritableConstructionSettlementFailure::PostcommitInvariant)?;
        // The successful owner replacement retains the compiler's live X
        // prefix and the holder's detached operand roots. Dead physical slots
        // were excluded from relocation and must not retain old-owner words.
        for slot in self.x_regs.iter_mut().skip(request.live) {
            *slot = self.nil_word;
        }
        dispatch::binary::charge_selected_writable_copy_reductions(self, copied_bits);
        Ok(())
    }

    /// Stream every ordered postappend put and settle its one-shot terminal.
    #[doc(hidden)]
    pub fn finish_writable_construction_postappend(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        request: &WritableConstructionSettlementRequest,
    ) -> Result<WritableConstructionPostAppendOutcome, WritableConstructionSettlementFailure> {
        dispatch::binary::finish_selected_writable_construction(self, terms, request)
    }

    /// Prepare canonical inline output from the exact completed writer root.
    ///
    /// Storage refusal leaves the finalized source and every operand root in
    /// the original holder. Neither phase one nor any ordered put is replayed.
    ///
    /// # Errors
    /// Returns an exact request, projection, or scratch-allocation rejection.
    #[doc(hidden)]
    pub fn fresh_inline_writable_construction_plan(
        &self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        request: &WritableConstructionSettlementRequest,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, WritableConstructionSettlementFailure> {
        use WritableConstructionSettlementFailure as Failure;
        let holder = self
            .resident_writable_construction
            .as_ref()
            .ok_or(Failure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || self.ip != request.resume_ip
            || !matches!(holder.stage, ResidentWritableConstructionStage::FreshInline)
        {
            return Err(Failure::StaleRequest);
        }
        let mut projected = None;
        terms
            .with_term_ref(holder.phase_one_writer, &mut |term| {
                projected = Some(term.prepare_binary_match_source());
            })
            .map_err(|_| Failure::HeapInstall)?;
        let source = projected
            .ok_or(Failure::HeapInstall)?
            .map_err(|error| match error {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => Failure::Allocation,
                _ => Failure::HeapInstall,
            })?
            .ok_or(Failure::HeapInstall)?;
        let bits = source.bit_end();
        dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.binary_match_value(
                &source,
                &dreamvm_term::PreparedResidentBinaryMatchValue::Binary {
                    bit_start: 0,
                    bit_len: bits,
                },
            )?;
            builder.select_result(value)
        })
        .map_err(|error| match error {
            dreamvm_term::RegionSetTermBuildRejection::Allocation => Failure::Allocation,
            _ => Failure::HeapInstall,
        })
    }

    /// Borrow the current writer word for the exact completed inline request.
    ///
    /// # Errors
    /// Returns a stale-request rejection if the original holder or stage changed.
    #[doc(hidden)]
    pub fn fresh_inline_writable_construction_writer(
        &self,
        request: &WritableConstructionSettlementRequest,
    ) -> Result<ProcessWord, WritableConstructionSettlementFailure> {
        let holder = self
            .resident_writable_construction
            .as_ref()
            .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || self.ip != request.resume_ip
            || !matches!(holder.stage, ResidentWritableConstructionStage::FreshInline)
        {
            return Err(WritableConstructionSettlementFailure::StaleRequest);
        }
        self.ip
            .checked_add(1)
            .ok_or(WritableConstructionSettlementFailure::PostcommitInvariant)?;
        Ok(holder.phase_one_writer)
    }

    /// Publish an installed inline output and retire the original construction.
    ///
    /// # Errors
    /// Rejects a stale original site or a non-finalized construction stage.
    #[doc(hidden)]
    pub fn finish_fresh_inline_writable_construction(
        &mut self,
        request: &WritableConstructionSettlementRequest,
        result: ProcessWord,
    ) -> Result<(), WritableConstructionSettlementFailure> {
        use WritableConstructionSettlementFailure as Failure;
        let holder = self
            .resident_writable_construction
            .as_ref()
            .ok_or(Failure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || self.ip != request.resume_ip
            || !matches!(holder.stage, ResidentWritableConstructionStage::FreshInline)
        {
            return Err(Failure::StaleRequest);
        }
        let next_ip = self.ip.checked_add(1).ok_or(Failure::PostcommitInvariant)?;
        let holder = self
            .resident_writable_construction
            .take()
            .ok_or(Failure::StaleRequest)?;
        *self.prepared_operand_destination_slot(holder.dst) = result;
        self.ip = next_ip;
        Ok(())
    }

    /// Prepare the exact EEP-54 terminal retained by a failed writable build.
    ///
    /// The rewritten entry destination is republished before any fallible
    /// exception planning. The failure holder, its unpublished writer, and
    /// every arbitrary offender root remain resident until exception install
    /// succeeds or a terminal containment path explicitly retires them.
    #[doc(hidden)]
    pub fn request_writable_construction_exception_materialization(
        &mut self,
        request: &WritableConstructionSettlementRequest,
    ) -> Result<InterpError, WritableConstructionSettlementFailure> {
        let (generation, failure, destination, restored_destination, selection) = {
            let holder = self
                .resident_writable_construction
                .as_ref()
                .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
            if holder.generation != request.generation
                || holder.resume_ip != request.resume_ip
                || holder.live != request.live
                || holder.fail != Label::NO_FAIL
                || self.ip != request.resume_ip
            {
                return Err(WritableConstructionSettlementFailure::StaleRequest);
            }
            let failure = match holder.stage {
                ResidentWritableConstructionStage::PreAppendFailure { failure }
                | ResidentWritableConstructionStage::PostAppendFailure { failure } => failure,
                _ => return Err(WritableConstructionSettlementFailure::StaleRequest),
            };
            let restored_destination =
                holder
                    .roots
                    .get(holder.destination_root_ordinal)
                    .copied()
                    .ok_or(WritableConstructionSettlementFailure::PostcommitInvariant)?;
            let selection = match failure.offender {
                ResidentWritableFailureOffender::ResolvedSmall(value) => (
                    ResidentExceptionRootSelection::writable_construction_resolved(
                        holder.generation,
                    ),
                    0,
                    Some(value),
                ),
                ResidentWritableFailureOffender::Operand(index) => {
                    match holder.operands.get(index) {
                        Some(ResidentWritableOperandLocus::Resident(root_ordinal)) => (
                            ResidentExceptionRootSelection::writable_construction_root(
                                holder.generation,
                                *root_ordinal,
                            ),
                            1,
                            None,
                        ),
                        Some(ResidentWritableOperandLocus::Activated) => {
                            let dreamvm_ir::Instruction::BsCreateBin { segments, .. } = holder
                                .owner
                                .module()
                                .instructions
                                .get(holder.resume_ip)
                                .ok_or(WritableConstructionSettlementFailure::StaleRequest)?
                            else {
                                return Err(WritableConstructionSettlementFailure::StaleRequest);
                            };
                            let mut operand_ordinal = 0usize;
                            let mut activated = None;
                            for segment in segments {
                                visit_resident_writable_segment_operands(segment, |operand| {
                                    if operand_ordinal == index {
                                        activated = match operand {
                                            Operand::Literal(value) => Some(**value),
                                            Operand::Register(_) => None,
                                        };
                                    }
                                    operand_ordinal = operand_ordinal.saturating_add(1);
                                });
                            }
                            let value = activated
                                .ok_or(WritableConstructionSettlementFailure::StaleRequest)?;
                            (
                                ResidentExceptionRootSelection::writable_construction_activated(
                                    holder.generation,
                                    holder.owner.shared_dispatch_borrow(),
                                    value,
                                ),
                                1,
                                None,
                            )
                        }
                        None => return Err(WritableConstructionSettlementFailure::StaleRequest),
                    }
                }
            };
            (
                holder.generation,
                failure,
                holder.dst,
                restored_destination,
                selection,
            )
        };

        *self.prepared_operand_destination_slot(destination) = restored_destination;

        let (roots, root_count, resolved_small) = selection;
        let segment = i64::try_from(failure.segment)
            .map_err(|_| WritableConstructionSettlementFailure::PostcommitInvariant)?;
        let plan = PreparedTermBuildPlan::build(root_count, move |builder, root_cohort| {
            let offender = match resolved_small {
                Some(value) => builder.small(value)?,
                None => builder.existing(
                    root_cohort
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?,
            };
            let reason = builder.atom(Atom::known(if failure.system_limit {
                "system_limit"
            } else {
                "badarg"
            }))?;
            let segment = builder.small(segment)?;
            let type_atom = builder.atom(Atom::known(failure.type_atom))?;
            let error_atom = builder.atom(Atom::known(failure.error_atom))?;
            let cause = builder.tuple(&[segment, type_atom, error_atom, offender])?;
            let format = builder.atom(Atom::known("format_bs_fail"))?;
            let module = builder.atom(Atom::known("erl_erts_errors"))?;
            let error_info = builder.ordered_atom_map(&[
                (Atom::known("cause"), cause),
                (Atom::known("function"), format),
                (Atom::known("module"), module),
            ])?;
            let roles = builder.tuple(&[reason, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|failure| match failure {
            RegionSetTermBuildRejection::Allocation => {
                WritableConstructionSettlementFailure::Allocation
            }
            _ => WritableConstructionSettlementFailure::HeapInstall,
        })?;
        debug_assert_eq!(roots.writable_construction_generation(), Some(generation));
        self.request_resident_exception_materialization(
            roots,
            plan,
            ResidentExceptionInstallMetadata::binary_construction_failure(failure.system_limit),
        )
        .map_err(|_| WritableConstructionSettlementFailure::HeapInstall)
    }

    pub(crate) fn publish_prepared_operand(
        &mut self,
        source: PreparedOperand,
        destination: Register,
    ) -> Result<(), InterpError> {
        match source {
            PreparedOperand::Register(Register::X(index)) => {
                let value = self.x_regs[usize::from(index)];
                self.write_process_word(destination, value)?;
            }
            PreparedOperand::Register(Register::Y(index)) => {
                let value = self.y_stack[self.y_top - 1 - usize::from(index)];
                self.write_process_word(destination, value)?;
            }
            PreparedOperand::UnwrittenX => {
                self.write_process_word(destination, self.nil_word)?;
            }
            PreparedOperand::Resident { generation } => {
                let holder = self
                    .resident_operand
                    .take()
                    .expect("a prepared resident operand retains its ready holder");
                assert_eq!(holder.generation, generation);
                assert!(holder.ready);
                assert_eq!(holder.values.len(), 1);
                let value = holder.values[0];
                match holder.destination {
                    ResidentOperandDestination::X {
                        index,
                        required_len,
                    } => {
                        assert!(
                            matches!(destination, Register::X(candidate) if usize::from(candidate) == index)
                        );
                        assert_eq!(required_len, index + 1);
                        assert!(self.x_regs.capacity() >= required_len);
                        if self.x_regs.len() < required_len {
                            self.x_regs.resize(required_len, self.nil_word);
                        }
                        self.x_regs[index] = value;
                    }
                    ResidentOperandDestination::Y { physical_index } => {
                        assert!(
                            matches!(destination, Register::Y(candidate) if self.y_top - 1 - usize::from(candidate) == physical_index)
                        );
                        self.y_stack[physical_index] = value;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate_resident_operand_request(
        &self,
        request: &OperandMaterializationRequest,
    ) -> Result<(), OperandMaterializationFailure> {
        let holder = self
            .resident_operand
            .as_ref()
            .ok_or(OperandMaterializationFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.plan != request.plan
            || holder.destination != request.destination
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.ready
            || holder.values.len() != 1
        {
            return Err(OperandMaterializationFailure::StaleRequest);
        }
        Ok(())
    }
}
