//! Backend-neutral native-statepoint schema and fail-closed verification.
//!
//! This crate is deliberately disconnected from generated execution. It
//! consumes [`dreamvm_ir::CompilerExecutionIr`] as the semantic authority, joins only
//! sealed compiler evidence for facts that the IR does not carry, and produces
//! an opaque [`StatepointSchemaCertificate`] only for a complete static schema.
//! The certificate is not native admission: it proves no runtime allocation,
//! location lifetime, publication, lowering, binding, or machine-code fact.
//! Live JIT and static AOT can eventually share this value contract, but no
//! whole-operation compiler path or admission consumer invokes it yet. The
//! actual integer emitter separately consumes sealed initialization, parked-parent
//! and before-instruction reconstruction authorities; those static certificates
//! supply no runtime term, debit, binding or invocation permission.
//!
//! General result construction is intentionally impossible. One narrow shadow
//! producer can populate only whole-instruction backend-dataflow roots, then
//! must return the verifier's rejection while every later evidence family is
//! absent. Whole-operation constructors remain test-only until real compiler
//! allocation, synchronization, and policy authorities land. Hash maps and
//! sets are lookup aids only; source order and supplied inventory order
//! determine descriptor and blocker ordering.
//! Exact semantic actions and effects are owned by each verified descriptor;
//! exception recipes reference that action inventory without borrowing IR.
//! Single-commit effects reject until an exact phase, receipt, and resume
//! authority exists. Schema observations use checked arithmetic, and primary
//! verifier inventories reserve fallibly before population. The aggregate
//! blocker inventory keeps one emergency slot and fallibly reserves before
//! every growth; a failed growth closes the inventory with one typed blocker.

mod verify;
pub use verify::*;
mod blocker;
pub use blocker::*;
mod canonical_encoding;
mod certificate;
pub use certificate::*;
mod compiler_evidence;
pub use compiler_evidence::*;
mod value;
pub use value::*;
mod integer_recursion_before_instruction;
pub use integer_recursion_before_instruction::{
    INTEGER_CURRENT_Y_WORDS, INTEGER_RUNNING_X_WORDS, IntegerRecursionBeforeInstructionEmission,
    IntegerRecursionBeforeInstructionRejection, IntegerRecursionBeforeInstructionSchema,
    IntegerRecursionBeforeInstructionSite, IntegerRecursionInstructionDebit,
    IntegerRecursionStatepointOwnership, NativeIntegerParentWord,
    OwnedIntegerRecursionParentRecords,
    OwnedIntegerRecursionStatepoints, verify_integer_recursion_before_instruction_schema,
};
mod integer_recursion_initialization;
pub use integer_recursion_initialization::{
    InitializedIntegerWords, IntegerRecursionInitialization,
    IntegerRecursionInitializationRejection, prove_integer_recursion_initialization,
};
mod prepared_effect_loop;
pub use prepared_effect_loop::{
    PreparedEffectLoopCallTarget, PreparedEffectLoopGuard, PreparedEffectLoopOperation,
    PreparedEffectLoopPlan, PreparedEffectLoopRegisterState, PreparedEffectLoopRejection,
    PreparedEffectLoopResourceRootRecipe, PreparedEffectLoopShape, PreparedEffectLoopSite,
    PreparedEffectLoopTarget, PreparedEffectLoopValue, prepare_prepared_effect_loop_plan,
};
mod integer_recursion_parents;
// The bounded backend-dataflow audit is an extracted precursor: whole-operation
// evidence constructors stay absent until their compiler authorities land, so
// it is exercised only by focused tests today.
#[allow(dead_code)]
mod liveness;
mod term_control;
pub use integer_recursion_parents::{
    IntegerRecursionParentRejection, IntegerRecursionParentSchema,
    VerifiedIntegerRecursionParentRecords, verify_integer_recursion_parent_schema,
};
pub use term_control::{
    TermControlFlow, TermControlOperation, TermControlPlan, TermControlReadSpan,
    TermControlRejection, TermControlSite, prepare_term_control_plan,
};

#[cfg(test)]
mod tests;
