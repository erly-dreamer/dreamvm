//! Canonical byte encoding of complete semantic IR, shared by the integer
//! packet and term-control fingerprints.

use crate::integer_recursion_before_instruction::IntegerRecursionBeforeInstructionRejection;
use dreamvm_ir::{CompilerExecutionIr, InstructionSource, Register};

// The closed term plan reuses exact semantic encoding without changing integer
// packet bytes or admitting term operations into the integer product.
pub(crate) fn term_control_execution_fingerprint(
    execution: &CompilerExecutionIr,
) -> Result<[u8; 32], IntegerRecursionBeforeInstructionRejection> {
    use sha2::{Digest, Sha256};
    let mut encoding = CanonicalIntegerEncoding(Sha256::new());
    encoding.0.update(b"DREAM.term-control.execution.v1\0");
    encoding.execution_with_term_consumption(execution, true, false)?;
    Ok(encoding.0.finalize().into())
}

pub(crate) fn transaction_execution_fingerprint(
    execution: &CompilerExecutionIr,
) -> Result<[u8; 32], IntegerRecursionBeforeInstructionRejection> {
    use sha2::{Digest, Sha256};
    let mut encoding = CanonicalIntegerEncoding(Sha256::new());
    encoding.0.update(b"DREAM.transaction.execution.v1\0");
    encoding.execution_with_term_consumption(execution, true, true)?;
    Ok(encoding.0.finalize().into())
}

pub(crate) struct CanonicalIntegerEncoding(pub(crate) sha2::Sha256);
impl CanonicalIntegerEncoding {
    pub(crate) fn word(&mut self, value: u64) {
        use sha2::Digest;
        self.0.update(value.to_le_bytes());
    }
    pub(crate) fn length(
        &mut self,
        value: usize,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        self.word(
            u64::try_from(value)
                .map_err(|_| IntegerRecursionBeforeInstructionRejection::Semantic)?,
        );
        Ok(())
    }
    fn bytes(&mut self, value: &[u8]) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        use sha2::Digest;
        self.length(value.len())?;
        self.0.update(value);
        Ok(())
    }
    pub(crate) fn register(&mut self, value: Register) {
        match value {
            Register::X(n) => {
                self.word(1);
                self.word(u64::from(n));
            }
            Register::Y(n) => {
                self.word(2);
                self.word(u64::from(n));
            }
        }
    }
    pub(crate) fn source(
        &mut self,
        value: InstructionSource,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        use dreamvm_ir::BeamSourceIdentity;
        if value.function.module.synthetic_generation().is_some() {
            return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
        }
        match value.function.module.source() {
            BeamSourceIdentity::RawBeam(digest) => self.bytes(digest.as_bytes())?,
            BeamSourceIdentity::Synthetic => {
                return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
            }
        }
        self.word(u64::from(value.function.entry.0));
        self.length(value.offset.index())
    }
    pub(crate) fn execution(
        &mut self,
        execution: &CompilerExecutionIr,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        self.execution_with_term_consumption(execution, false, false)
    }
    fn execution_with_term_consumption(
        &mut self,
        execution: &CompilerExecutionIr,
        term_consumption: bool,
        transaction: bool,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        use dreamvm_ir::*;
        self.source(InstructionSource {
            function: execution.source,
            offset: execution.instruction_range().start,
        })?;
        self.bytes(execution.function.module.as_str().as_bytes())?;
        self.bytes(execution.function.function.as_str().as_bytes())?;
        self.word(u64::from(execution.function.arity));
        self.length(execution.instruction_range().end.index())?;
        if term_consumption && !execution.unresolved_outcomes().is_empty() {
            return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
        }
        self.length(execution.unresolved_outcomes().len())?;
        for proof in execution.unresolved_outcomes() {
            let UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                instruction,
                command,
                remaining,
                gap,
            } = proof
            else {
                return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
            };
            self.word(1);
            self.length(instruction.index())?;
            self.word(u64::from(*command));
            match remaining {
                BsMatchRemainingProof::Unproven => self.word(0),
                BsMatchRemainingProof::Ensured(bits) => {
                    self.word(1);
                    self.word(*bits);
                }
            }
            match gap {
                BsMatchProofGap::SitePrerequisite {
                    gap: InternalSiteProofGap::MatchContextTypeUnavailable,
                } => self.word(1),
                BsMatchProofGap::SitePrerequisite {
                    gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
                } => self.word(2),
                BsMatchProofGap::LivePrefixInitializationUnproven { live } => {
                    self.word(3);
                    self.word(u64::from(*live));
                }
                _ => return Err(IntegerRecursionBeforeInstructionRejection::Semantic),
            }
        }
        self.length(execution.instructions().len())?;
        for node in execution.instructions() {
            self.source(node.source)?;
            match &node.reachability {
                InstructionReachability::Unreachable => self.word(0),
                InstructionReachability::Reachable(state) => {
                    self.word(1);
                    self.frame(state.frame);
                    if !transaction && state.active_handler.is_some() {
                        return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
                    }
                    self.handler(state.active_handler)?;
                }
                InstructionReachability::ProofDependent { .. } => {
                    return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
                }
            }
            for bank in [node.term_uses(), node.term_definitions()] {
                self.registers(bank)?;
            }
            for bank in [node.float_uses(), node.float_definitions()] {
                self.length(bank.len())?;
                for register in bank {
                    self.word(u64::from(register.0));
                }
            }
            self.length(node.effects().len())?;
            for effect in node.effects() {
                self.subsite_mode(effect.subsite, transaction)?;
                self.effect(effect.kind, term_consumption, transaction)?;
            }
            self.length(node.statepoints().len())?;
            for point in node.statepoints() {
                self.source(point.source)?;
                self.subsite_mode(point.subsite, transaction)?;
                self.word(match point.reason {
                    StatepointReason::GarbageCollection => 1,
                    StatepointReason::Call => 2,
                    StatepointReason::OpaqueRuntime => 3,
                    StatepointReason::Suspension => 4,
                    StatepointReason::MailboxCommit => 5,
                    StatepointReason::SendCommit => 6,
                });
                match &point.roots {
                    StatepointRoots::BackendDataflow => self.word(1),
                    StatepointRoots::LiveXPrefix(n) => {
                        self.word(2);
                        self.word(u64::from(*n));
                    }
                    StatepointRoots::Exact(registers) => {
                        self.word(3);
                        self.registers(registers)?;
                    }
                }
            }
            self.length(node.actions().len())?;
            for action in node.actions() {
                self.action_mode(action, term_consumption, transaction)?;
            }
            self.length(node.internal_subsites().len())?;
            for facts in node.internal_subsites() {
                if !transaction
                    && !matches!(
                        facts.site().subsite(),
                        InstructionSubsite::BsMatchCommand(_)
                    )
                {
                    return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
                }
                self.source(facts.site().source())?;
                self.subsite_mode(facts.site().subsite(), transaction)?;
                self.frame(facts.pre_state().frame);
                if !transaction && facts.pre_state().active_handler.is_some() {
                    return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
                }
                self.handler(facts.pre_state().active_handler)?;
                self.length(facts.actions().len())?;
                for action in facts.actions() {
                    self.action_mode(action, term_consumption, transaction)?;
                }
            }
        }
        Ok(())
    }
    fn registers(
        &mut self,
        registers: &[Register],
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        self.length(registers.len())?;
        for register in registers {
            self.register(*register);
        }
        Ok(())
    }
    fn frame(&mut self, frame: dreamvm_ir::FrameState) {
        match frame {
            dreamvm_ir::FrameState::NoFrame => self.word(0),
            dreamvm_ir::FrameState::Open { slots } => {
                self.word(1);
                self.word(u64::from(slots));
            }
        }
    }
    fn handler(
        &mut self,
        handler: Option<dreamvm_ir::HandlerState>,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        let Some(handler) = handler else {
            self.word(0);
            return Ok(());
        };
        self.word(match handler.kind {
            dreamvm_ir::HandlerKind::Catch => 1,
            dreamvm_ir::HandlerKind::Try => 2,
        });
        self.length(handler.target.index())?;
        self.word(u64::from(handler.tag));
        self.frame(handler.restore_frame);
        Ok(())
    }
    fn subsite_mode(
        &mut self,
        subsite: dreamvm_ir::InstructionSubsite,
        transaction: bool,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        match subsite {
            dreamvm_ir::InstructionSubsite::Instruction => {
                self.word(0);
                Ok(())
            }
            dreamvm_ir::InstructionSubsite::BsMatchCommand(command) => {
                self.word(1);
                self.word(u64::from(command));
                Ok(())
            }
            dreamvm_ir::InstructionSubsite::CatchEndStacktrace if transaction => {
                self.word(2);
                Ok(())
            }
            dreamvm_ir::InstructionSubsite::CatchEndExitTuple if transaction => {
                self.word(3);
                Ok(())
            }
            dreamvm_ir::InstructionSubsite::CatchEndStacktrace
            | dreamvm_ir::InstructionSubsite::CatchEndExitTuple => {
                Err(IntegerRecursionBeforeInstructionRejection::Semantic)
            }
        }
    }
    fn effect(
        &mut self,
        effect: dreamvm_ir::SemanticEffectKind,
        term_consumption: bool,
        transaction: bool,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        use dreamvm_ir::*;
        match effect {
            SemanticEffectKind::Heap(HeapEffect::Ensure { words }) => {
                self.word(1);
                self.word(u64::from(words.is_some()));
                self.word(u64::from(words.unwrap_or(0)));
            }
            SemanticEffectKind::Frame(FrameEffect::Open { slots }) => {
                self.word(2);
                self.word(u64::from(slots));
            }
            SemanticEffectKind::Frame(FrameEffect::Close { slots }) => {
                self.word(3);
                self.word(u64::from(slots));
            }
            SemanticEffectKind::RuntimeCall(kind) => {
                self.word(4);
                self.word(match kind {
                    RuntimeCallKind::Local => 1,
                    RuntimeCallKind::External => 2,
                    RuntimeCallKind::Fun => 3,
                    RuntimeCallKind::Apply => 4,
                    RuntimeCallKind::Bif => 5,
                    RuntimeCallKind::Send => 6,
                    RuntimeCallKind::Binary => 7,
                    RuntimeCallKind::Stacktrace => 8,
                });
            }
            SemanticEffectKind::Raise(kind) => {
                self.word(5);
                self.word(match kind {
                    RaiseEffect::May => 1,
                    RaiseEffect::Always => 2,
                });
            }
            SemanticEffectKind::Heap(HeapEffect::Consume(kind)) => {
                if !term_consumption && kind == HeapValueKind::Binary {
                    self.word(6);
                    self.word(3);
                    return Ok(());
                }
                if !term_consumption {
                    return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
                }
                self.word(6);
                self.word(match kind {
                    HeapValueKind::Tuple => 1,
                    HeapValueKind::Map => 2,
                    HeapValueKind::Cons if transaction => 3,
                    HeapValueKind::NativeRecord if transaction => 4,
                    HeapValueKind::Binary if transaction => 5,
                    HeapValueKind::Closure if transaction => 6,
                    HeapValueKind::Float if transaction => 7,
                    HeapValueKind::Stacktrace if transaction => 8,
                    HeapValueKind::Cons
                    | HeapValueKind::NativeRecord
                    | HeapValueKind::Binary
                    | HeapValueKind::Closure
                    | HeapValueKind::Float
                    | HeapValueKind::Stacktrace => {
                        return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
                    }
                });
            }
            SemanticEffectKind::Mailbox(kind) if term_consumption => {
                self.word(7);
                self.word(match kind {
                    MailboxEffect::Inspect => 1,
                    MailboxEffect::Advance => 2,
                    MailboxEffect::Commit => 3,
                    MailboxEffect::Reset => 4,
                });
            }
            SemanticEffectKind::Frame(FrameEffect::Trim { words, remaining })
                if term_consumption =>
            {
                self.word(10);
                self.word(u64::from(words));
                self.word(u64::from(remaining));
            }
            SemanticEffectKind::Handler(effect) if transaction => {
                self.word(11);
                let (kind, family, tag) = match effect {
                    HandlerEffect::Install { kind, tag } => (1, kind, tag),
                    HandlerEffect::Consume { kind, tag } => (2, kind, tag),
                };
                self.word(kind);
                self.word(match family {
                    HandlerKind::Catch => 1,
                    HandlerKind::Try => 2,
                });
                self.word(u64::from(tag));
            }
            SemanticEffectKind::ReceiveMarker(effect) if transaction => {
                self.word(12);
                self.word(match effect {
                    ReceiveMarkerEffect::Reserve => 1,
                    ReceiveMarkerEffect::Bind => 2,
                    ReceiveMarkerEffect::Clear => 3,
                    ReceiveMarkerEffect::Use => 4,
                });
            }
            SemanticEffectKind::SendCommit if term_consumption => self.word(8),
            SemanticEffectKind::Suspend if term_consumption => self.word(9),
            SemanticEffectKind::Frame(FrameEffect::Trim { .. })
            | SemanticEffectKind::Handler(_)
            | SemanticEffectKind::Mailbox(_)
            | SemanticEffectKind::ReceiveMarker(_)
            | SemanticEffectKind::SendCommit
            | SemanticEffectKind::Suspend => {
                return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
            }
        }
        Ok(())
    }
    fn target(
        &mut self,
        target: &dreamvm_ir::CallTarget,
        transaction: bool,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        use dreamvm_ir::CallTarget;
        match target {
            CallTarget::Local { label, arity } => {
                self.word(1);
                self.word(u64::from(label.0));
                self.word(u64::from(*arity));
            }
            CallTarget::External { target } => {
                self.word(2);
                self.bytes(target.module.as_str().as_bytes())?;
                self.bytes(target.function.as_str().as_bytes())?;
                self.word(u64::from(target.arity));
            }
            CallTarget::Bif { target } => {
                self.word(3);
                self.bytes(target.module.as_str().as_bytes())?;
                self.bytes(target.function.as_str().as_bytes())?;
                self.word(u64::from(target.arity));
            }
            CallTarget::Fun { arity } if transaction => {
                self.word(4);
                self.word(u64::from(*arity));
            }
            CallTarget::Apply { arity } if transaction => {
                self.word(5);
                self.word(u64::from(*arity));
            }
            CallTarget::Fun { .. } | CallTarget::Apply { .. } => {
                return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
            }
        }
        Ok(())
    }
    pub(crate) fn action(
        &mut self,
        action: &dreamvm_ir::ExecutionAction,
        term_consumption: bool,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        self.action_mode(action, term_consumption, false)
    }
    fn action_mode(
        &mut self,
        action: &dreamvm_ir::ExecutionAction,
        term_consumption: bool,
        transaction: bool,
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        use dreamvm_ir::*;
        self.source(action.source.source())?;
        self.subsite_mode(action.source.subsite(), transaction)?;
        self.word(u64::from(action.target.is_some()));
        if let Some(target) = action.target {
            self.source(target.source())?;
            self.subsite_mode(target.subsite(), transaction)?;
        }
        match &action.kind {
            ControlFlowEdgeKind::FallThrough => self.word(1),
            ControlFlowEdgeKind::BranchFailure => self.word(2),
            ControlFlowEdgeKind::Jump => self.word(3),
            ControlFlowEdgeKind::Return => self.word(4),
            ControlFlowEdgeKind::ExceptionEscape => self.word(5),
            ControlFlowEdgeKind::CallReturn { target } => {
                self.word(6);
                self.target(target, transaction)?;
            }
            ControlFlowEdgeKind::TailTransfer { target } => {
                self.word(7);
                self.target(target, transaction)?;
            }
            ControlFlowEdgeKind::SelectCase { index } => {
                self.word(8);
                self.word(u64::from(*index));
            }
            ControlFlowEdgeKind::SelectDefault => self.word(9),
            ControlFlowEdgeKind::Resume {
                kind: ResumeKind::RuntimeCompletion,
            } => {
                self.word(10);
                self.word(1);
            }
            ControlFlowEdgeKind::Resume {
                kind: ResumeKind::Message,
            } if term_consumption => {
                self.word(10);
                self.word(2);
            }
            ControlFlowEdgeKind::ExceptionToHandler { kind } if transaction => {
                self.word(11);
                self.word(match kind {
                    HandlerKind::Catch => 1,
                    HandlerKind::Try => 2,
                });
            }
            ControlFlowEdgeKind::Resume {
                kind: ResumeKind::Timeout,
            } if transaction => {
                self.word(10);
                self.word(3);
            }
            ControlFlowEdgeKind::ExceptionToHandler { .. }
            | ControlFlowEdgeKind::Resume {
                kind: ResumeKind::Message | ResumeKind::Timeout,
            } => {
                return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
            }
        }
        self.registers(action.transfer.term_definitions())?;
        self.length(action.transfer.float_definitions().len())?;
        for register in action.transfer.float_definitions() {
            self.word(u64::from(register.0));
        }
        match action.transfer.x_clobber {
            XRegisterClobber::Preserve => self.word(0),
            XRegisterClobber::From(n) => {
                self.word(1);
                self.word(u64::from(n));
            }
        }
        self.word(match action.transfer.float_clobber {
            FloatRegisterClobber::Preserve => 0,
            FloatRegisterClobber::All => 1,
        });
        match &action.transfer.frame {
            FrameTransfer::Preserve => self.word(0),
            FrameTransfer::Open { slots } => {
                self.word(1);
                self.word(u64::from(*slots));
            }
            FrameTransfer::Close { slots } => {
                self.word(2);
                self.word(u64::from(*slots));
            }
            FrameTransfer::Trim { words, remaining } if term_consumption => {
                self.word(3);
                self.word(u64::from(*words));
                self.word(u64::from(*remaining));
            }
            FrameTransfer::Restore(restore) if transaction => {
                self.word(4);
                self.word(u64::from(restore.source_slots()));
                self.word(u64::from(restore.restored_slots()));
            }
            FrameTransfer::Trim { .. }
            | FrameTransfer::Restore(_)
            | FrameTransfer::ProofDependent { .. } => {
                return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
            }
        }
        Ok(())
    }
}
