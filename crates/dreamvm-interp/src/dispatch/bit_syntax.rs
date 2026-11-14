//! Bit-syntax opcode handlers on the dispatcher.

use crate::*;

/// Source-free original BsMatch coordinates for same-slot settlement.
#[doc(hidden)]
#[derive(Debug)]
pub struct ResidentBinaryMatchRequest {
    pub(crate) generation: Option<core::num::NonZeroU64>,
    pub(crate) resume_ip: usize,
    pub(crate) opcode_debit: Option<u32>,
}

pub(crate) enum ResidentBinaryMatchOperation {
    Start,
    Match {
        instruction_ip: usize,
        opcode_debit: Option<u32>,
    },
    Tail,
    Position,
    SetPosition,
    Skip {
        unit: u32,
    },
    TestTail {
        bits: u64,
    },
    MatchString {
        bits: u32,
        bytes: Box<[u8]>,
    },
    GetBinary {
        unit: u32,
        all: bool,
    },
    GetInteger {
        unit: u32,
        flags: BsFieldFlags,
    },
    GetFloat {
        unit: u32,
        flags: BsFieldFlags,
    },
    GetUtf8,
    SkipUtf8,
    GetUtf16 {
        flags: BsFieldFlags,
    },
    SkipUtf16 {
        flags: BsFieldFlags,
    },
    GetUtf32 {
        flags: BsFieldFlags,
    },
    SkipUtf32 {
        flags: BsFieldFlags,
    },
}

// Canonical admission owns Vec storage.
pub(crate) type BinaryMatchDestinations = Vec<Register>;

/// Outcome of a bounded scalar attempt before its cursor or bank publishes.
pub(crate) enum ScalarMatchEvaluation {
    Matched(usize),
    Mismatch,
    BeforeInstruction,
}

/// Source-free scalar commands prepared once for a bound native site, or on
/// the stack for a fitting interpreted instruction. No value needs Drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarBinaryMatchCommand {
    NeverMatches,
    EnsureAtLeast { size: u64, unit: u32 },
    EnsureExactly { stride: u64 },
    Integer { bits: u64 },
    Eq { bits: u64, value: i64 },
    Skip { stride: u64 },
}

impl ScalarBinaryMatchCommand {
    pub(crate) fn from_ir(command: &BsMatchCommand) -> Option<Self> {
        Some(match command {
            BsMatchCommand::NeverMatches => Self::NeverMatches,
            BsMatchCommand::EnsureAtLeast { size, unit } => Self::EnsureAtLeast {
                size: *size,
                unit: *unit,
            },
            BsMatchCommand::EnsureExactly { stride } => Self::EnsureExactly { stride: *stride },
            BsMatchCommand::Integer {
                flags, size, unit, ..
            } if !flags.signed && !flags.little && !flags.native => Self::Integer {
                bits: size.checked_mul(u64::from(*unit))?,
            },
            BsMatchCommand::Eq { bits, value } => Self::Eq {
                bits: *bits,
                value: *value,
            },
            BsMatchCommand::Skip { stride } => Self::Skip { stride: *stride },
            _ => return None,
        })
    }
}

/// Execute one prepared scalar binary command, returning `Some(outcome)` to
/// short-circuit on mismatch or non-Small fallback.
#[inline]
fn evaluate_scalar_match_command(
    command: ScalarBinaryMatchCommand,
    proof: &dreamvm_term::ExecutionWordProof,
    source: &mut dreamvm_term::ResidentBinaryMatchSource<'_>,
    scratch: &mut [ProcessWord],
    count: &mut usize,
) -> Result<Option<ScalarMatchEvaluation>, ResidentStatelessBifFailure> {
    let matched = match command {
        ScalarBinaryMatchCommand::NeverMatches => false,
        ScalarBinaryMatchCommand::EnsureAtLeast { size, unit } => {
            let remaining = source.bits_remaining();
            remaining >= size && (unit <= 1 || (remaining - size).is_multiple_of(u64::from(unit)))
        }
        ScalarBinaryMatchCommand::EnsureExactly { stride } => source.bits_remaining() == stride,
        ScalarBinaryMatchCommand::Integer { bits } => {
            if *count >= scratch.len() {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
            if bits > source.bits_remaining() {
                false
            } else {
                let Some(value) = source.get_unsigned_small_be(bits) else {
                    // A valid non-Small result is a frontier, not mismatch.
                    return Ok(Some(ScalarMatchEvaluation::BeforeInstruction));
                };
                scratch[*count] = proof
                    .small(value)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                *count += 1;
                true
            }
        }
        ScalarBinaryMatchCommand::Eq { bits, value } => source.match_integer(bits, value),
        ScalarBinaryMatchCommand::Skip { stride } => source.skip(stride),
    };
    if !matched {
        return Ok(Some(ScalarMatchEvaluation::Mismatch));
    }
    Ok(None)
}

/// Evaluate a slice of prepared scalar match commands before committing the cursor.
#[inline]
pub(crate) fn evaluate_scalar_match_slice(
    commands: &[ScalarBinaryMatchCommand],
    expected_values: usize,
    source: &mut dreamvm_term::ResidentBinaryMatchSource<'_>,
    scratch: &mut [ProcessWord],
) -> Result<ScalarMatchEvaluation, ResidentStatelessBifFailure> {
    let proof = dreamvm_term::execution_word_proof();
    if expected_values == 1 && !scratch.is_empty() {
        match commands {
            [
                ScalarBinaryMatchCommand::EnsureAtLeast { size, unit },
                ScalarBinaryMatchCommand::Integer { bits },
            ]
            | [
                ScalarBinaryMatchCommand::EnsureAtLeast { size, unit },
                ScalarBinaryMatchCommand::Integer { bits },
                ScalarBinaryMatchCommand::Skip { .. },
            ] => {
                let remaining = source.bits_remaining();
                if remaining < *size
                    || (*unit > 1 && !(remaining - *size).is_multiple_of(u64::from(*unit)))
                    || *bits > remaining
                {
                    return Ok(ScalarMatchEvaluation::Mismatch);
                }
                let Some(value) = source.get_unsigned_small_be(*bits) else {
                    // A valid non-Small result is a frontier, not mismatch.
                    return Ok(ScalarMatchEvaluation::BeforeInstruction);
                };
                scratch[0] = proof
                    .small(value)
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                if let [_, _, ScalarBinaryMatchCommand::Skip { stride }] = commands
                    && !source.skip(*stride)
                {
                    return Ok(ScalarMatchEvaluation::Mismatch);
                }
                return Ok(ScalarMatchEvaluation::Matched(1));
            }
            _ => {}
        }
    }
    evaluate_scalar_match_slice_general(commands, expected_values, &proof, source, scratch)
}

#[cold]
#[inline(never)]
fn evaluate_scalar_match_slice_general(
    commands: &[ScalarBinaryMatchCommand],
    expected_values: usize,
    proof: &dreamvm_term::ExecutionWordProof,
    source: &mut dreamvm_term::ResidentBinaryMatchSource<'_>,
    scratch: &mut [ProcessWord],
) -> Result<ScalarMatchEvaluation, ResidentStatelessBifFailure> {
    let mut count = 0;
    for &command in commands {
        if let Some(early) =
            evaluate_scalar_match_command(command, proof, source, scratch, &mut count)?
        {
            return Ok(early);
        }
    }
    if count != expected_values {
        return Err(ResidentStatelessBifFailure::Dispatch);
    }
    Ok(ScalarMatchEvaluation::Matched(count))
}

/// Prepare all writes before the source owner commits its original cursor.
pub(crate) fn evaluate_scalar_match_commands(
    commands: impl Iterator<Item = Option<ScalarBinaryMatchCommand>>,
    expected_values: usize,
    source: &mut dreamvm_term::ResidentBinaryMatchSource<'_>,
    scratch: &mut [ProcessWord],
) -> Result<ScalarMatchEvaluation, ResidentStatelessBifFailure> {
    let proof = dreamvm_term::execution_word_proof();
    let mut count = 0;
    for command in commands {
        let command = command.ok_or(ResidentStatelessBifFailure::Dispatch)?;
        if let Some(early) =
            evaluate_scalar_match_command(command, &proof, source, scratch, &mut count)?
        {
            return Ok(early);
        }
    }
    if count != expected_values {
        return Err(ResidentStatelessBifFailure::Dispatch);
    }
    Ok(ScalarMatchEvaluation::Matched(count))
}

pub(crate) struct ResidentBinaryMatchAnswer {
    pub(crate) operation: ResidentBinaryMatchOperation,
    pub(crate) input_count: usize,
    pub(crate) destinations: smallvec::SmallVec<[Register; 4]>,
    pub(crate) cursor_update: Option<u64>,
}

pub(crate) struct EvaluatedResidentBinaryMatch<'source> {
    pub(crate) source: dreamvm_term::ResidentBinaryMatchSource<'source>,
    pub(crate) values: smallvec::SmallVec<[PreparedResidentBinaryMatchValue; 4]>,
    pub(crate) include_context: bool,
}

#[allow(
    clippy::large_enum_variant,
    reason = "binary match preparation transfers its retained plan without another allocation"
)]
pub(crate) enum PreparedResidentBinaryMatchPlan {
    Matched {
        plan: dreamvm_term::PreparedTermBuildCohortPlan,
        cursor_update: Option<u64>,
    },
    Mismatch,
}

pub(crate) fn publish_vm_match_cursor(
    heap: &dreamvm_process::ProcessTermContext<'_>,
    context: ProcessWord,
    position: u64,
) -> Result<(), ResidentStatelessBifFailure> {
    let updated = heap
        .with_term_read_loan(|loan| {
            loan.with_term_ref(context, |term| term.set_binary_match_position(position))
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    if updated {
        Ok(())
    } else {
        Err(ResidentStatelessBifFailure::TerminalInstall)
    }
}

impl ResidentBinaryMatchAnswer {
    fn flags(flags: BsFieldFlags) -> ResidentBinaryMatchFlags {
        ResidentBinaryMatchFlags {
            signed: flags.signed,
            little: flags.little,
            native: flags.native,
        }
    }

    fn fixed_bits(size: u64, unit: u32) -> Option<u64> {
        u64::try_from(u128::from(size) * u128::from(unit)).ok()
    }

    fn dynamic_bits(
        arguments: &[ProcessWord],
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        unit: u32,
    ) -> Result<Option<u64>, ResidentStatelessBifFailure> {
        let mut size = None;
        scope
            .with_term_ref(
                *arguments
                    .get(1)
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                |term| size = term.as_small(),
            )
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
        let Some(size) = size.filter(|size| *size >= 0) else {
            return Ok(None);
        };
        Ok(Self::fixed_bits(size as u64, unit))
    }

    fn source(
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        word: ProcessWord,
    ) -> Result<Option<PreparedResidentBinaryMatchSource>, ResidentStatelessBifFailure> {
        scope
            .with_term_ref(word, |term| term.prepare_binary_match_source())
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)
    }

    pub(crate) fn prepare_plan(
        &self,
        arguments: &[ProcessWord],
        owner: &ExecutionModuleDispatchBorrow,
        resume_ip: usize,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<PreparedResidentBinaryMatchPlan, ResidentStatelessBifFailure> {
        if arguments.len() < self.input_count
            || self.destinations.is_empty()
            || arguments.len() != self.input_count + self.destinations.len()
        {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let source = Self::source(
            scope,
            *arguments
                .first()
                .ok_or(ResidentStatelessBifFailure::Dispatch)?,
        )?;
        self.prepare_plan_from_source(arguments, owner, resume_ip, Some(scope), source)
    }

    fn prepare_plan_from_source(
        &self,
        arguments: &[ProcessWord],
        owner: &ExecutionModuleDispatchBorrow,
        resume_ip: usize,
        scope: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
        source: Option<PreparedResidentBinaryMatchSource>,
    ) -> Result<PreparedResidentBinaryMatchPlan, ResidentStatelessBifFailure> {
        match self.evaluate_from_source(arguments, owner, resume_ip, scope, source)? {
            Some(evaluated) => self.plan_from_evaluation(evaluated),
            None => Ok(PreparedResidentBinaryMatchPlan::Mismatch),
        }
    }

    pub(crate) fn evaluate_from_source<'source>(
        &self,
        arguments: &[ProcessWord],
        owner: &ExecutionModuleDispatchBorrow,
        resume_ip: usize,
        scope: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
        source: Option<dreamvm_term::ResidentBinaryMatchSource<'source>>,
    ) -> Result<Option<EvaluatedResidentBinaryMatch<'source>>, ResidentStatelessBifFailure> {
        if arguments.len() < self.input_count
            || self.destinations.is_empty()
            || arguments.len() != self.input_count + self.destinations.len()
        {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let Some(mut source) = source else {
            return if matches!(self.operation, ResidentBinaryMatchOperation::Start) {
                Ok(None)
            } else {
                Err(ResidentStatelessBifFailure::Dispatch)
            };
        };
        Ok(self
            .evaluate_from_source_ref(arguments, owner, resume_ip, scope, &mut source)?
            .map(|(values, include_context)| EvaluatedResidentBinaryMatch {
                source,
                values,
                include_context,
            }))
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn evaluate_from_source_ref(
        &self,
        arguments: &[ProcessWord],
        owner: &ExecutionModuleDispatchBorrow,
        resume_ip: usize,
        mut scope: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
        source: &mut dreamvm_term::ResidentBinaryMatchSource<'_>,
    ) -> Result<
        Option<(
            smallvec::SmallVec<[PreparedResidentBinaryMatchValue; 4]>,
            bool,
        )>,
        ResidentStatelessBifFailure,
    > {
        if arguments.len() < self.input_count
            || self.destinations.is_empty()
            || arguments.len() != self.input_count + self.destinations.len()
        {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let mut values = smallvec::SmallVec::<[PreparedResidentBinaryMatchValue; 4]>::new();
        values
            .try_reserve_exact(self.destinations.len())
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        let include_context = match &self.operation {
            ResidentBinaryMatchOperation::Start => true,
            ResidentBinaryMatchOperation::Tail => {
                let remaining = source.bits_remaining();
                values.push(
                    source
                        .get_binary(remaining, false)
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                );
                false
            }
            ResidentBinaryMatchOperation::Position => {
                values.push(PreparedResidentBinaryMatchValue::position(
                    source.bit_position(),
                ));
                false
            }
            ResidentBinaryMatchOperation::SetPosition => {
                let mut position = None;
                scope
                    .as_deref_mut()
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?
                    .with_term_ref(
                        *arguments
                            .get(1)
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                        |term| position = term.as_small(),
                    )
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                let position = position.ok_or(ResidentStatelessBifFailure::Dispatch)?;
                if position < 0 || !source.set_bit_position(position as u64) {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                true
            }
            ResidentBinaryMatchOperation::Skip { unit } => {
                let Some(bits) = Self::dynamic_bits(
                    arguments,
                    scope
                        .as_deref_mut()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                    *unit,
                )?
                else {
                    return Ok(None);
                };
                if !source.skip(bits) {
                    return Ok(None);
                }
                true
            }
            ResidentBinaryMatchOperation::TestTail { bits } => {
                if source.bits_remaining() != *bits {
                    return Ok(None);
                }
                true
            }
            ResidentBinaryMatchOperation::MatchString { bits, bytes } => {
                if !source.match_bytes(u64::from(*bits), bytes) {
                    return Ok(None);
                }
                true
            }
            ResidentBinaryMatchOperation::GetBinary { unit, all } => {
                let bits = if *all {
                    source.bits_remaining()
                } else {
                    let Some(bits) = Self::dynamic_bits(
                        arguments,
                        scope
                            .as_deref_mut()
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                        *unit,
                    )?
                    else {
                        return Ok(None);
                    };
                    bits
                };
                let Some(value) = source.get_binary(bits, true) else {
                    return Ok(None);
                };
                values.push(value);
                true
            }
            ResidentBinaryMatchOperation::GetInteger { unit, flags } => {
                let Some(bits) = Self::dynamic_bits(
                    arguments,
                    scope
                        .as_deref_mut()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                    *unit,
                )?
                else {
                    return Ok(None);
                };
                let Some(value) = source.get_integer(bits, Self::flags(*flags)) else {
                    return Ok(None);
                };
                values.push(value);
                true
            }
            ResidentBinaryMatchOperation::GetFloat { unit, flags } => {
                let Some(bits) = Self::dynamic_bits(
                    arguments,
                    scope.ok_or(ResidentStatelessBifFailure::Dispatch)?,
                    *unit,
                )?
                else {
                    return Ok(None);
                };
                let Some(value) = source.get_float(bits, Self::flags(*flags)) else {
                    return Ok(None);
                };
                values.push(value);
                true
            }
            ResidentBinaryMatchOperation::GetUtf8 => {
                let Some(value) = source.get_utf8() else {
                    return Ok(None);
                };
                values.push(value);
                true
            }
            ResidentBinaryMatchOperation::SkipUtf8 => {
                if !source.skip_utf8() {
                    return Ok(None);
                }
                true
            }
            ResidentBinaryMatchOperation::GetUtf16 { flags } => {
                let Some(value) = source.get_utf16(Self::flags(*flags)) else {
                    return Ok(None);
                };
                values.push(value);
                true
            }
            ResidentBinaryMatchOperation::SkipUtf16 { flags } => {
                if !source.skip_utf16(Self::flags(*flags)) {
                    return Ok(None);
                }
                true
            }
            ResidentBinaryMatchOperation::GetUtf32 { flags } => {
                let Some(value) = source.get_utf32(Self::flags(*flags)) else {
                    return Ok(None);
                };
                values.push(value);
                true
            }
            ResidentBinaryMatchOperation::SkipUtf32 { flags } => {
                if !source.skip_utf32(Self::flags(*flags)) {
                    return Ok(None);
                }
                true
            }
            ResidentBinaryMatchOperation::Match { instruction_ip, .. } => {
                if *instruction_ip != resume_ip {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                }
                // The original cohort retains this exact immutable execution
                // owner across replay. A source coordinate grants no authority.
                let Some(Instruction::BsMatch { commands, .. }) =
                    owner.module().instructions.get(*instruction_ip)
                else {
                    return Err(ResidentStatelessBifFailure::Dispatch);
                };
                for command in commands.iter() {
                    let matched = match command {
                        BsMatchCommand::NeverMatches => false,
                        BsMatchCommand::EnsureAtLeast { size, unit } => {
                            source.bits_remaining() >= *size
                                && (*unit <= 1
                                    || (source.bits_remaining() - *size)
                                        .is_multiple_of(u64::from(*unit)))
                        }
                        BsMatchCommand::EnsureExactly { stride } => {
                            source.bits_remaining() == *stride
                        }
                        BsMatchCommand::Integer {
                            flags, size, unit, ..
                        } => Self::fixed_bits(*size, *unit)
                            .and_then(|bits| source.get_integer(bits, Self::flags(*flags)))
                            .map(|value| values.push(value))
                            .is_some(),
                        BsMatchCommand::Binary { size, unit, .. } => {
                            let bits = match size {
                                Some(size) => Self::fixed_bits(*size, *unit),
                                None => Some(source.bits_remaining()),
                            };
                            bits.and_then(|bits| source.get_binary(bits, true))
                                .map(|value| values.push(value))
                                .is_some()
                        }
                        BsMatchCommand::Eq { bits, value } => source.match_integer(*bits, *value),
                        BsMatchCommand::Skip { stride } => source.skip(*stride),
                        BsMatchCommand::GetTail { unit, .. } => {
                            if *unit > 1
                                && !source.bits_remaining().is_multiple_of(u64::from(*unit))
                            {
                                false
                            } else {
                                let remaining = source.bits_remaining();
                                source
                                    .get_binary(remaining, false)
                                    .map(|value| values.push(value))
                                    .is_some()
                            }
                        }
                        BsMatchCommand::Utf8 { .. } => {
                            source.get_utf8().map(|value| values.push(value)).is_some()
                        }
                        BsMatchCommand::Utf16 { flags, .. } => source
                            .get_utf16(Self::flags(*flags))
                            .map(|value| values.push(value))
                            .is_some(),
                        BsMatchCommand::Utf32 { flags, .. } => source
                            .get_utf32(Self::flags(*flags))
                            .map(|value| values.push(value))
                            .is_some(),
                    };
                    if !matched {
                        return Ok(None);
                    }
                }
                true
            }
        };
        let expected = self.destinations.len() - usize::from(include_context);
        if values.len() != expected {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        Ok(Some((values, include_context)))
    }

    pub(crate) fn evaluate_scalar_match_into_scratch(
        &self,
        owner: &ExecutionModuleDispatchBorrow,
        resume_ip: usize,
        source: &mut dreamvm_term::ResidentBinaryMatchSource<'_>,
        scratch: &mut [ProcessWord],
    ) -> Result<ScalarMatchEvaluation, ResidentStatelessBifFailure> {
        let ResidentBinaryMatchOperation::Match { instruction_ip, .. } = &self.operation else {
            return Err(ResidentStatelessBifFailure::Dispatch);
        };
        if *instruction_ip != resume_ip || self.destinations.is_empty() {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        let Some(Instruction::BsMatch { commands, .. }) =
            owner.module().instructions.get(*instruction_ip)
        else {
            return Err(ResidentStatelessBifFailure::Dispatch);
        };
        evaluate_scalar_match_commands(
            commands.iter().map(ScalarBinaryMatchCommand::from_ir),
            self.destinations.len() - 1,
            source,
            scratch,
        )
    }

    pub(crate) fn plan_from_evaluation(
        &self,
        evaluated: EvaluatedResidentBinaryMatch<'_>,
    ) -> Result<PreparedResidentBinaryMatchPlan, ResidentStatelessBifFailure> {
        let EvaluatedResidentBinaryMatch {
            source,
            values,
            include_context,
        } = evaluated;
        let source = source
            .into_owned()
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
        let reuse_context = include_context && source.has_original_context_cursor();
        let cursor_update = (reuse_context && !source.has_unchanged_context_cursor())
            .then_some(source.bit_position());
        // Context aliases keep their original root. Mutation waits until the
        // complete result cohort is installed; snapshot builders stay immutable.
        let plan = dreamvm_term::PreparedTermBuildCohortPlan::build(1, move |builder, roots| {
            if roots.len() != 1 {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let mut fields = smallvec::SmallVec::<[BuiltTerm<'_>; 4]>::new();
            fields
                .try_reserve_exact(self.destinations.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            if include_context {
                let root = roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                fields.push(if reuse_context {
                    builder.existing(root)?
                } else {
                    builder.binary_match_context_from_root(root, &source)?
                });
            }
            for value in &values {
                fields.push(
                    builder.binary_match_value_from_root(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        &source,
                        value,
                    )?,
                );
            }
            builder.select_cohort_results(&fields)
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        Ok(PreparedResidentBinaryMatchPlan::Matched {
            plan,
            cursor_update,
        })
    }
}

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    /// Start or resume a binary match for `bs_start_match3` and
    /// `bs_start_match4`.
    /// Opcode helper for [`Instruction::BsStartMatch3`].
    pub(crate) fn op_bs_start_match3(
        &mut self,
        mode: &BsStartMode,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_start_binary_match(*mode, src, *dst)
    }

    /// Opcode helper for [`Instruction::BsStartMatch4`].
    pub(crate) fn op_bs_start_match4(
        &mut self,
        mode: &BsStartMode,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.selected_start_binary_match(*mode, src, *dst)
    }

    /// bs_get_tail {src, dst, live}
    ///
    /// Bind the remaining bits of the match context as a sub-binary.
    /// Opcode helper for [`Instruction::BsGetTail`].
    pub(crate) fn op_bs_get_tail(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            if self.try_inline_binary_match_build(src, *dst, false)? {
                return Ok(DispatchStep::Continue);
            }
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(src),
                binary_match_destinations![*dst],
                Label::NO_FAIL,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::Tail,
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_match {fail, ctx, commands}
    ///
    /// Run the command list against the match context; branch to `fail`
    /// on any mismatch.
    /// Opcode helper for [`Instruction::BsMatch`].
    #[allow(clippy::ptr_arg)]
    pub(crate) fn op_bs_match(
        &mut self,
        fail: &Label,
        ctx: &Operand,
        commands: &Vec<BsMatchCommand>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if matches!(ctx, Operand::Literal(_)) {
            return Err(InterpError::UnsupportedInstruction {
                opcode: 182,
                name: "bs_match context operand was a literal",
            });
        }
        if self.process.gates.resident_stateless_bif().is_none() {
            if self.try_tail_bs_match(*fail, ctx, commands, module)? {
                return Ok(DispatchStep::Continue);
            }
            if self.try_scalar_bs_match(*fail, ctx, commands, module)? {
                return Ok(DispatchStep::Continue);
            }
            let mut request = ResidentBinaryMatchRequest {
                generation: self.process.next_resident_stateless_bif_generation,
                resume_ip: self.process.ip,
                // Running dispatch has already paid the original opcode charge.
                opcode_debit: Some(0),
            };
            if let Some(context) = self.proc_ctx.as_deref_mut()
                && let Some(terms) = context.term_context
            {
                let owner = self.cur_module.owner().dispatch_borrow();
                let completed = context.resident_ops.with_term_domain_lease(|lease| {
                    self.process
                        .try_running_bs_match(&request, &owner, terms, lease)
                })?;
                if completed.is_none() {
                    return Ok(DispatchStep::Continue);
                }
            }
            request.opcode_debit = None;
            return Err(InterpError::BinaryMatchConstructionRequested { request });
        }

        {
            let context = match ctx {
                Operand::Register(register) => *register,
                Operand::Literal(_) => {
                    return Err(InterpError::UnsupportedInstruction {
                        opcode: 182,
                        name: "bs_match context operand was a literal",
                    });
                }
            };
            let output_count = commands.iter().fold(1usize, |count, command| {
                count
                    + usize::from(matches!(
                        command,
                        BsMatchCommand::Integer { .. }
                            | BsMatchCommand::Binary { .. }
                            | BsMatchCommand::GetTail { .. }
                            | BsMatchCommand::Utf8 { .. }
                            | BsMatchCommand::Utf16 { .. }
                            | BsMatchCommand::Utf32 { .. }
                    ))
            });
            let mut destinations = BinaryMatchDestinations::new();
            destinations
                .try_reserve_exact(output_count)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            destinations.push(context);
            for command in commands {
                match command {
                    BsMatchCommand::Integer { dst, .. }
                    | BsMatchCommand::Binary { dst, .. }
                    | BsMatchCommand::GetTail { dst, .. }
                    | BsMatchCommand::Utf8 { dst, .. }
                    | BsMatchCommand::Utf16 { dst, .. }
                    | BsMatchCommand::Utf32 { dst, .. } => destinations.push(*dst),
                    BsMatchCommand::NeverMatches
                    | BsMatchCommand::EnsureAtLeast { .. }
                    | BsMatchCommand::EnsureExactly { .. }
                    | BsMatchCommand::Eq { .. }
                    | BsMatchCommand::Skip { .. } => {}
                }
            }
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ctx),
                destinations,
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::Match {
                    instruction_ip: self.process.ip,
                    opcode_debit: None,
                },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    // OTP combines common scalar prefixes and tail extraction into BsMatch.
    // Evaluate through the shared scalar authority, build the final view, then
    // publish the original cursor and all destinations in bytecode order.
    fn try_tail_bs_match(
        &mut self,
        fail: Label,
        context: &Operand,
        commands: &[BsMatchCommand],
        module: &DreamModule,
    ) -> Result<bool, InterpError> {
        let Some((BsMatchCommand::GetTail { unit, dst, .. }, prefix)) = commands.split_last()
        else {
            return Ok(false);
        };
        if prefix.len() > 2 {
            return Ok(false);
        }
        let Operand::Register(context) = context else {
            return Ok(false);
        };
        let Some(terms) = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context) else {
            return Ok(false);
        };
        let Some(generation) = self.process.next_resident_stateless_bif_generation else {
            return Ok(false);
        };
        let mut scalar = [None; 2];
        let mut destinations = [*context; 4];
        let mut count = 1;
        for (index, command) in prefix.iter().enumerate() {
            let Some(prepared) = ScalarBinaryMatchCommand::from_ir(command) else {
                return Ok(false);
            };
            scalar[index] = Some(prepared);
            if let BsMatchCommand::Integer { dst, .. } = command {
                destinations[count] = *dst;
                count += 1;
            }
        }
        destinations[count] = *dst;
        let mut prepared_destinations = [None; 4];
        for (slot, destination) in prepared_destinations
            .iter_mut()
            .zip(&destinations[..=count])
        {
            *slot = Some(self.process.reserve_operand_destination(*destination)?);
        }
        let word = self.process.resident_process_word(*context)?;
        let mut scratch = [self.process.nil_word; 2];
        let prepared = terms
            .with_term_read_loan(|loan| {
                let Some(mut context) = loan.borrow_scalar_binary_context(word)? else {
                    return Ok(None);
                };
                context.with_source(|source| {
                    let mut result = evaluate_scalar_match_commands(
                        scalar[..prefix.len()].iter().copied(),
                        count - 1,
                        source,
                        &mut scratch,
                    )
                    .map_err(|_| {
                        dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed
                    })?;
                    if matches!(result, ScalarMatchEvaluation::Matched(_))
                        && *unit > 1
                        && !source.bits_remaining().is_multiple_of(u64::from(*unit))
                    {
                        result = ScalarMatchEvaluation::Mismatch;
                    }
                    Ok((Some((result, source.bit_position())), false))
                })
            })
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
        let Some((result, position)) = prepared else {
            return Ok(false);
        };
        match result {
            ScalarMatchEvaluation::BeforeInstruction => return Ok(false),
            ScalarMatchEvaluation::Mismatch => {
                if fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                }
                self.process.ip = resolve_label(module, fail)?;
            }
            ScalarMatchEvaluation::Matched(_) => {
                let built = terms
                    .with_current_scope(|scope| {
                        if scope.is_encode_fenced() {
                            return Ok(None);
                        }
                        scope.with_young_cursor(|cursor| {
                            cursor.try_alloc_binary_match_tail_from_position(word, position)
                        })
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let Some(Some(tail)) = built else {
                    return Ok(false);
                };
                publish_vm_match_cursor(terms, word, position)?;
                for (index, destination) in prepared_destinations[..=count].iter().enumerate() {
                    let value = if index == 0 {
                        word
                    } else if index == count {
                        tail
                    } else {
                        scratch[index - 1]
                    };
                    *self.process.prepared_operand_destination_slot(
                        destination.expect("destination admitted"),
                    ) = value;
                }
                self.process.ip += 1;
            }
        }
        self.process.next_resident_stateless_bif_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        Ok(true)
    }

    /// Complete a fitting scalar command pair without a retained build or
    /// execution-owner clone. All destinations precede the single cursor commit.
    fn try_scalar_bs_match(
        &mut self,
        fail: Label,
        context: &Operand,
        commands: &[BsMatchCommand],
        module: &DreamModule,
    ) -> Result<bool, InterpError> {
        if commands.len() > 2 {
            return Ok(false);
        }
        let Operand::Register(context) = context else {
            return Ok(false);
        };
        let Some(terms) = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context) else {
            return Ok(false);
        };
        let Some(generation) = self.process.next_resident_stateless_bif_generation else {
            return Ok(false);
        };
        let mut scalar = [None; 2];
        let mut destinations = [*context; 3];
        let mut output_count = 1;
        for (index, command) in commands.iter().enumerate() {
            let Some(prepared) = ScalarBinaryMatchCommand::from_ir(command) else {
                return Ok(false);
            };
            scalar[index] = Some(prepared);
            if let BsMatchCommand::Integer { dst, .. } = command {
                destinations[output_count] = *dst;
                output_count += 1;
            }
        }
        let mut prepared_destinations = [None; 3];
        for (prepared, destination) in prepared_destinations
            .iter_mut()
            .zip(&destinations[..output_count])
        {
            *prepared = Some(self.process.reserve_operand_destination(*destination)?);
        }
        let word = self.process.resident_process_word(*context)?;
        let mut scratch = [self.process.nil_word; 2];
        let result = terms
            .with_term_read_loan(|loan| {
                let Some(mut context) = loan.borrow_scalar_binary_context(word)? else {
                    return Ok(None);
                };
                context.with_source(|source| {
                    let result = evaluate_scalar_match_commands(
                        scalar[..commands.len()].iter().copied(),
                        output_count - 1,
                        source,
                        &mut scratch,
                    )
                    .map_err(|_| {
                        dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed
                    })?;
                    let commit = matches!(result, ScalarMatchEvaluation::Matched(_));
                    Ok((Some(result), commit))
                })
            })
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
        match result {
            None | Some(ScalarMatchEvaluation::BeforeInstruction) => return Ok(false),
            Some(ScalarMatchEvaluation::Mismatch) => {
                self.process.next_resident_stateless_bif_generation = generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                if fail == Label::NO_FAIL {
                    return Err(InterpError::GuardFailedNoBranch);
                }
                self.process.ip = resolve_label(module, fail)?;
            }
            Some(ScalarMatchEvaluation::Matched(count)) => {
                // No fallible work remains after the source cursor publishes.
                // Context writes precede extracted values, including aliases.
                for (index, prepared) in prepared_destinations[..output_count].iter().enumerate() {
                    *self.process.prepared_operand_destination_slot(
                        prepared.expect("destination admitted"),
                    ) = if index == 0 { word } else { scratch[index - 1] };
                }
                debug_assert_eq!(count + 1, output_count);
                self.process.next_resident_stateless_bif_generation = generation
                    .get()
                    .checked_add(1)
                    .and_then(core::num::NonZeroU64::new);
                self.process.ip += 1;
            }
        }
        Ok(true)
    }

    /// bs_get_position {ctx, dst, live} -- save the match position.
    /// Opcode helper for [`Instruction::BsGetPosition`].
    pub(crate) fn op_bs_get_position(
        &mut self,
        ctx: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        // Read before reserving or writing the destination, including ctx == dst.
        if matches!(ctx, Operand::Register(_)) {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let position = with_lexical_operand(
                ctx,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| match term {
                    LexicalOperandRef::Resident(term) => term
                        .binary_match_position()
                        .map_err(|_| ResidentStatelessBifFailure::Dispatch.into()),
                    LexicalOperandRef::Activated(_) => {
                        unreachable!("register has resident authority")
                    }
                },
            )?;
            if let Some(value) = position
                .and_then(|position| i64::try_from(position).ok())
                .and_then(|position| terms.small_word(position).ok())
            {
                self.process.reserve_operand_destination(*dst)?;
                self.process.write_process_word(*dst, value)?;
                self.process.ip += 1;
                return Ok(DispatchStep::Continue);
            }
        }

        {
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ctx),
                binary_match_destinations![*dst],
                Label::NO_FAIL,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::Position,
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_set_position {ctx, pos} -- restore a saved match position.
    /// Opcode helper for [`Instruction::BsSetPosition`].
    pub(crate) fn op_bs_set_position(
        &mut self,
        ctx: &Operand,
        pos: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = match ctx {
                Operand::Register(register) => *register,
                Operand::Literal(_) => {
                    return Err(InterpError::UnsupportedInstruction {
                        opcode: 168,
                        name: "bs_set_position context operand was a literal",
                    });
                }
            };
            if self.process.gates.resident_stateless_bif().is_none()
                && let (Some(terms), Some(generation)) = (
                    self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context),
                    self.process.next_resident_stateless_bif_generation,
                )
            {
                let position = with_lexical_operand(
                    pos,
                    self.process,
                    self.cur_module.activated_module(),
                    terms,
                    |term| {
                        term.as_small()
                            .map_err(|_| ResidentStatelessBifFailure::Dispatch.into())
                    },
                )?;
                if let Some(position) = position.and_then(|position| u64::try_from(position).ok()) {
                    let word = self.process.resident_process_word(context)?;
                    let updated = terms
                        .with_term_read_loan(|loan| {
                            loan.with_term_ref(word, |term| {
                                term.set_binary_match_position(position)
                            })
                        })
                        .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
                        .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                    if updated {
                        self.process.next_resident_stateless_bif_generation = generation
                            .get()
                            .checked_add(1)
                            .and_then(core::num::NonZeroU64::new);
                        self.process.ip += 1;
                        return Ok(DispatchStep::Continue);
                    }
                }
            }
            self.process.prepare_resident_binary_match(
                &[ctx.clone(), pos.clone()],
                binary_match_destinations![context],
                Label::NO_FAIL,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::SetPosition,
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    fn selected_start_binary_match(
        &mut self,
        mode: BsStartMode,
        source: &Operand,
        destination: Register,
    ) -> Result<DispatchStep, InterpError> {
        if mode == BsStartMode::Resume {
            let Operand::Register(source) = source else {
                return Err(InterpError::UnsupportedInstruction {
                    opcode: 0,
                    name: "bs_start_match resume source was a literal",
                });
            };
            self.process.reserve_operand_destination(destination)?;
            let value = self.process.resident_process_word(*source)?;
            self.process.write_process_word(destination, value)?;
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        }
        if let Operand::Register(register) = source {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            // Preserve the original word and qualify it before an aliased write.
            let value = self.process.resident_process_word(*register)?;
            let reuse = with_lexical_operand(
                source,
                self.process,
                self.cur_module.activated_module(),
                terms,
                |term| match term {
                    LexicalOperandRef::Resident(term) => term
                        .is_binary_match_context()
                        .map_err(|_| ResidentStatelessBifFailure::Dispatch.into()),
                    LexicalOperandRef::Activated(_) => {
                        unreachable!("register has resident authority")
                    }
                },
            )?;
            if reuse {
                self.process.reserve_operand_destination(destination)?;
                self.process.write_process_word(destination, value)?;
                self.process.ip += 1;
                return Ok(DispatchStep::Continue);
            }
        }
        if self.try_inline_binary_match_build(source, destination, true)? {
            return Ok(DispatchStep::Continue);
        }
        let fail = match mode {
            BsStartMode::Branch(label) => label,
            BsStartMode::NoFail => Label::NO_FAIL,
            BsStartMode::Resume => unreachable!(),
        };
        self.process.prepare_resident_binary_match(
            core::slice::from_ref(source),
            binary_match_destinations![destination],
            fail,
            self.cur_module.owner().dispatch_borrow(),
            ResidentBinaryMatchOperation::Start,
        )?;
        self.finish_resident_stateless_bif_replay()
    }

    // Fitting immutable register sources need neither an escaping module lease
    // nor a graph recipe. The original holder handles all unsupported sources.
    fn try_inline_binary_match_build(
        &mut self,
        source: &Operand,
        destination: Register,
        start: bool,
    ) -> Result<bool, InterpError> {
        if self.process.gates.resident_stateless_bif().is_some() {
            return Ok(false);
        }
        let Operand::Register(source) = source else {
            return Ok(false);
        };
        let Some(terms) = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context) else {
            return Ok(false);
        };
        let Some(generation) = self.process.next_resident_stateless_bif_generation else {
            return Ok(false);
        };
        let word = self.process.resident_process_word(*source)?;
        let destination = self.process.reserve_operand_destination(destination)?;
        let built = terms
            .with_current_scope(|scope| {
                if scope.is_encode_fenced() {
                    return Ok(None);
                }
                scope.with_young_cursor(|cursor| {
                    if start {
                        cursor.try_alloc_binary_match_context(word)
                    } else {
                        cursor.try_alloc_binary_match_tail(word)
                    }
                })
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        let Some(Some(word)) = built else {
            return Ok(false);
        };
        *self.process.prepared_operand_destination_slot(destination) = word;
        self.process.next_resident_stateless_bif_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.process.ip += 1;
        Ok(true)
    }

    fn selected_binary_context_register(
        operand: &Operand,
        opcode: u32,
        name: &'static str,
    ) -> Result<Register, InterpError> {
        match operand {
            Operand::Register(register) => Ok(*register),
            Operand::Literal(_) => Err(InterpError::UnsupportedInstruction { opcode, name }),
        }
    }

    /// bs_create_bin {fail, alloc, live, unit, dst, segments} --
    /// construct a binary from a typed segment list (OTP 25+ opcode).
    /// Opcode helper for [`Instruction::BsCreateBin`].
    #[allow(clippy::ptr_arg)]
    fn selected_admit_writable_construction(
        &mut self,
        fail: Label,
        live: u32,
        destination: Register,
        segments: &[BsConstructSegment],
    ) -> Result<DispatchStep, InterpError> {
        if self.process.resident_writable_construction.is_some() {
            return Err(WritableConstructionSettlementFailure::StaleRequest.into());
        }
        let live = usize::try_from(live)
            .map_err(|_| WritableConstructionSettlementFailure::RootInventory)?;
        if live > self.process.x_regs.len() {
            return Err(WritableConstructionSettlementFailure::RootInventory.into());
        }
        if self.try_bs_create_bin_inline(fail, destination, segments)? {
            return Ok(DispatchStep::Continue);
        }
        let destination_slot = self.process.reserve_operand_destination(destination)?;
        let operand_count = segments.iter().try_fold(0usize, |count, segment| {
            let additional = match segment {
                BsConstructSegment::Integer { .. } | BsConstructSegment::Float { .. } => 2,
                BsConstructSegment::Binary { size, .. } => 1 + usize::from(size.is_some()),
                BsConstructSegment::Utf8 { .. }
                | BsConstructSegment::Utf16 { .. }
                | BsConstructSegment::Utf32 { .. }
                | BsConstructSegment::Append { .. } => 1,
                BsConstructSegment::String { .. } => 0,
            };
            count.checked_add(additional)
        });
        let Some(operand_count) = operand_count else {
            return Err(WritableConstructionSettlementFailure::Allocation.into());
        };
        let mut register_coordinates = Vec::new();
        register_coordinates
            .try_reserve_exact(operand_count)
            .map_err(|_| WritableConstructionSettlementFailure::Allocation)?;
        for segment in segments {
            visit_resident_writable_segment_operands(segment, |operand| {
                if let Operand::Register(register) = operand
                    && !register_coordinates.contains(register)
                {
                    register_coordinates.push(*register);
                }
            });
        }
        let destination_root_ordinal = match register_coordinates
            .iter()
            .position(|coordinate| *coordinate == destination)
        {
            Some(ordinal) => ordinal,
            None => {
                register_coordinates
                    .try_reserve_exact(1)
                    .map_err(|_| WritableConstructionSettlementFailure::Allocation)?;
                let ordinal = register_coordinates.len();
                register_coordinates.push(destination);
                ordinal
            }
        };
        let resident_root_count = register_coordinates.len();
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(resident_root_count)
            .map_err(|_| WritableConstructionSettlementFailure::Allocation)?;
        for register in &register_coordinates {
            let value = match register {
                Register::X(index) => self
                    .process
                    .x_regs
                    .get(usize::from(*index))
                    .copied()
                    .unwrap_or(self.process.nil_word),
                Register::Y(index) => {
                    let logical = usize::from(*index);
                    if logical >= self.process.y_top {
                        return Err(InterpError::RegisterOutOfBounds { reg: *register });
                    }
                    self.process.y_stack[self.process.y_top - 1 - logical]
                }
            };
            roots.push(value);
        }
        let mut operands = Vec::new();
        operands
            .try_reserve_exact(operand_count)
            .map_err(|_| WritableConstructionSettlementFailure::Allocation)?;
        for segment in segments {
            visit_resident_writable_segment_operands(segment, |operand| {
                operands.push(match operand {
                    Operand::Literal(_) => ResidentWritableOperandLocus::Activated,
                    Operand::Register(register) => ResidentWritableOperandLocus::Resident(
                        register_coordinates
                            .iter()
                            .position(|coordinate| coordinate == register)
                            .expect("every register operand was pre-counted exactly"),
                    ),
                });
            });
        }
        if operands.len() != operand_count
            || operands.capacity() != operand_count
            || roots.len() != resident_root_count
            || roots.capacity() != resident_root_count
        {
            return Err(WritableConstructionSettlementFailure::Allocation.into());
        }
        let generation = self
            .process
            .next_writable_construction_generation
            .ok_or(WritableConstructionSettlementFailure::Allocation)?;
        let resume_ip = self.process.ip;
        let utf_sizing = self
            .proc_ctx
            .as_deref()
            .map(|ctx| {
                let process_limit = ctx.resident_ops.process_limit();
                let port_limit = ctx
                    .port_table
                    .as_deref()
                    .map(dreamvm_port::PortTable::max_ports)
                    .unwrap_or(dreamvm_port::PortTable::DEFAULT_MAX_PORTS);
                dispatch::binary::OtpUtfSizingContext::from_limits(process_limit, port_limit)
            })
            .unwrap_or_else(dispatch::binary::OtpUtfSizingContext::otp_defaults);
        self.process.resident_writable_construction =
            Some(ResidentWritableConstructionHolder::new_boxed(
                ResidentWritableConstructionHolderInner {
                    generation,
                    resume_ip,
                    owner: self.cur_module.owner().dispatch_borrow(),
                    fail,
                    destination,
                    dst: destination_slot,
                    live,
                    utf_sizing,
                    destination_root_ordinal,
                    operands: operands.into_boxed_slice(),
                    roots: roots.into_boxed_slice(),
                    phase_one_writer: self.process.nil_word,
                    stage: ResidentWritableConstructionStage::Admitted,
                },
            ));
        self.process.next_writable_construction_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        Err(InterpError::WritableConstructionSettlementRequested {
            request: WritableConstructionSettlementRequest {
                generation,
                resume_ip,
                live,
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    #[allow(clippy::ptr_arg)]
    pub(crate) fn op_bs_create_bin(
        &mut self,
        fail: &Label,
        live: &u32,
        dst: &Register,
        segments: &Vec<BsConstructSegment>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        {
            let _ = module;
            self.selected_admit_writable_construction(*fail, *live, *dst, segments)
        }
    }

    /// bs_skip_bits2 {fail, ms, size, unit} -- legacy skip-bits opcode
    /// (OTP genop 120). `bs_match` (OTP 25+) folds most skips into a
    /// Skip command in a command list, but the OTP 28 compiler still
    /// emits standalone bs_skip_bits2 in some binary-decoding paths
    /// (beam_lib.beam is the iter-20 surface).
    /// Opcode helper for [`Instruction::BsSkipBits2`].
    pub(crate) fn op_bs_skip_bits2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        size: &Operand,
        unit: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                120,
                "bs_skip_bits2 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                &[ms.clone(), size.clone()],
                binary_match_destinations![context],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::Skip { unit: *unit },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// `bs_test_tail2 {fail, ms, bits}` -- assert the match context has exactly
    /// `bits` bits remaining. Branches to `fail` on mismatch; falls through on
    /// success without consuming any bits.
    ///
    /// Opcode 121. The pre-OTP-25 standalone form; OTP 25+ folds this into
    /// `ensure_exactly` inside a `bs_match` command list. Context position is
    /// unchanged on either path.
    pub(crate) fn op_bs_test_tail2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        bits: &u64,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                121,
                "bs_test_tail2 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ms),
                binary_match_destinations![context],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::TestTail { bits: *bits },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// Opcode helper for [`Instruction::BsMatchString`] (v0.5 Phase 6.3).
    pub(crate) fn op_bs_match_string(
        &mut self,
        fail: &Label,
        ms: &Operand,
        bits: &u32,
        string: &[u8],
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                132,
                "bs_match_string context operand was a literal",
            )?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(string.len())
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            bytes.extend_from_slice(string);
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ms),
                binary_match_destinations![context],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::MatchString {
                    bits: *bits,
                    bytes: bytes.into_boxed_slice(),
                },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_get_binary2 {fail, ms, live, size, unit, flags, dst} --
    /// legacy fixed-size binary extract from a match context. `bs_match`
    /// (OTP 25+) handles most patterns, but standalone bs_get_binary2
    /// still appears in OTP 28 stdlib modules (peer/prim_file/erlang).
    /// Opcode helper for [`Instruction::BsGetBinary2`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn op_bs_get_binary2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        size: &Operand,
        size_all: &bool,
        unit: &u32,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                116,
                "bs_get_binary2 context operand was a literal",
            )?;
            let operation = ResidentBinaryMatchOperation::GetBinary {
                unit: *unit,
                all: *size_all,
            };
            if *size_all {
                self.process.prepare_resident_binary_match(
                    core::slice::from_ref(ms),
                    binary_match_destinations![context, *dst],
                    *fail,
                    self.cur_module.owner().dispatch_borrow(),
                    operation,
                )?;
            } else {
                self.process.prepare_resident_binary_match(
                    &[ms.clone(), size.clone()],
                    binary_match_destinations![context, *dst],
                    *fail,
                    self.cur_module.owner().dispatch_borrow(),
                    operation,
                )?;
            }
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// Opcode helper for [`Instruction::BsGetInteger2`] (v0.5 Phase 5 iter 8).
    ///
    /// Mirrors `op_bs_get_binary2`'s shape but extracts an integer. Reads
    /// `size * unit` bits from the match context, parses per `flags`
    /// (signed/unsigned + endianness), stores to `dst`. On a length
    /// shortfall or invalid-size operand control branches to `fail`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn op_bs_get_integer2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        size: &Operand,
        unit: &u32,
        flags: &BsFieldFlags,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                117,
                "bs_get_integer2 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                &[ms.clone(), size.clone()],
                binary_match_destinations![context, *dst],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::GetInteger {
                    unit: *unit,
                    flags: *flags,
                },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// Opcode helper for [`Instruction::BsGetFloat2`].
    ///
    /// Sibling of `op_bs_get_integer2`. Reads `size * unit` bits from the
    /// match context as an IEEE-754 float; bit-count must be 0, 16, 32,
    /// or 64. Invalid sizes and length shortfalls branch to `fail`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn op_bs_get_float2(
        &mut self,
        fail: &Label,
        ms: &Operand,
        size: &Operand,
        unit: &u32,
        flags: &BsFieldFlags,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                118,
                "bs_get_float2 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                &[ms.clone(), size.clone()],
                binary_match_destinations![context, *dst],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::GetFloat {
                    unit: *unit,
                    flags: *flags,
                },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_get_utf8 {fail, ms, dst} -- decode one UTF-8 code point from
    /// the match context in `ms` and bind it in `dst`. Truncated /
    /// malformed input branches to `fail`. The IR has already dropped
    /// the OTP `Live` and `Flags` operands per `ops.tab:1286`.
    /// Opcode helper for [`Instruction::BsGetUtf8`].
    pub(crate) fn op_bs_get_utf8(
        &mut self,
        fail: &Label,
        ms: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                138,
                "bs_get_utf8 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ms),
                binary_match_destinations![context, *dst],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::GetUtf8,
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_skip_utf8 {fail, ms} -- decode + discard one UTF-8 code point.
    /// Mirrors `bs_get_utf8` but does not bind a destination; the OTP rewrite
    /// at `ops.tab:1287` is `i_bs_get_utf8 Ms Fail x` (scratch X destination).
    /// Opcode helper for [`Instruction::BsSkipUtf8`].
    pub(crate) fn op_bs_skip_utf8(
        &mut self,
        fail: &Label,
        ms: &Operand,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                139,
                "bs_skip_utf8 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ms),
                binary_match_destinations![context],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::SkipUtf8,
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_skip_utf16 {fail, ms, flags} -- decode and discard one UTF-16 code
    /// point from the match context in `ms`. Endianness comes from `flags`.
    /// The OTP rewrite at `ops.tab:1292` routes through `bs_get_utf16` with
    /// the scratch X register as the destination; DREAM models the skip
    /// explicitly without a scratch-register convention.
    /// Opcode helper for [`Instruction::BsSkipUtf16`].
    pub(crate) fn op_bs_skip_utf16(
        &mut self,
        fail: &Label,
        ms: &Operand,
        flags: &BsFieldFlags,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                141,
                "bs_skip_utf16 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ms),
                binary_match_destinations![context],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::SkipUtf16 { flags: *flags },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_skip_utf32 {fail, ms, flags} -- decode and discard one UTF-32 code
    /// point from the match context in `ms`. Endianness comes from `flags`.
    /// The OTP rewrite at `ops.tab:1305` uses a two-step read + validate;
    /// DREAM folds both into one commit-on-success step (same as BsGetUtf32).
    /// Opcode helper for [`Instruction::BsSkipUtf32`].
    pub(crate) fn op_bs_skip_utf32(
        &mut self,
        fail: &Label,
        ms: &Operand,
        flags: &BsFieldFlags,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                143,
                "bs_skip_utf32 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ms),
                binary_match_destinations![context],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::SkipUtf32 { flags: *flags },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_get_utf16 {fail, ms, flags, dst} -- decode one UTF-16 code
    /// point (single 16-bit word or a surrogate pair) from the match
    /// context in `ms`. Endianness comes from `flags`.
    /// Opcode helper for [`Instruction::BsGetUtf16`].
    pub(crate) fn op_bs_get_utf16(
        &mut self,
        fail: &Label,
        ms: &Operand,
        flags: &BsFieldFlags,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                140,
                "bs_get_utf16 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ms),
                binary_match_destinations![context, *dst],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::GetUtf16 { flags: *flags },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_get_utf32 {fail, ms, flags, dst} -- read 32 bits BE/LE per
    /// `flags`, validate it as a Unicode code point, and bind it as
    /// a small integer. OTP's read + validate_unicode_retract split
    /// is folded here into a single commit-on-success step.
    /// Opcode helper for [`Instruction::BsGetUtf32`].
    pub(crate) fn op_bs_get_utf32(
        &mut self,
        fail: &Label,
        ms: &Operand,
        flags: &BsFieldFlags,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let context = Self::selected_binary_context_register(
                ms,
                142,
                "bs_get_utf32 context operand was a literal",
            )?;
            self.process.prepare_resident_binary_match(
                core::slice::from_ref(ms),
                binary_match_destinations![context, *dst],
                *fail,
                self.cur_module.owner().dispatch_borrow(),
                ResidentBinaryMatchOperation::GetUtf32 { flags: *flags },
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// bs_init_writable replaces X(0) with an empty active-writable binary.
    /// A nonnegative OTP i60 in X(0) selects the retained byte capacity;
    /// every other value takes OTP's 1024-byte fallback. The logical value is
    /// empty while later private appends can continue the same writable
    /// descriptor and allocation.
    /// Opcode helper for [`Instruction::BsInitWritable`].
    pub(crate) fn op_bs_init_writable(
        &mut self,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_deref()
                .and_then(|ctx| ctx.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let x0 = self
                .process
                .x_regs
                .first()
                .copied()
                .ok_or(WritableInitializationFailure::StaleRequest)?;
            let small = with_selected_resident_term(terms, x0, |value| Ok(value.as_small()))
                .map_err(|()| InterpError::MalformedLexicalOperand)?;
            let capacity = dispatch::binary::writable_initial_capacity(small);
            let request = WritableInitializationRequest {
                resume_ip: self.process.ip,
                capacity,
                x_extent: self.process.x_regs.len(),
                y_extent: self.process.y_top,
                _thread_bound: core::marker::PhantomData,
            };
            Err(InterpError::WritableInitializationRequested { request })
        }
    }
}
