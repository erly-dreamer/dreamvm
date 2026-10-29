//! Execution-word lowering for bounded fused local integer recursion.
//!
//! The compiler checks real current-bank publications, reloads, reduction debits
//! and repeated parked-parent records against exact semantic IR. The consuming
//! integer-body seam retains that canonical packet before codegen rewrites the
//! Context. A closed local entry adapter supplies the actual context fields.
//!
//! Runtime heap qualification, exact generation binding, consumed RunLease and
//! executable-product admission still govern invocation. Compiler receipts and
//! passive physical prefixes do not grant any of those authorities.

use dreamvm_native_statepoint::InitializedIntegerWords as InitializedWords;

use dreamvm_ir::{
    DreamModule, FrameState, FunctionFacts, FunctionIr, Instruction, InstructionOffset,
    InstructionReachability, Register,
};

#[cfg(feature = "canonical-run-jit")]
pub(crate) mod canonical_run_entry_adapter;
#[cfg(feature = "canonical-run-jit")]
pub(crate) mod canonical_run_control;
#[cfg(feature = "canonical-run-jit")]
pub(crate) mod canonical_run_body;
#[cfg(feature = "canonical-run-jit")]
pub(crate) mod canonical_run_verify;
#[cfg(feature = "canonical-run-jit")]
pub(crate) mod canonical_run_invocation;
pub(crate) mod entry_adapter;
mod integer_body;
pub(crate) mod term_control;
pub(crate) mod term_entry_adapter;
#[cfg(feature = "scoped-transaction-jit")]
pub(crate) mod transaction_control;
#[cfg(feature = "scoped-transaction-jit")]
pub(crate) mod transaction_entry_adapter;
pub(crate) use integer_body::{IntegerBodyDraft, lower_integer_body, validate_integer_instruction};

// Initial publication support is bounded independently of the later native
// admission policy. These limits keep this exact dataflow proof small.
const REGISTER_LIMIT: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RecursiveCallPublicationError {
    #[error("execution-word publication requires an admitted fused recursion SCC")]
    NotRecursion,
    #[error("execution-word publication requires a local call")]
    NotLocalCall,
    #[error("execution-word call does not target its exact recursion members")]
    NonmemberCall,
    #[error("execution-word tail call retains a Y frame")]
    TailFrame,
    #[error("execution-word call argument extent exceeds the register namespace")]
    RegisterExtent,
    #[error("execution-word publication offset cannot be represented")]
    Offset,
    #[error("execution-word publication storage reservation failed")]
    Storage,
    #[error("execution-word publication needs exact semantic function facts")]
    Semantic,
    #[error("execution-word publication opcode lacks initialization evidence")]
    UnsupportedInitialization,
    #[error("execution-word publication word is not proven term-initialized")]
    UninitializedWord,
    #[error("execution-word publication initialization proof exceeds its bound")]
    ProofLimit,
    #[error("execution-word body requires the initial fused small-integer shape")]
    UnsupportedIntegerBody,
}

/// Sealed by the actual must-initialized pass, never by a frame-size observation.
struct InitializedCallWords {
    source: InstructionOffset,
    arity: u32,
    y_words: u16,
}

struct FunctionInitialization {
    proof: dreamvm_native_statepoint::IntegerRecursionInitialization,
    calls: Vec<InitializedCallWords>,
}

fn initialized_function_words(
    module: &DreamModule,
    function: &FunctionIr,
    facts: &FunctionFacts,
) -> Result<FunctionInitialization, RecursiveCallPublicationError> {
    let proof = dreamvm_native_statepoint::prove_integer_recursion_initialization(module, function)
        .map_err(|error| match error {
            dreamvm_native_statepoint::IntegerRecursionInitializationRejection::Storage => RecursiveCallPublicationError::Storage,
            dreamvm_native_statepoint::IntegerRecursionInitializationRejection::ProofLimit => RecursiveCallPublicationError::ProofLimit,
            dreamvm_native_statepoint::IntegerRecursionInitializationRejection::UnsupportedInitialization => RecursiveCallPublicationError::UnsupportedInitialization,
            dreamvm_native_statepoint::IntegerRecursionInitializationRejection::Semantic => RecursiveCallPublicationError::Semantic,
        })?;
    if proof.execution() != &facts.compiler_execution_ir() {
        return Err(RecursiveCallPublicationError::Semantic);
    }
    let range = facts.instruction_range();
    let start = range.start.index();
    let count = facts.instructions().len();
    let mut proofs = Vec::new();
    proofs
        .try_reserve_exact(count)
        .map_err(|_| RecursiveCallPublicationError::Storage)?;
    for (local, initialized) in proof.states().iter().enumerate() {
        let Some(initialized) = *initialized else {
            continue;
        };
        let source = InstructionOffset::new(start + local);
        let arity = match module.instructions[source.index()] {
            Instruction::Call { arity, .. } | Instruction::CallOnly { arity, .. } => arity,
            _ => continue,
        };
        let InstructionReachability::Reachable(state) = &facts.instructions()[local].reachability
        else {
            return Err(RecursiveCallPublicationError::Semantic);
        };
        if state.active_handler.is_some() {
            return Err(RecursiveCallPublicationError::UnsupportedInitialization);
        }
        let y_words = match state.frame {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => slots,
        };
        if arity as usize > REGISTER_LIMIT || usize::from(y_words) > REGISTER_LIMIT {
            return Err(RecursiveCallPublicationError::ProofLimit);
        }
        if !(0..arity).all(|index| initialized.contains(Register::X(index as u16)))
            || !(0..y_words).all(|index| initialized.contains(Register::Y(index)))
        {
            return Err(RecursiveCallPublicationError::UninitializedWord);
        }
        proofs.push(InitializedCallWords {
            source,
            arity,
            y_words,
        });
    }
    Ok(FunctionInitialization {
        proof,
        calls: proofs,
    })
}

fn byte_offset(word: u32) -> Result<i32, RecursiveCallPublicationError> {
    word.checked_mul(8)
        .and_then(|bytes| i32::try_from(bytes).ok())
        .ok_or(RecursiveCallPublicationError::Offset)
}

#[cfg(any(
    feature = "scoped-term-control-jit",
    feature = "scoped-transaction-jit"
))]
pub(crate) mod term_invocation;
