//! Exact repeated parked-parent storage for the emitted integer recursion body.
//!
//! This is a component certificate, not a whole native statepoint certificate.
//! It verifies the two-word record layout and semantic continuation directory.
//! Runtime record validation proves extents and coordinates; the term owner
//! must separately qualify each selected term word and its complete root loan.

use std::collections::HashSet;

use dreamvm_ir::{
    BsMatchProofGap, CallTarget, CompilerExecutionIr, ControlFlowEdgeKind, ExecutionAction,
    FrameState, FrameTransfer, InstructionReachability, InternalSiteProofGap, Register,
    UnresolvedOutcomeProof,
};
use thiserror::Error;

const RECORD_WORDS: usize = 2;
const TERM_WORD: usize = 0;
const COORDINATE_WORD: usize = 1;
const MAX_RECORDS: u32 = 1 << 20;
const MAX_INSTRUCTIONS: usize = 4096;

/// Why the emitted integer parent's static or runtime reconstruction rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IntegerRecursionParentRejection {
    /// The member inventory or repeated-record capacity exceeds its hard bound.
    #[error("integer parent schema exceeds its admitted bound")]
    Bound,
    /// The exact source, frame, handler or local-call target is unsupported.
    #[error("integer parent reconstruction requires exact semantic state")]
    Semantic,
    /// An emitted parent push is missing, duplicated or incorrectly attributed.
    #[error("integer parent emissions disagree with the exact call-return inventory")]
    ActionInventory,
    /// An actual store, load, branch or record width differs from the selected layout.
    #[error("integer parent record layout disagrees with the emitted two-word layout")]
    Layout,
    /// Compiler verification control storage could not be reserved.
    #[error("integer parent schema storage could not be reserved")]
    Allocation,
    /// Members or rebound IR disagree with the exact semantic source inventory.
    #[error("integer parent certificate does not bind to the same execution IR")]
    Binding,
    /// The allocated record bank, active count and declared capacity do not agree.
    #[error("integer parent runtime extent or active count is invalid")]
    Extent,
    /// A return coordinate is absent or ambiguous in the semantic directory.
    #[error("integer parent runtime continuation coordinate is invalid")]
    Coordinate,
}

/// One exact repeated-parent layout and complete semantic return directory.
///
/// Every record stores caller Y0 as a writable term word followed by a non-term
/// call-return coordinate. Its private construction requires the complete
/// emitted action inventory to agree with the authoritative execution IR.
/// This certificate borrows the complete IR and cannot enter an artifact key.
#[derive(Debug)]
pub struct IntegerRecursionParentSchema<'execution> {
    execution: &'execution [CompilerExecutionIr],
    actions: Vec<&'execution ExecutionAction>,
    pub(super) coordinate_directory: Vec<(u64, usize)>,
    pub(super) maximum_records: u32,
}

/// Verify the physical integer-recursion parent plan against exact semantic IR.
///
/// The compiler supplies its actual emitted push actions, record width and
/// bounded capacity. There are no independent root, action or policy setters.
/// The sole supported layout is the emitted Y0/coordinate record, and every
/// reachable non-tail call-return action must have exactly one emitted push.
///
/// # Errors
///
/// Rejects missing or duplicate actions, noncanonical ordering, unproved
/// structural state, unsupported layout and storage exhaustion.
pub fn verify_integer_recursion_parent_schema<'execution>(
    execution: &'execution [CompilerExecutionIr],
    emitted_actions: &[&ExecutionAction],
    record_words: u32,
    maximum_records: u32,
) -> Result<IntegerRecursionParentSchema<'execution>, IntegerRecursionParentRejection> {
    if record_words as usize != RECORD_WORDS {
        return Err(IntegerRecursionParentRejection::Layout);
    }
    if execution.is_empty() || maximum_records == 0 || maximum_records > MAX_RECORDS {
        return Err(IntegerRecursionParentRejection::Bound);
    }
    let instruction_count = execution
        .iter()
        .try_fold(0usize, |count, ir| {
            count.checked_add(ir.instructions().len())
        })
        .ok_or(IntegerRecursionParentRejection::Bound)?;
    if instruction_count > MAX_INSTRUCTIONS || emitted_actions.len() > instruction_count {
        return Err(IntegerRecursionParentRejection::Bound);
    }
    // Module-global offsets are an invariant of the admitted body, not a
    // shortcut inferred from a coordinate value. Prove it for every member.
    let module = execution[0].source.module;
    let mut offsets = HashSet::new();
    offsets
        .try_reserve(instruction_count)
        .map_err(|_| IntegerRecursionParentRejection::Allocation)?;
    let mut coordinates = HashSet::new();
    coordinates
        .try_reserve(emitted_actions.len())
        .map_err(|_| IntegerRecursionParentRejection::Allocation)?;
    for ir in execution {
        if ir.source.module != module {
            return Err(IntegerRecursionParentRejection::Binding);
        }
        for node in ir.instructions() {
            if node.source.function != ir.source || !offsets.insert(node.source.offset.index()) {
                return Err(IntegerRecursionParentRejection::Binding);
            }
        }
    }
    let mut coordinate_directory = Vec::new();
    coordinate_directory
        .try_reserve_exact(emitted_actions.len())
        .map_err(|_| IntegerRecursionParentRejection::Allocation)?;
    let mut actions = Vec::new();
    actions
        .try_reserve_exact(emitted_actions.len())
        .map_err(|_| IntegerRecursionParentRejection::Allocation)?;
    for ir in execution {
        // An empty parent inventory makes no internal collector-site claim.
        // Keep the exact unresolved bit-syntax facts in the owned IR while the
        // before-instruction consumer either runs a nonallocating scalar read
        // or returns to bytecode before the operation. Non-tail parent groups
        // and every other unresolved outcome retain the original refusal.
        if ir.unresolved_outcomes().iter().any(|proof| {
            !emitted_actions.is_empty()
                || !matches!(
                    proof,
                    UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        gap: BsMatchProofGap::SitePrerequisite {
                            gap: InternalSiteProofGap::MatchContextTypeUnavailable
                                | InternalSiteProofGap::WholeFrameYInitializationUnavailable
                        },
                        ..
                    } | UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        gap: BsMatchProofGap::LivePrefixInitializationUnproven { .. },
                        ..
                    }
                )
        }) {
            return Err(IntegerRecursionParentRejection::Semantic);
        }
        for node in ir.instructions() {
            for action in node.actions().iter().filter(|action| {
                matches!(
                    action.kind,
                    ControlFlowEdgeKind::CallReturn {
                        target: CallTarget::Local { .. }
                    }
                )
            }) {
                let InstructionReachability::Reachable(state) = &node.reachability else {
                    return Err(IntegerRecursionParentRejection::Semantic);
                };
                if state.frame != (FrameState::Open { slots: 1 })
                    || state.active_handler.is_some()
                    || action.source.source() != node.source
                {
                    return Err(IntegerRecursionParentRejection::Semantic);
                }
                let ControlFlowEdgeKind::CallReturn {
                    target: CallTarget::Local { label, arity },
                } = &action.kind
                else {
                    return Err(IntegerRecursionParentRejection::Semantic);
                };
                if !(1..=2).contains(arity)
                    || !execution
                        .iter()
                        .any(|ir| ir.source.entry == *label && ir.function.arity == *arity)
                    || !matches!(action.transfer.frame, FrameTransfer::Preserve)
                {
                    return Err(IntegerRecursionParentRejection::Semantic);
                }
                let target = action
                    .target
                    .ok_or(IntegerRecursionParentRejection::Semantic)?;
                let target_node = execution
                    .iter()
                    .flat_map(|ir| ir.instructions())
                    .find(|node| node.source == target.source())
                    .ok_or(IntegerRecursionParentRejection::Semantic)?;
                if !matches!(target_node.reachability,
                    InstructionReachability::Reachable(state) if state.frame == (FrameState::Open { slots: 1 }) && state.active_handler.is_none())
                    || target.source().function != node.source.function
                {
                    return Err(IntegerRecursionParentRejection::Semantic);
                }
                let coordinate = u64::try_from(target.offset().index())
                    .ok()
                    .and_then(|offset| offset.checked_add(1))
                    .ok_or(IntegerRecursionParentRejection::Coordinate)?;
                if !coordinates.insert(coordinate) {
                    return Err(IntegerRecursionParentRejection::Coordinate);
                }
                if emitted_actions.get(actions.len()).copied() != Some(action) {
                    return Err(IntegerRecursionParentRejection::ActionInventory);
                }
                actions
                    .try_reserve(1)
                    .map_err(|_| IntegerRecursionParentRejection::Allocation)?;
                coordinate_directory.push((coordinate, actions.len()));
                actions.push(action);
            }
        }
    }
    if actions.len() != emitted_actions.len() {
        return Err(IntegerRecursionParentRejection::ActionInventory);
    }
    coordinate_directory.sort_unstable_by_key(|(coordinate, _)| *coordinate);
    Ok(IntegerRecursionParentSchema {
        execution,
        actions,
        coordinate_directory,
        maximum_records,
    })
}

impl IntegerRecursionParentSchema<'_> {
    /// Bind only to exactly the same complete semantic IR.
    ///
    /// # Errors
    /// Returns a binding rejection if any semantic member or ordering differs.
    pub fn bind(
        &self,
        execution: &[CompilerExecutionIr],
    ) -> Result<(), IntegerRecursionParentRejection> {
        if self.execution == execution {
            Ok(())
        } else {
            Err(IntegerRecursionParentRejection::Binding)
        }
    }

    /// Return the number of eight-byte words in each repeated parent record.
    pub const fn record_words(&self) -> usize {
        RECORD_WORDS
    }

    /// Return the only term role in each record.
    pub const fn saved_register(&self) -> Register {
        Register::Y(0)
    }

    /// Independently validate the actual complete record extent and coordinates.
    ///
    /// `words` covers the full allocated record bank, including inactive rows.
    /// Only the exact active prefix contributes roots. This does not qualify
    /// the term words against a heap or establish code/run-lease authority.
    ///
    /// # Errors
    /// Rejects an invalid allocated extent, excessive active count or capacity,
    /// or an active return coordinate absent from the verified directory.
    pub fn verify_records<'schema, 'words>(
        &'schema self,
        words: &'words [u64],
        active_records: u32,
        capacity: u32,
    ) -> Result<
        VerifiedIntegerRecursionParentRecords<'schema, 'words>,
        IntegerRecursionParentRejection,
    > {
        let extent = usize::try_from(capacity)
            .ok()
            .and_then(|count| count.checked_mul(RECORD_WORDS))
            .ok_or(IntegerRecursionParentRejection::Extent)?;
        if active_records > capacity || capacity > self.maximum_records || words.len() != extent {
            return Err(IntegerRecursionParentRejection::Extent);
        }
        for record in words
            .chunks_exact(RECORD_WORDS)
            .take(active_records as usize)
        {
            self.action_for_coordinate(record[COORDINATE_WORD])
                .ok_or(IntegerRecursionParentRejection::Coordinate)?;
        }
        Ok(VerifiedIntegerRecursionParentRecords {
            schema: self,
            words,
            active_records,
        })
    }

    fn action_for_coordinate(&self, coordinate: u64) -> Option<&ExecutionAction> {
        let position = self
            .coordinate_directory
            .binary_search_by_key(&coordinate, |(coordinate, _)| *coordinate)
            .ok()?;
        self.actions
            .get(self.coordinate_directory[position].1)
            .copied()
    }
}

/// Verified record extents and semantic continuations for one inactive bank.
///
/// Root ordinals remain declarations for the term owner's qualified visitor;
/// this view supplies no raw word mutation, heap access or runtime admission.
pub struct VerifiedIntegerRecursionParentRecords<'schema, 'words> {
    schema: &'schema IntegerRecursionParentSchema<'schema>,
    words: &'words [u64],
    active_records: u32,
}

impl VerifiedIntegerRecursionParentRecords<'_, '_> {
    /// Exact term word ordinals of the active parked-parent prefix.
    pub fn term_word_ordinals(&self) -> impl Iterator<Item = usize> {
        (0..self.active_records as usize).map(|record| record * RECORD_WORDS + TERM_WORD)
    }

    /// Exact semantic reconstruction action of each active parent, in order.
    ///
    /// # Panics
    /// Iteration panics if an independently verified coordinate no longer
    /// resolves in its immutable schema, indicating an implementation invariant
    /// violation. The borrowed record bank cannot change while this view lives.
    pub fn actions(&self) -> impl Iterator<Item = &ExecutionAction> {
        self.words
            .chunks_exact(RECORD_WORDS)
            .take(self.active_records as usize)
            .map(|record| {
                self.schema
                    .action_for_coordinate(record[COORDINATE_WORD])
                    .expect("record coordinates were independently verified")
            })
    }
}
