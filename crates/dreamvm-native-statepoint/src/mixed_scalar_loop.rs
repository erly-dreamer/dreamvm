//! Source-only admission for mixed Small and canonical CallExt loops.
//!
//! This plan joins the existing term-control source proof to the exact
//! pre-instruction frame and initialization states. It carries no runtime
//! terms, roots, generation lease, or execution permission.

use dreamvm_ir::{
    DreamModule, FrameState, FunctionIr, Instruction, InstructionReachability, InstructionSource,
    Register,
};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::integer_recursion_initialization::{
    IntegerRecursionInitializationRejection, prove_term_control_initialization,
};
use crate::term_control::prepare_mixed_scalar_term_control_plan;
use crate::{
    InitializedIntegerWords, TermControlFlow, TermControlOperation, TermControlPlan,
    TermControlRejection,
};

/// Small operation family a later JIT may lower after proving runtime values
/// are Small. The exact operands remain in the bound original module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixedScalarCandidate {
    /// Canonical move whose source and destination may both be SSA Small values.
    Move,
    /// Integer type guard, direct only when its operand is admitted as Small.
    IsInteger,
    /// BEAM term-order comparison, direct only for two admitted Small values.
    IsGe,
    /// Exact comparison, direct only for two admitted Small values.
    ExactEquality,
    /// Two-argument GC BIF candidate. A JIT BIF table must identify the exact
    /// source as a supported checked Small operation before lowering it.
    GcBif2,
}

/// Frame and term-initialization state immediately before one exact successor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MixedScalarFlowTarget {
    /// Original reachable-site ordinal selected by the source CFG.
    pub ordinal: u32,
    /// Logical frame shape proven before the target instruction.
    pub frame: FrameState,
    /// Canonical terms proven initialized before the target instruction.
    pub initialized: InitializedIntegerWords,
}

impl MixedScalarFlowTarget {
    /// Y-top displacement from a NoFrame entry baseline.
    pub const fn y_top_delta(self) -> u32 {
        match self.frame {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => slots as u32,
        }
    }

    /// Stack-word displacement from a NoFrame entry baseline.
    ///
    /// The saved return word occupies one word in addition to the logical Y
    /// slots. The result is later checked-added to the actual entry baseline.
    pub const fn stack_words_delta(self) -> u32 {
        match self.frame {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => slots as u32 + 1,
        }
    }
}

/// Per-source facts added to the original term-control debit and CFG plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MixedScalarLoopSite {
    /// Exact source identity in the owned compiler execution IR.
    pub source: InstructionSource,
    /// Logical frame shape before this original instruction attempt.
    pub frame_before: FrameState,
    /// Canonical term initialization before this original instruction attempt.
    pub initialized_before: InitializedIntegerWords,
    /// Exact successful successor state, if the source has one.
    pub success: Option<MixedScalarFlowTarget>,
    /// Exact branch-failure successor state, if the source has one.
    pub failure: Option<MixedScalarFlowTarget>,
    /// Optional Small candidate; runtime admission still proves its values.
    pub scalar_candidate: Option<MixedScalarCandidate>,
}

impl MixedScalarLoopSite {
    /// Y-top displacement from a NoFrame entry baseline.
    pub const fn y_top_delta(self) -> u32 {
        match self.frame_before {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => slots as u32,
        }
    }

    /// Stack-word displacement from a NoFrame entry baseline.
    pub const fn stack_words_delta(self) -> u32 {
        match self.frame_before {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => slots as u32 + 1,
        }
    }
}

/// Rejection from the bounded source-only mixed-loop producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MixedScalarLoopRejection {
    /// The exact source or semantic plan could not be rebound.
    #[error("mixed scalar loop source is inconsistent")]
    Semantic,
    /// A source operation, edge, or loop shape is outside the closed plan.
    #[error("mixed scalar loop source shape is unsupported")]
    Unsupported,
    /// A source operand lacks a term-initialization proof.
    #[error("mixed scalar loop source lacks initialization proof")]
    Initialization,
    /// A bounded source-plan allocation failed.
    #[error("mixed scalar loop plan storage failed")]
    Storage,
}

/// Source-derived mixed scalar and canonical CallExt loop plan.
///
/// The retained `TermControlPlan` owns the original source/debit/poll and CFG
/// commitment. This extension adds exact frame and initialization snapshots
/// without changing that plan's existing product contract.
pub struct MixedScalarLoopPlan {
    term_control: TermControlPlan,
    sites: Vec<MixedScalarLoopSite>,
    entry: u32,
    backedge: u32,
    call_ext_sites: u32,
    fingerprint: [u8; 32],
}

impl MixedScalarLoopPlan {
    /// Original term-control source, debit, poll, and CFG authority.
    pub fn term_control(&self) -> &TermControlPlan {
        &self.term_control
    }

    /// Exact mixed-source facts in the same reachable source order.
    pub fn sites(&self) -> &[MixedScalarLoopSite] {
        &self.sites
    }

    /// Original loop entry ordinal.
    pub const fn entry(&self) -> u32 {
        self.entry
    }

    /// The sole exact same-function CallOnly backedge ordinal.
    pub const fn backedge(&self) -> u32 {
        self.backedge
    }

    /// Number of original static CallExt sources routed through the canonical
    /// dispatcher. Dynamic execution can visit a source more than once.
    pub const fn call_ext_sites(&self) -> u32 {
        self.call_ext_sites
    }

    /// Canonical source, frame, initialization, and candidate commitment.
    pub fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }

    /// Retained requested heap payload, including spare source-directory
    /// capacity. Returns `None` if checked geometry overflows.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        let sites = self
            .sites
            .capacity()
            .checked_mul(core::mem::size_of::<MixedScalarLoopSite>())?;
        self.term_control
            .retained_heap_bytes()?
            .checked_add(u64::try_from(sites).ok()?)
    }
}

/// Build the bounded generic mixed-loop source plan.
///
/// The plan admits only a closed source CFG with one exact self-tail edge, at
/// least one canonical `CallExt`, and at least one `GcBif2` scalar candidate.
/// It does not qualify a BIF's arithmetic identity or any runtime Small value;
/// the JIT must join those facts before emission. `Deallocate` and `CallOnly`
/// remain distinct original sites with their own debit and poll obligations.
///
/// # Errors
/// Returns source, shape, initialization, or bounded-storage refusal.
pub fn prepare_mixed_scalar_loop_plan(
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<MixedScalarLoopPlan, MixedScalarLoopRejection> {
    let term_control =
        prepare_mixed_scalar_term_control_plan(module, function).map_err(map_term_rejection)?;
    let execution = term_control.execution();
    let binding = execution
        .bind(module)
        .map_err(|_| MixedScalarLoopRejection::Semantic)?;
    let initialization = prove_term_control_initialization(module, function)
        .map_err(map_initialization_rejection)?;

    let mut sites = Vec::new();
    sites
        .try_reserve_exact(term_control.sites().len())
        .map_err(|_| MixedScalarLoopRejection::Storage)?;

    let mut backedge = None;
    let mut call_ext_sites = 0u32;
    let mut bif2_candidates = 0usize;
    for (ordinal, source_site) in term_control.sites().iter().enumerate() {
        let ordinal_u32 = u32::try_from(ordinal).map_err(|_| MixedScalarLoopRejection::Storage)?;
        if matches!(source_site.flow, TermControlFlow::BeforeInstructionEscape) {
            return Err(MixedScalarLoopRejection::Unsupported);
        }
        let node = execution
            .instruction(source_site.source.offset)
            .filter(|node| node.source == source_site.source)
            .ok_or(MixedScalarLoopRejection::Semantic)?;
        let frame_before = match &node.reachability {
            InstructionReachability::Reachable(state) => state.frame,
            InstructionReachability::Unreachable
            | InstructionReachability::ProofDependent { .. } => {
                return Err(MixedScalarLoopRejection::Semantic);
            }
        };
        let initialized_before = initialization
            .at(source_site.source)
            .ok_or(MixedScalarLoopRejection::Initialization)?;
        let instruction = binding
            .resolve_node(node)
            .ok_or(MixedScalarLoopRejection::Semantic)?;

        let candidate = match instruction {
            Instruction::Move { .. } => Some(MixedScalarCandidate::Move),
            Instruction::IsInteger { .. } => Some(MixedScalarCandidate::IsInteger),
            Instruction::IsGe { .. } => Some(MixedScalarCandidate::IsGe),
            Instruction::IsEqExact { .. } | Instruction::IsNeExact { .. } => {
                Some(MixedScalarCandidate::ExactEquality)
            }
            Instruction::GcBif2 { .. } => Some(MixedScalarCandidate::GcBif2),
            _ => None,
        };
        if candidate == Some(MixedScalarCandidate::GcBif2) {
            bif2_candidates = bif2_candidates
                .checked_add(1)
                .ok_or(MixedScalarLoopRejection::Storage)?;
        }

        let operation = match source_site.flow {
            TermControlFlow::Operation { operation, .. } => Some(operation),
            TermControlFlow::Direct(_) => None,
            TermControlFlow::BeforeInstructionEscape => unreachable!("checked above"),
        };
        match (instruction, operation) {
            (Instruction::Label { .. }, None)
            | (Instruction::Line { .. }, None)
            | (Instruction::DebugLine { .. }, None)
            | (Instruction::FuncInfo { .. }, None)
            | (Instruction::Jump { .. }, None)
            | (Instruction::Move { .. }, Some(TermControlOperation::Move))
            | (
                Instruction::IsEqExact { .. } | Instruction::IsNeExact { .. },
                Some(TermControlOperation::ExactEqualityGuard),
            )
            | (Instruction::IsInteger { .. }, Some(TermControlOperation::IsInteger))
            | (Instruction::IsGe { .. }, Some(TermControlOperation::IsGe))
            | (Instruction::GcBif2 { .. }, Some(TermControlOperation::GcBif2))
            | (Instruction::Allocate { .. }, Some(TermControlOperation::Allocate))
            | (Instruction::Deallocate { .. }, Some(TermControlOperation::Deallocate))
            | (Instruction::CallExt { .. }, Some(TermControlOperation::CallExt))
            | (Instruction::CallOnly { .. }, Some(TermControlOperation::CallOnly))
            | (Instruction::Return, Some(TermControlOperation::Return)) => {}
            _ => return Err(MixedScalarLoopRejection::Unsupported),
        }

        if matches!(operation, Some(TermControlOperation::CallExt)) {
            call_ext_sites = call_ext_sites
                .checked_add(1)
                .ok_or(MixedScalarLoopRejection::Storage)?;
        }
        if matches!(operation, Some(TermControlOperation::CallOnly)) {
            match source_site.flow {
                TermControlFlow::Operation {
                    operation: TermControlOperation::CallOnly,
                    success: Some(target),
                    failure: None,
                } if target == term_control.entry() && backedge.is_none() => {
                    backedge = Some(ordinal_u32);
                }
                _ => return Err(MixedScalarLoopRejection::Unsupported),
            }
        }

        let (success_ordinal, failure_ordinal) = match source_site.flow {
            TermControlFlow::Direct(target) => (Some(target), None),
            TermControlFlow::Operation {
                success, failure, ..
            } => (success, failure),
            TermControlFlow::BeforeInstructionEscape => unreachable!("checked above"),
        };
        let success = success_ordinal
            .map(|target| flow_target(&term_control, &initialization, target))
            .transpose()?;
        let failure = failure_ordinal
            .map(|target| flow_target(&term_control, &initialization, target))
            .transpose()?;
        sites.push(MixedScalarLoopSite {
            source: source_site.source,
            frame_before,
            initialized_before,
            success,
            failure,
            scalar_candidate: candidate,
        });
    }

    let backedge = backedge.ok_or(MixedScalarLoopRejection::Unsupported)?;
    if call_ext_sites == 0 || bif2_candidates == 0 {
        return Err(MixedScalarLoopRejection::Unsupported);
    }
    if sites
        .get(term_control.entry() as usize)
        .is_none_or(|site| site.frame_before != FrameState::NoFrame)
    {
        return Err(MixedScalarLoopRejection::Unsupported);
    }

    let fingerprint = mixed_loop_fingerprint(&term_control, &sites, backedge, call_ext_sites);
    Ok(MixedScalarLoopPlan {
        entry: term_control.entry(),
        term_control,
        sites,
        backedge,
        call_ext_sites,
        fingerprint,
    })
}

fn flow_target(
    term_control: &TermControlPlan,
    initialization: &crate::IntegerRecursionInitialization,
    ordinal: u32,
) -> Result<MixedScalarFlowTarget, MixedScalarLoopRejection> {
    let target_source = term_control
        .sites()
        .get(ordinal as usize)
        .map(|site| site.source)
        .ok_or(MixedScalarLoopRejection::Semantic)?;
    let execution = term_control.execution();
    let node = execution
        .instruction(target_source.offset)
        .filter(|node| node.source == target_source)
        .ok_or(MixedScalarLoopRejection::Semantic)?;
    let frame = match &node.reachability {
        InstructionReachability::Reachable(state) => state.frame,
        InstructionReachability::Unreachable | InstructionReachability::ProofDependent { .. } => {
            return Err(MixedScalarLoopRejection::Semantic);
        }
    };
    let initialized = initialization
        .at(target_source)
        .ok_or(MixedScalarLoopRejection::Initialization)?;
    Ok(MixedScalarFlowTarget {
        ordinal,
        frame,
        initialized,
    })
}

fn mixed_loop_fingerprint(
    term_control: &TermControlPlan,
    sites: &[MixedScalarLoopSite],
    backedge: u32,
    call_ext_sites: u32,
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"DREAM.mixed-scalar-loop.plan.v1\0");
    digest.update(term_control.fingerprint());
    digest.update(backedge.to_le_bytes());
    digest.update(call_ext_sites.to_le_bytes());
    digest.update((sites.len() as u64).to_le_bytes());
    for (ordinal, site) in sites.iter().enumerate() {
        digest.update((ordinal as u64).to_le_bytes());
        digest.update((site.source.offset.index() as u64).to_le_bytes());
        digest.update([candidate_tag(site.scalar_candidate)]);
        encode_frame(&mut digest, site.frame_before);
        encode_initialization(&mut digest, site.initialized_before);
        encode_target(&mut digest, site.success);
        encode_target(&mut digest, site.failure);
    }
    digest.finalize().into()
}

fn candidate_tag(candidate: Option<MixedScalarCandidate>) -> u8 {
    match candidate {
        None => 0,
        Some(MixedScalarCandidate::Move) => 1,
        Some(MixedScalarCandidate::IsInteger) => 2,
        Some(MixedScalarCandidate::IsGe) => 3,
        Some(MixedScalarCandidate::ExactEquality) => 4,
        Some(MixedScalarCandidate::GcBif2) => 5,
    }
}

fn encode_frame(digest: &mut Sha256, frame: FrameState) {
    match frame {
        FrameState::NoFrame => digest.update([0, 0, 0]),
        FrameState::Open { slots } => {
            digest.update([1]);
            digest.update(slots.to_le_bytes());
        }
    }
}

fn encode_initialization(digest: &mut Sha256, initialized: InitializedIntegerWords) {
    for register in 0..128u16 {
        digest.update([u8::from(initialized.contains(Register::X(register)))]);
    }
    for register in 0..128u16 {
        digest.update([u8::from(initialized.contains(Register::Y(register)))]);
    }
}

fn encode_target(digest: &mut Sha256, target: Option<MixedScalarFlowTarget>) {
    match target {
        None => digest.update([0]),
        Some(target) => {
            digest.update([1]);
            digest.update(target.ordinal.to_le_bytes());
            encode_frame(digest, target.frame);
            encode_initialization(digest, target.initialized);
        }
    }
}

fn map_term_rejection(rejection: TermControlRejection) -> MixedScalarLoopRejection {
    match rejection {
        TermControlRejection::Semantic => MixedScalarLoopRejection::Semantic,
        TermControlRejection::Unsupported => MixedScalarLoopRejection::Unsupported,
        TermControlRejection::Initialization => MixedScalarLoopRejection::Initialization,
        TermControlRejection::Storage => MixedScalarLoopRejection::Storage,
    }
}

fn map_initialization_rejection(
    rejection: IntegerRecursionInitializationRejection,
) -> MixedScalarLoopRejection {
    match rejection {
        IntegerRecursionInitializationRejection::Storage => MixedScalarLoopRejection::Storage,
        IntegerRecursionInitializationRejection::Semantic => MixedScalarLoopRejection::Semantic,
        _ => MixedScalarLoopRejection::Initialization,
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{Operand, Register, lower};
    use dreamvm_loader::parse_beam;

    use super::*;

    fn fixture_module(name: &str) -> DreamModule {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let representation = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("committed pinned BEAM fixture");
        lower(&representation, &bifs).expect("real fixture lowering")
    }

    fn function<'a>(module: &'a DreamModule, name: &str, arity: u32) -> &'a FunctionIr {
        module
            .functions
            .iter()
            .find(|function| {
                function.arity == arity
                    && module
                        .atom(function.name)
                        .is_some_and(|atom| atom.as_str() == name)
            })
            .expect("fixture function")
    }

    #[test]
    fn maintained_mixed_loops_retain_exact_sources_and_frame_transitions() {
        for (fixture, function_name) in
            [("callext_bif_loop", "run"), ("subsys_counters", "add_loop")]
        {
            let module = fixture_module(fixture);
            let function = function(&module, function_name, 2);
            let original_plan = crate::prepare_term_control_plan(&module, function);
            let original_outcome = match &original_plan {
                Ok(plan) => format!("accepted {} source sites", plan.sites().len()),
                Err(rejection) => format!("rejected {rejection:?}"),
            };
            if fixture == "subsys_counters" {
                assert!(
                    matches!(original_plan, Err(TermControlRejection::Unsupported)),
                    "the existing one-slot plan must retain its refusal for {fixture}: {original_outcome}"
                );
            }
            let plan = prepare_mixed_scalar_loop_plan(&module, function).unwrap_or_else(|rejection| {
                panic!(
                    "{fixture}:{function_name} mixed plan rejected {rejection:?}; original plan {original_outcome}"
                )
            });
            assert_eq!(
                plan.sites().len(),
                plan.term_control().sites().len(),
                "every reachable source keeps its own plan record"
            );
            assert!(plan.call_ext_sites() > 0);
            assert!(
                plan.sites()
                    .iter()
                    .any(|site| site.scalar_candidate == Some(MixedScalarCandidate::GcBif2))
            );
            assert_eq!(
                plan.term_control().sites()[plan.backedge() as usize].opcode_debit,
                1,
                "CallOnly retains its original debit"
            );
            assert!(plan.term_control().sites()[plan.backedge() as usize].poll_before_operation);

            let mut saw_open = false;
            let mut saw_close = false;
            let mut initialized_y_moves = [false; 2];
            let expected_y_slots = if fixture == "subsys_counters" { 2 } else { 1 };
            for (ordinal, source_site) in plan.term_control().sites().iter().enumerate() {
                let mixed = &plan.sites()[ordinal];
                let instruction = &module.instructions[source_site.source.offset.index()];
                match instruction {
                    Instruction::Allocate { stack_need, .. } => {
                        let target = mixed.success.expect("Allocate has exact successor");
                        assert_eq!(mixed.frame_before, FrameState::NoFrame);
                        assert_eq!(target.frame, FrameState::Open { slots: *stack_need });
                        for slot in 0..*stack_need {
                            assert!(!target.initialized.contains(Register::Y(slot)));
                        }
                        assert_eq!(target.y_top_delta(), u32::from(*stack_need));
                        assert_eq!(target.stack_words_delta(), u32::from(*stack_need) + 1);
                        saw_open = true;
                    }
                    Instruction::Deallocate { n } => {
                        let target = mixed.success.expect("Deallocate has exact successor");
                        assert_eq!(mixed.frame_before, FrameState::Open { slots: *n });
                        assert_eq!(target.frame, FrameState::NoFrame);
                        assert_eq!(target.y_top_delta(), 0);
                        assert_eq!(target.stack_words_delta(), 0);
                        saw_close = true;
                    }
                    Instruction::Move {
                        src: Operand::Register(_),
                        dst: Register::Y(slot),
                    } => {
                        let FrameState::Open { slots } = mixed.frame_before else {
                            panic!("Y destination requires an open source frame");
                        };
                        assert!(*slot < slots, "Y destination fits the source frame");
                        let target = mixed.success.expect("register Move has exact successor");
                        assert!(target.initialized.contains(Register::Y(*slot)));
                        initialized_y_moves[usize::from(*slot)] = true;
                    }
                    _ => {}
                }
            }
            assert!(
                saw_open && saw_close,
                "the plan proves the bounded source frame deltas"
            );
            assert!(
                initialized_y_moves[..expected_y_slots].iter().all(|seen| *seen),
                "every slot used by the maintained frame is initialized by its exact Move"
            );

            let tail_source = plan.term_control().sites()[plan.backedge() as usize].source;
            let deallocate_source = module.instructions[..tail_source.offset.index()]
                .iter()
                .enumerate()
                .rev()
                .find_map(|(ip, instruction)| {
                    matches!(instruction, Instruction::Deallocate { .. }).then_some(ip)
                })
                .expect("source-atomic Deallocate before CallOnly");
            assert!(module.is_source_atomic_tail_call_deallocation(deallocate_source));
            let deallocate_ordinal = plan
                .term_control()
                .sites()
                .iter()
                .position(|site| site.source.offset.index() == deallocate_source)
                .expect("Deallocate remains its own original site");
            assert_ne!(deallocate_ordinal as u32, plan.backedge());
            assert_eq!(
                plan.term_control().sites()[deallocate_ordinal].opcode_debit,
                0,
                "the zero-cost Deallocate stays separate from CallOnly debit"
            );
        }
    }
}
