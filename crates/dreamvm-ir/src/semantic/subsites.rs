//! Internal-site facts: catch_end and bs_match subsites inside one instruction.

use std::ops::Range;

use crate::{BsMatchCommand, DreamModule, Instruction, Operand, Register};

use super::collector_safety::{CollectorSafetyAnalysis, ExceptionMarker};
use super::types::{
    AnalysisError, BsMatchProofGap, BsMatchRemainingProof, ControlFlowEdge, ControlFlowEdgeKind,
    ExecutionAction, FunctionSourceIdentity, InstructionOffset, InstructionSite, InstructionSource,
    InstructionState, InstructionSubsite, InstructionSubsiteFacts, InternalSiteProofGap,
    UnresolvedOutcomeProof,
};
use super::visitors::bs_match_live;
use super::{
    CompletedStructuralAnalysis, InternalSubsiteAnalysis, StructuralState, require_open_frame,
};

pub(super) fn internal_subsite_facts(
    module: &DreamModule,
    range: &Range<usize>,
    offset: usize,
    state: &StructuralState,
    function: FunctionSourceIdentity,
    structural: &CompletedStructuralAnalysis,
    collector_safety: Option<&CollectorSafetyAnalysis>,
) -> InternalSubsiteAnalysis {
    let instruction_offset = InstructionOffset::new(offset);

    match &module.instructions[offset] {
        Instruction::BsMatch { commands, .. } => {
            let mut unresolved = Vec::new();
            // OTP enters validate_bs_match/5 with Ensured=0. This is an
            // abstract validator budget, not the runtime field width.
            let mut remaining = BsMatchRemainingProof::Ensured(0);
            let mut poisoned_by = None;
            for (command_index, command) in commands.iter().enumerate() {
                let index =
                    u32::try_from(command_index).map_err(|_| AnalysisError::IndexOverflow)?;
                if matches!(command, BsMatchCommand::NeverMatches) {
                    break;
                }
                let before = remaining;
                if let Some(command) = poisoned_by {
                    unresolved.push(UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        instruction: instruction_offset,
                        command: index,
                        remaining: BsMatchRemainingProof::Unproven,
                        gap: BsMatchProofGap::PriorCommandUnresolved { command },
                    });
                    continue;
                }
                let mut gap = None;

                match command {
                    BsMatchCommand::NeverMatches => break,
                    BsMatchCommand::EnsureAtLeast { size, unit } => {
                        if *unit == 0 {
                            gap = Some(BsMatchProofGap::InvalidEnsureUnit { unit: *unit });
                        } else {
                            // The command validator accepts every positive
                            // context unit here. Source field-unit limits are
                            // a separate compiler/loader obligation.
                            remaining = BsMatchRemainingProof::Ensured(*size);
                        }
                    }
                    BsMatchCommand::EnsureExactly { stride } => {
                        remaining = BsMatchRemainingProof::Ensured(*stride);
                    }
                    BsMatchCommand::Eq { bits, .. } => {
                        if *bits > 64 {
                            gap = Some(BsMatchProofGap::InvalidEqWidth { bits: *bits });
                        } else if let Some(after) = remaining.consume(*bits) {
                            remaining = after;
                        } else {
                            gap =
                                Some(BsMatchProofGap::InsufficientEnsuredBits { required: *bits });
                        }
                    }
                    BsMatchCommand::Skip { stride } => {
                        if let Some(after) = remaining.consume(*stride) {
                            remaining = after;
                        } else {
                            gap = Some(BsMatchProofGap::InsufficientEnsuredBits {
                                required: *stride,
                            });
                        }
                    }
                    BsMatchCommand::Integer { size, .. }
                    | BsMatchCommand::Binary {
                        size: Some(size), ..
                    } => {
                        // OTP 29's `validate_bs_match/5` clause for integer and
                        // binary commands calls `consume_bits(I, Size,
                        // Ensured)`. It subtracts the encoded command Size, not
                        // the source bit-syntax Size * Unit field width. See
                        // lib/compiler/src/beam_validator.erl.
                        if let Some(after) = remaining.consume(*size) {
                            remaining = after;
                        } else {
                            gap =
                                Some(BsMatchProofGap::InsufficientEnsuredBits { required: *size });
                        }
                    }
                    BsMatchCommand::Binary { size: None, .. } => {
                        gap = Some(BsMatchProofGap::VariableBinarySize);
                    }
                    BsMatchCommand::GetTail { .. } => {
                        // OTP ignores the encoded unit, obtains the concrete
                        // unit from the outer context type, and resets the
                        // command budget. The concrete unit is deliberately
                        // not guessed here.
                        remaining = BsMatchRemainingProof::Ensured(0);
                    }
                    BsMatchCommand::Utf8 { .. }
                    | BsMatchCommand::Utf16 { .. }
                    | BsMatchCommand::Utf32 { .. } => {
                        unresolved.push(UnresolvedOutcomeProof::FoldedBsMatchUtfCommand {
                            instruction: instruction_offset,
                            command: index,
                        });
                        remaining = BsMatchRemainingProof::Unproven;
                        poisoned_by = Some(index);
                        continue;
                    }
                }

                if let Some(gap) = gap {
                    unresolved.push(UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        instruction: instruction_offset,
                        command: index,
                        remaining: before,
                        gap,
                    });
                    remaining = BsMatchRemainingProof::Unproven;
                    poisoned_by = Some(index);
                    continue;
                }

                let Some(live) = bs_match_live(command) else {
                    continue;
                };

                let context_gap = match &module.instructions[offset] {
                    Instruction::BsMatch {
                        ctx: Operand::Literal(_),
                        ..
                    } => InternalSiteProofGap::InvalidMatchContextOperand,
                    Instruction::BsMatch {
                        ctx: Operand::Register(_),
                        ..
                    } => InternalSiteProofGap::MatchContextTypeUnavailable,
                    _ => unreachable!("bs_match arm must retain a bs_match instruction"),
                };
                for gap in [
                    Some(context_gap),
                    matches!(command, BsMatchCommand::GetTail { .. })
                        .then_some(InternalSiteProofGap::MatchContextTailUnitUnavailable),
                    Some(InternalSiteProofGap::WholeFrameYInitializationUnavailable),
                ]
                .into_iter()
                .flatten()
                {
                    unresolved.push(UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        instruction: instruction_offset,
                        command: index,
                        remaining: before,
                        gap: BsMatchProofGap::SitePrerequisite { gap },
                    });
                }
                if let Some(gap) = bs_match_live_gap(&module.instructions[offset], live) {
                    unresolved.push(UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        instruction: instruction_offset,
                        command: index,
                        remaining: before,
                        gap,
                    });
                    if matches!(
                        gap,
                        BsMatchProofGap::ContextOutsideLivePrefix { .. }
                            | BsMatchProofGap::InvalidLiveCount { .. }
                    ) {
                        remaining = BsMatchRemainingProof::Unproven;
                        poisoned_by = Some(index);
                    }
                }
            }
            Ok((Box::new([]), unresolved))
        }
        Instruction::CatchEnd { .. } => {
            let local = offset
                .checked_sub(range.start)
                .ok_or(AnalysisError::IndexOverflow)?;
            let slots = require_open_frame(state.frame, instruction_offset)?.slots;
            let Some(safety) = collector_safety.and_then(|analysis| analysis.known_at(local))
            else {
                return unavailable_catch_end_sites(instruction_offset);
            };
            if matches!(safety.exception_marker, ExceptionMarker::Never) {
                return Ok((Box::new([]), Vec::new()));
            }
            if !safety.all_exceptional_y_safe(slots) {
                return unavailable_catch_end_sites(instruction_offset);
            }
            let edge = structural
                .edges_by_source
                .get(local)
                .and_then(|edges| {
                    edges
                        .iter()
                        .find(|edge| matches!(edge.kind, ControlFlowEdgeKind::FallThrough))
                })
                .ok_or(AnalysisError::IndexOverflow)?;
            let source = InstructionSource {
                function,
                offset: instruction_offset,
            };
            let subsite_facts = [
                catch_end_subsite(
                    source,
                    InstructionSubsite::CatchEndStacktrace,
                    state.public()?,
                    edge,
                ),
                catch_end_subsite(
                    source,
                    InstructionSubsite::CatchEndExitTuple,
                    state.public()?,
                    edge,
                ),
            ];
            Ok((Box::new(subsite_facts), Vec::new()))
        }
        _ => Ok((Box::new([]), Vec::new())),
    }
}

fn unavailable_catch_end_sites(instruction: InstructionOffset) -> InternalSubsiteAnalysis {
    let unresolved = [
        InstructionSubsite::CatchEndStacktrace,
        InstructionSubsite::CatchEndExitTuple,
    ]
    .into_iter()
    .map(
        |subsite| UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
            instruction,
            subsite,
            gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
        },
    )
    .collect();
    Ok((Box::new([]), unresolved))
}

fn catch_end_subsite(
    source: InstructionSource,
    subsite: InstructionSubsite,
    pre_state: InstructionState,
    edge: &ControlFlowEdge,
) -> InstructionSubsiteFacts {
    let target = edge.target.map(|offset| {
        InstructionSite::instruction(InstructionSource {
            function: source.function,
            offset,
        })
    });
    InstructionSubsiteFacts {
        site: InstructionSite::new(source, subsite),
        pre_state,
        actions: Box::from([ExecutionAction {
            source: InstructionSite::new(source, subsite),
            target,
            kind: edge.kind.clone(),
            transfer: edge.transfer.clone(),
        }]),
    }
}

fn bs_match_context_gap(instruction: &Instruction, live: u32) -> Option<BsMatchProofGap> {
    let Instruction::BsMatch { ctx, .. } = instruction else {
        return None;
    };
    match ctx {
        Operand::Register(Register::X(context)) if u32::from(*context) >= live => {
            Some(BsMatchProofGap::ContextOutsideLivePrefix {
                context: *context,
                live,
            })
        }
        Operand::Register(Register::X(_) | Register::Y(_)) | Operand::Literal(_) => None,
    }
}

fn bs_match_live_gap(instruction: &Instruction, live: u32) -> Option<BsMatchProofGap> {
    if let Some(gap) = bs_match_context_gap(instruction, live) {
        return Some(gap);
    }
    if live > 1023 {
        Some(BsMatchProofGap::InvalidLiveCount { live })
    } else if live > 0 {
        // Structural analysis currently tracks frame and handler state,
        // not per-X-register initialization. Function arity and command
        // provenance are not substitutes for OTP verify_live/2.
        Some(BsMatchProofGap::LivePrefixInitializationUnproven { live })
    } else {
        None
    }
}
