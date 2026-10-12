//! Backend-neutral native-statepoint schema and fail-closed verification.
//!
//! This crate is deliberately disconnected from generated execution. It
//! consumes [`CompilerExecutionIr`] as the semantic authority, joins only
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

// Whole-operation evidence constructors remain absent until their compiler
// authorities land. Integer reconstruction has narrow production consumers. The extracted precursor therefore retains data
// and the bounded audit that are currently exercised only by focused tests.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::ops::Range;

use dreamvm_ir::{
    CompilerExecutionIr, ControlFlowEdgeKind, ExecutionAction, ExecutionStatepoint, FReg,
    FunctionSourceIdentity, InstructionOffset, InstructionReachability, InstructionSite,
    InstructionSource, InstructionState, InstructionSubsite, InstructionSubsiteFacts,
    MailboxEffect, Register, SemanticEffect, SemanticEffectKind, StatepointReason, StatepointRoots,
    UnresolvedOutcomeProof,
};
use thiserror::Error;

mod integer_recursion_before_instruction;
pub use integer_recursion_before_instruction::{
    IntegerRecursionBeforeInstructionEmission, IntegerRecursionBeforeInstructionRejection,
    IntegerRecursionBeforeInstructionSchema, IntegerRecursionBeforeInstructionSite,
    IntegerRecursionInstructionDebit, IntegerRecursionStatepointOwnership,
    OwnedIntegerRecursionParentRecords, OwnedIntegerRecursionStatepoints,
    verify_integer_recursion_before_instruction_schema,
};
mod integer_recursion_initialization;
pub use integer_recursion_initialization::{
    InitializedIntegerWords, IntegerRecursionInitialization,
    IntegerRecursionInitializationRejection, prove_integer_recursion_initialization,
};
mod borrowed_loop;
mod integer_recursion_parents;
mod liveness;
mod term_control;
pub use borrowed_loop::{
    BorrowedLoopBif, BorrowedLoopGuard, BorrowedLoopOperand, BorrowedLoopOperation,
    BorrowedLoopPlan, BorrowedLoopRegisterState, BorrowedLoopRejection, BorrowedLoopShape,
    BorrowedLoopSite, BorrowedLoopTarget, BorrowedLoopValue, prepare_borrowed_loop_plan,
};
pub use integer_recursion_parents::{
    IntegerRecursionParentRejection, IntegerRecursionParentSchema,
    VerifiedIntegerRecursionParentRecords, verify_integer_recursion_parent_schema,
};
pub use term_control::{
    TermControlFlow, TermControlOperation, TermControlPlan, TermControlReadSpan,
    TermControlRejection, TermControlSite, prepare_term_control_plan,
};

/// Current static statepoint descriptor schema.
pub const STATEPOINT_SCHEMA_VERSION: StatepointSchemaVersion = StatepointSchemaVersion::V1;

/// Word alignment a future V1 runtime storage binding must prove.
pub const STATEPOINT_ROOT_ALIGNMENT: usize = 8;

/// Version of the product-neutral static descriptor and verifier contract.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatepointSchemaVersion(u16);

impl StatepointSchemaVersion {
    /// First descriptor schema selected by the native-statepoint design.
    pub const V1: Self = Self(1);

    /// Return the persistent numeric vocabulary value.
    pub const fn get(self) -> u16 {
        self.0
    }
}

/// Dense descriptor identifier within one verified definition.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StaticStatepointId(u32);

impl StaticStatepointId {
    /// Return the canonical source-order ordinal.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Representation of one logical value at a native statepoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointValueRepresentation {
    /// Copyable DREAM term word, including immediate and external forms.
    TermWord,
    /// Unboxed signed integer.
    UnboxedInteger,
    /// Unboxed IEEE-754 float.
    UnboxedFloat,
    /// Non-term machine word used by a cursor or epoch.
    MachineWord,
}

/// Stable logical value named by a static descriptor inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointValue {
    /// Logical BEAM X or Y term register.
    TermRegister(Register),
    /// Logical BEAM float register.
    FloatRegister(FReg),
    /// Compiler-created value with an exact representation.
    CompilerValue {
        /// Definition-local compiler value ordinal.
        ordinal: u32,
        /// Representation retained across the statepoint.
        representation: StatepointValueRepresentation,
    },
    /// Result defined by one typed runtime helper.
    HelperResult {
        /// Statepoint-local helper result ordinal.
        ordinal: u16,
        /// Representation retained across the statepoint.
        representation: StatepointValueRepresentation,
    },
    /// Process-owned continuation value.
    Continuation {
        /// Statepoint-local continuation field ordinal.
        ordinal: u16,
        /// Representation retained across the statepoint.
        representation: StatepointValueRepresentation,
    },
    /// Non-term exception-class code used by runtime reconstruction.
    ExceptionClassCode,
    /// Exception reason term.
    ExceptionReason,
    /// Materialized exception stacktrace term.
    ExceptionTraceTerm,
    /// Non-term raw exception trace handle.
    ExceptionTraceHandle,
    /// Native reduction cursor.
    ReductionCursor,
    /// Monotonic interrupt epoch.
    InterruptEpoch,
}

impl StatepointValue {
    /// Return the representation required for this logical value.
    pub const fn representation(self) -> StatepointValueRepresentation {
        match self {
            Self::TermRegister(_) | Self::ExceptionReason | Self::ExceptionTraceTerm => {
                StatepointValueRepresentation::TermWord
            }
            Self::FloatRegister(_) => StatepointValueRepresentation::UnboxedFloat,
            Self::CompilerValue { representation, .. }
            | Self::HelperResult { representation, .. }
            | Self::Continuation { representation, .. } => representation,
            Self::ExceptionClassCode
            | Self::ExceptionTraceHandle
            | Self::ReductionCursor
            | Self::InterruptEpoch => StatepointValueRepresentation::MachineWord,
        }
    }
}

/// Mutability promised by a compiler-selected storage location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointLocationMutability {
    /// Runtime code may rewrite the slot in place.
    Writable,
    /// The location is immutable for the activation lifetime.
    ReadOnly,
}

/// Typed process-owned field available to static materialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointResidentField {
    /// Non-term exception class code.
    ExceptionClassCode,
    /// Exception reason root.
    ExceptionReason,
    /// Materialized exception trace term.
    ExceptionTraceTerm,
    /// Non-term exception trace handle.
    ExceptionTraceHandle,
    /// Pending helper result.
    HelperResult(u16),
    /// Compiler-defined continuation field.
    Continuation(u16),
}

impl StatepointResidentField {
    fn accepts(self, value: StatepointValue) -> bool {
        match (self, value) {
            (Self::ExceptionClassCode, StatepointValue::ExceptionClassCode)
            | (Self::ExceptionReason, StatepointValue::ExceptionReason)
            | (Self::ExceptionTraceTerm, StatepointValue::ExceptionTraceTerm)
            | (Self::ExceptionTraceHandle, StatepointValue::ExceptionTraceHandle) => true,
            (Self::HelperResult(field), StatepointValue::HelperResult { ordinal, .. })
            | (Self::Continuation(field), StatepointValue::Continuation { ordinal, .. }) => {
                field == ordinal
            }
            _ => false,
        }
    }
}

/// Canonical storage or reconstruction location for one logical value.
///
/// The enum contains no address. Slot and field ordinals are stable compiler
/// vocabulary that a later binding may project into one running activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointLocation {
    /// Scheduler-local running X-register term bank.
    RunningXBank {
        /// Logical X-register index in the bank.
        index: u16,
    },
    /// Definition-local activation spill indexed in 8-byte words.
    ActivationWordSpill {
        /// Canonical 8-byte word ordinal.
        word: u32,
        /// Representation stored in the slot.
        representation: StatepointValueRepresentation,
        /// Whether runtime code may rewrite the slot.
        mutability: StatepointLocationMutability,
    },
    /// Typed process-owned resident field indexed as one 8-byte word.
    ResidentWordField {
        /// Canonical resident field.
        field: StatepointResidentField,
        /// Representation stored in the field.
        representation: StatepointValueRepresentation,
        /// Whether runtime code may rewrite the field.
        mutability: StatepointLocationMutability,
    },
    /// Immutable literal resolved through a future exact code binding.
    BindingLiteral {
        /// Definition-local literal ordinal.
        ordinal: u32,
    },
    /// Immutable representation-typed constant.
    Constant {
        /// Stable raw bits.
        bits: u64,
        /// Representation of those bits.
        representation: StatepointValueRepresentation,
    },
}

impl StatepointLocation {
    const fn representation(self) -> StatepointValueRepresentation {
        match self {
            Self::RunningXBank { .. } | Self::BindingLiteral { .. } => {
                StatepointValueRepresentation::TermWord
            }
            Self::ActivationWordSpill { representation, .. }
            | Self::ResidentWordField { representation, .. }
            | Self::Constant { representation, .. } => representation,
        }
    }

    const fn mutability(self) -> StatepointLocationMutability {
        match self {
            Self::RunningXBank { .. } => StatepointLocationMutability::Writable,
            Self::ActivationWordSpill { mutability, .. }
            | Self::ResidentWordField { mutability, .. } => mutability,
            Self::BindingLiteral { .. } | Self::Constant { .. } => {
                StatepointLocationMutability::ReadOnly
            }
        }
    }
}

/// One exact logical-value to canonical-location assignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatepointValueLocation {
    /// Logical value being materialized.
    pub value: StatepointValue,
    /// Canonical typed location selected by the compiler.
    pub location: StatepointLocation,
}

/// One process-resident word declared by the static storage plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatepointResidentSlot {
    /// Typed resident field.
    pub field: StatepointResidentField,
    /// Representation stored in the field.
    pub representation: StatepointValueRepresentation,
    /// Whether runtime code may rewrite the field.
    pub mutability: StatepointLocationMutability,
}

/// Static storage bounds checked by the schema verifier.
///
/// Word ordinals make offset alignment mechanical. A future runtime binding
/// must still prove that the actual bank, spill base, and resident object are
/// aligned, allocated for these extents, and live for the operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatepointStorageLayout {
    running_x_words: u32,
    activation_spill_words: u32,
    resident_slots: Box<[StatepointResidentSlot]>,
}

/// Runtime execution field synchronized at a statepoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointExecutionField {
    /// Process heap allocation cursor.
    HeapCursor,
    /// Logical stack or frame cursor.
    StackCursor,
    /// Remaining reduction budget.
    ReductionBudget,
    /// Monotonic interrupt epoch.
    InterruptEpoch,
    /// Single-commit effect phase.
    EffectPhase,
    /// Mailbox scan or selected-message cursor.
    MailboxCursor,
    /// Pending exception state.
    ExceptionState,
    /// Selected typed action.
    ActionState,
    /// Compiler-defined helper field.
    HelperField(u16),
}

/// Published source for one runtime synchronization input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointSyncInputSource {
    /// The matching field from the published execution state.
    ExecutionField(StatepointExecutionField),
    /// One descriptor-materialized logical value.
    MaterializedValue(StatepointValue),
}

/// One input field and the source that publishes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatepointSyncInput {
    /// Runtime field read by the operation.
    pub field: StatepointExecutionField,
    /// Exact published source.
    pub source: StatepointSyncInputSource,
}

/// Declared writer for one runtime synchronization output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointSyncOutputWriter {
    /// The typed runtime operation writes the field.
    RuntimeOperation,
    /// One semantic action writes the field during reconstruction.
    Action(StaticActionId),
}

/// One output field and its declared writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatepointSyncOutput {
    /// Runtime field written by the operation or action.
    pub field: StatepointExecutionField,
    /// Exact declared writer.
    pub writer: StatepointSyncOutputWriter,
}

/// Semantic resume point derived from one authoritative CFG action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StaticResumePoint {
    /// Resume at the exact target instruction subsite.
    Site(InstructionSite),
    /// Leave the current function through the named outcome family.
    LeaveFunction,
}

/// Statepoint-site-local semantic action ordinal.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StaticActionId(u32);

impl StaticActionId {
    /// Return the canonical action ordinal at the statepoint site.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Statepoint-subsite-local semantic effect ordinal.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StaticEffectId(u32);

impl StaticEffectId {
    /// Return the canonical effect ordinal after subsite filtering.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Complete reconstruction requirement for one reachable semantic action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatepointActionRequirement {
    action: StaticActionId,
    semantic: ExecutionAction,
    resume: StaticResumePoint,
    materialize: Box<[StatepointValue]>,
}

impl StatepointActionRequirement {
    /// Return the ordinal of the exact action in [`CompilerExecutionIr`].
    pub const fn action(&self) -> StaticActionId {
        self.action
    }

    /// Return the exact source-attributed semantic action retained from IR.
    pub const fn semantic(&self) -> &ExecutionAction {
        &self.semantic
    }

    /// Return the resume point derived from the action target.
    pub const fn resume(&self) -> StaticResumePoint {
        self.resume
    }

    /// Return the exact values the compiler says reconstruct this action.
    pub const fn materialize(&self) -> &[StatepointValue] {
        &self.materialize
    }
}

/// Protocol class required for one semantic effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointEffectProtocol {
    /// VM-private mutation with no externally visible commit.
    InternalMutation,
    /// Runtime call boundary whose outcome is represented by typed actions.
    RuntimeBoundary,
    /// Externally visible effect with one prepare/commit boundary.
    SingleCommit,
    /// Process suspension boundary.
    Suspension,
    /// Exception construction or transfer boundary.
    Exception,
}

/// Exact semantic effect and the protocol selected for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatepointEffectRequirement {
    /// Ordinal of the exact subsite effect in the authoritative execution IR.
    effect: StaticEffectId,
    /// Exact source-subsite semantic effect retained from execution IR.
    semantic: SemanticEffect,
    /// Required compiler/runtime protocol class.
    protocol: StatepointEffectProtocol,
}

impl StatepointEffectRequirement {
    /// Return the ordinal of the exact subsite effect in execution IR.
    pub const fn effect(&self) -> StaticEffectId {
        self.effect
    }

    /// Return the exact semantic effect retained from execution IR.
    pub const fn semantic(&self) -> SemanticEffect {
        self.semantic
    }

    /// Return the required compiler/runtime protocol class.
    pub const fn protocol(&self) -> StatepointEffectProtocol {
        self.protocol
    }
}

/// Explicit reduction rule supplied by the compiler policy layer.
///
/// `CompilerExecutionIr` deliberately does not own reduction costs, so the
/// verifier never invents one from an opcode family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointReductionRule {
    /// Charge an exact fixed amount before the runtime operation.
    ExactBefore(u32),
    /// The typed runtime helper reports the exact executed charge.
    RuntimeReported,
    /// This boundary adds no charge under an explicit compiler policy.
    NoAdditionalCharge,
}

/// Explicit interrupt policy supplied by the compiler policy layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointInterruptRule {
    /// Poll before entering the runtime operation.
    PollBefore,
    /// Poll after the runtime operation and before continuing generated code.
    PollAfter,
    /// An enclosing poll covers at most the stated native reductions.
    CoveredByBoundedRegion {
        /// Maximum work before the enclosing poll is observed.
        max_reductions: u32,
    },
}

/// Exception reconstruction required at a static statepoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatepointExceptionRequirement {
    /// No semantic exception edge or raise effect exists at this site.
    NotApplicable,
    /// Exact exception actions and their materialized reconstruction values.
    Reconstruct {
        /// Verified references into the descriptor's exact action inventory.
        /// Each referenced requirement owns its complete `ExecutionAction`.
        actions: Box<[StaticActionId]>,
        /// Exact values selected by the compiler's exception recipe.
        materialize: Box<[StatepointValue]>,
    },
}

/// One complete, immutable static statepoint descriptor.
///
/// Fields are private so a caller cannot construct a descriptor that merely
/// resembles a semantic function. Only [`verify_statepoint_schema`] may
/// produce this value. This precursor is not a runtime-bound descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticStatepointDescriptor {
    schema: StatepointSchemaVersion,
    id: StaticStatepointId,
    source: InstructionSource,
    subsite: InstructionSubsite,
    reason: StatepointReason,
    pre_state: InstructionState,
    storage: StatepointStorageLayout,
    roots: Box<[StatepointValue]>,
    materialize: Box<[StatepointValue]>,
    sync_in: Box<[StatepointSyncInput]>,
    sync_out: Box<[StatepointSyncOutput]>,
    reload: Box<[StatepointValue]>,
    locations: Box<[StatepointValueLocation]>,
    actions: Box<[StatepointActionRequirement]>,
    effects: Box<[StatepointEffectRequirement]>,
    reduction: StatepointReductionRule,
    interrupt: StatepointInterruptRule,
    exception: StatepointExceptionRequirement,
}

impl StaticStatepointDescriptor {
    /// Return the schema version verified for this descriptor.
    pub const fn schema(&self) -> StatepointSchemaVersion {
        self.schema
    }

    /// Return the canonical source-order descriptor identifier.
    pub const fn id(&self) -> StaticStatepointId {
        self.id
    }

    /// Return the source instruction identity.
    pub const fn source(&self) -> InstructionSource {
        self.source
    }

    /// Return the instruction-local subsite.
    pub const fn subsite(&self) -> InstructionSubsite {
        self.subsite
    }

    /// Return the semantic statepoint reason.
    pub const fn reason(&self) -> StatepointReason {
        self.reason
    }

    /// Return the exact structural state before the statepoint subsite.
    pub const fn pre_state(&self) -> InstructionState {
        self.pre_state
    }

    /// Return the verified static storage bounds.
    pub const fn storage(&self) -> &StatepointStorageLayout {
        &self.storage
    }

    /// Return the exact dynamic term-root inventory.
    pub const fn roots(&self) -> &[StatepointValue] {
        &self.roots
    }

    /// Return the exact reconstruction inventory.
    pub const fn materialize(&self) -> &[StatepointValue] {
        &self.materialize
    }

    /// Return the exact runtime input synchronization inventory.
    pub const fn sync_in(&self) -> &[StatepointSyncInput] {
        &self.sync_in
    }

    /// Return the exact runtime output synchronization inventory.
    pub const fn sync_out(&self) -> &[StatepointSyncOutput] {
        &self.sync_out
    }

    /// Return the exact continue-edge reload inventory.
    pub const fn reload(&self) -> &[StatepointValue] {
        &self.reload
    }

    /// Return the canonical location assignment for every materialized value.
    pub const fn locations(&self) -> &[StatepointValueLocation] {
        &self.locations
    }

    /// Return the exhaustive semantic action requirements.
    pub const fn actions(&self) -> &[StatepointActionRequirement] {
        &self.actions
    }

    /// Return the exact semantic effect requirements.
    pub const fn effects(&self) -> &[StatepointEffectRequirement] {
        &self.effects
    }

    /// Return the explicit reduction rule.
    pub const fn reduction(&self) -> StatepointReductionRule {
        self.reduction
    }

    /// Return the explicit interrupt rule.
    pub const fn interrupt(&self) -> StatepointInterruptRule {
        self.interrupt
    }

    /// Return the exact exception requirement.
    pub const fn exception(&self) -> &StatepointExceptionRequirement {
        &self.exception
    }
}

/// Exact backend-dataflow register result before instruction definitions and
/// outcome commit at one whole-instruction semantic statepoint.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompilerDataflowRootResult {
    source: InstructionSource,
    subsite: InstructionSubsite,
    timing: CompilerDataflowRootTiming,
    roots: Vec<Register>,
}

/// Exact semantic phase owned by compiler dataflow roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompilerDataflowRootTiming {
    /// Immediately before instruction definitions and outcome commit.
    BeforeInstruction,
}

#[cfg(test)]
impl CompilerDataflowRootResult {
    fn exact(statepoint: &ExecutionStatepoint, roots: impl Into<Vec<Register>>) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            timing: CompilerDataflowRootTiming::BeforeInstruction,
            roots: roots.into(),
        }
    }
}

/// Exact non-register dynamic term roots found by compiler liveness.
///
/// Every compiler-created live `TermWord`, including exception and helper
/// values, must be named here. V1 has no immediate/literal exclusion proof, so
/// every such value remains a mutable root. There is intentionally no
/// production constructor until the shared AOT/JIT liveness pass owns this
/// evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompilerAdditionalTermRootResult {
    source: InstructionSource,
    subsite: InstructionSubsite,
    roots: Box<[StatepointValue]>,
}

#[cfg(test)]
impl CompilerAdditionalTermRootResult {
    fn exact(statepoint: &ExecutionStatepoint, roots: impl Into<Box<[StatepointValue]>>) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            roots: roots.into(),
        }
    }
}

/// Compiler-supplied reconstruction details for one semantic CFG action.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompilerActionReconstruction {
    /// Instruction-local ordinal of the exact IR action.
    action: StaticActionId,
    /// Logical values needed to reconstruct that action.
    materialize: Box<[StatepointValue]>,
}

#[cfg(test)]
impl CompilerActionReconstruction {
    fn exact(action: StaticActionId, materialize: impl Into<Box<[StatepointValue]>>) -> Self {
        Self {
            action,
            materialize: materialize.into(),
        }
    }
}

/// Compiler-supplied protocol for one exact semantic effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CompilerEffectResolution {
    /// Subsite-local ordinal of the exact IR effect.
    effect: StaticEffectId,
    /// Protocol selected for the effect.
    protocol: StatepointEffectProtocol,
}

#[cfg(test)]
impl CompilerEffectResolution {
    const fn exact(effect: StaticEffectId, protocol: StatepointEffectProtocol) -> Self {
        Self { effect, protocol }
    }
}

/// Static storage bounds emitted by the compiler's allocation plan.
///
/// There is no production constructor until post-allocation lowering can
/// supply these facts from one shared AOT/JIT authority.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompilerStorageLayoutResolution {
    source: InstructionSource,
    subsite: InstructionSubsite,
    layout: StatepointStorageLayout,
}

#[cfg(test)]
impl CompilerStorageLayoutResolution {
    fn exact(
        statepoint: &ExecutionStatepoint,
        running_x_words: u32,
        activation_spill_words: u32,
        resident_slots: impl Into<Box<[StatepointResidentSlot]>>,
    ) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            layout: StatepointStorageLayout {
                running_x_words,
                activation_spill_words,
                resident_slots: resident_slots.into(),
            },
        }
    }
}

/// Exact synchronization inventory and its source/writer attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompilerSynchronizationResolution {
    source: InstructionSource,
    subsite: InstructionSubsite,
    inputs: Box<[StatepointSyncInput]>,
    outputs: Box<[StatepointSyncOutput]>,
}

#[cfg(test)]
impl CompilerSynchronizationResolution {
    fn exact(
        statepoint: &ExecutionStatepoint,
        inputs: impl Into<Box<[StatepointSyncInput]>>,
        outputs: impl Into<Box<[StatepointSyncOutput]>>,
    ) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            inputs: inputs.into(),
            outputs: outputs.into(),
        }
    }
}

/// Shared compiler-policy decision for reductions and interrupt coverage.
///
/// These choices cannot be inferred from an opcode or supplied as independent
/// flags. The sealed value binds both decisions to one exact statepoint. No
/// production constructor exists until the shared policy pass is implemented.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompilerStatepointPolicy {
    source: InstructionSource,
    subsite: InstructionSubsite,
    reduction: StatepointReductionRule,
    interrupt: StatepointInterruptRule,
}

#[cfg(test)]
impl CompilerStatepointPolicy {
    const fn exact(
        statepoint: &ExecutionStatepoint,
        reduction: StatepointReductionRule,
        interrupt: StatepointInterruptRule,
    ) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            reduction,
            interrupt,
        }
    }
}

/// Compiler-supplied exception reconstruction policy.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CompilerExceptionResolution {
    kind: CompilerExceptionResolutionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CompilerExceptionResolutionKind {
    /// The compiler explicitly finds no exception reconstruction at the site.
    NotApplicable,
    /// The compiler supplies the exact values used to reconstruct an
    /// exception action.
    Reconstruct {
        /// Exact exception materialization inventory.
        materialize: Box<[StatepointValue]>,
    },
}

#[cfg(test)]
impl CompilerExceptionResolution {
    const fn not_applicable() -> Self {
        Self {
            kind: CompilerExceptionResolutionKind::NotApplicable,
        }
    }

    fn reconstruct(materialize: impl Into<Box<[StatepointValue]>>) -> Self {
        Self {
            kind: CompilerExceptionResolutionKind::Reconstruct {
                materialize: materialize.into(),
            },
        }
    }
}

/// Incomplete compiler result presented to the fail-closed verifier.
///
/// Every optional field distinguishes "the compiler proved an empty set" from
/// "the producer has not supplied this fact." The verifier never fills an
/// absent inventory with a conservative approximation.
///
/// Private fields plus the absence of general-purpose constructors keep this
/// type unconstructible outside its owning analyses. The narrow liveness audit
/// constructs it beside the real backend-dataflow producer with every other
/// evidence family absent. Later producers must follow that pattern rather
/// than exposing builders or setters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatepointCompilerResult {
    statepoint: ExecutionStatepoint,
    backend_dataflow: Option<CompilerDataflowRootResult>,
    additional_term_roots: Option<CompilerAdditionalTermRootResult>,
    storage: Option<CompilerStorageLayoutResolution>,
    materialize: Option<Box<[StatepointValue]>>,
    synchronization: Option<CompilerSynchronizationResolution>,
    reload: Option<Box<[StatepointValue]>>,
    locations: Option<Box<[StatepointValueLocation]>>,
    actions: Option<Box<[CompilerActionReconstruction]>>,
    effects: Option<Box<[CompilerEffectResolution]>>,
    policy: Option<CompilerStatepointPolicy>,
    exception: Option<CompilerExceptionResolution>,
}

#[cfg(test)]
impl StatepointCompilerResult {
    fn new(statepoint: ExecutionStatepoint) -> Self {
        Self {
            statepoint,
            backend_dataflow: None,
            additional_term_roots: None,
            storage: None,
            materialize: None,
            synchronization: None,
            reload: None,
            locations: None,
            actions: None,
            effects: None,
            policy: None,
            exception: None,
        }
    }

    fn with_backend_dataflow(mut self, roots: CompilerDataflowRootResult) -> Self {
        self.backend_dataflow = Some(roots);
        self
    }

    fn with_additional_term_roots(mut self, roots: CompilerAdditionalTermRootResult) -> Self {
        self.additional_term_roots = Some(roots);
        self
    }

    fn with_storage(mut self, storage: CompilerStorageLayoutResolution) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Supply the exact materialization inventory and its canonical locations.
    fn with_materialization(
        mut self,
        values: impl Into<Box<[StatepointValue]>>,
        locations: impl Into<Box<[StatepointValueLocation]>>,
    ) -> Self {
        self.materialize = Some(values.into());
        self.locations = Some(locations.into());
        self
    }

    /// Supply exact runtime input and output synchronization inventories.
    fn with_synchronization(mut self, synchronization: CompilerSynchronizationResolution) -> Self {
        self.synchronization = Some(synchronization);
        self
    }

    /// Supply the exact continue-edge reload inventory.
    fn with_reload(mut self, values: impl Into<Box<[StatepointValue]>>) -> Self {
        self.reload = Some(values.into());
        self
    }

    /// Supply one reconstruction result for every semantic action.
    fn with_actions(mut self, actions: impl Into<Box<[CompilerActionReconstruction]>>) -> Self {
        self.actions = Some(actions.into());
        self
    }

    /// Supply one protocol result for every semantic effect at this subsite.
    fn with_effects(mut self, effects: impl Into<Box<[CompilerEffectResolution]>>) -> Self {
        self.effects = Some(effects.into());
        self
    }

    fn with_policy(mut self, policy: CompilerStatepointPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Supply the explicit exception reconstruction decision.
    fn with_exception(mut self, exception: CompilerExceptionResolution) -> Self {
        self.exception = Some(exception);
        self
    }
}

/// Verifier-owned inventory whose reservation must succeed before use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointVerifierInventory {
    /// Aggregate blocker output.
    Blockers,
    /// Reachable semantic statepoints and their structural pre-state.
    ExpectedStatepoints,
    /// Unique semantic statepoint keys.
    SemanticStatepointKeys,
    /// Compiler results indexed by exact semantic key.
    CompilerResults,
    /// Verified descriptor output.
    Descriptors,
    /// Canonical instruction source identity sequence.
    ExecutionIdentitySources,
    /// Semantic actions indexed by their canonical ordinal.
    ActionIndex,
    /// Exact action requirements.
    ActionRequirements,
    /// Semantic effects indexed by their subsite-local ordinal.
    EffectIndex,
    /// Exact effect requirements.
    EffectRequirements,
    /// Exact effects selected for one instruction subsite.
    SubsiteEffects,
    /// Exception-action references.
    ExceptionActions,
}

/// Checked counter or requested-memory field in schema observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatepointSchemaObservationField {
    /// Verified descriptor count.
    Descriptors,
    /// Dynamic root count.
    Roots,
    /// Materialization count.
    Materializations,
    /// Runtime synchronization input count.
    SyncInputs,
    /// Runtime synchronization output count.
    SyncOutputs,
    /// Continue-edge reload count.
    Reloads,
    /// Canonical location count.
    Locations,
    /// Resident-slot count.
    ResidentSlots,
    /// Semantic action count.
    Actions,
    /// Action materialization count.
    ActionMaterializations,
    /// Exception-action count.
    ExceptionActions,
    /// Semantic effect count.
    Effects,
    /// Requested bytes for descriptor owners.
    DescriptorOwnerRequestedBytes,
    /// Requested bytes for borrowed execution IR and direct payloads.
    BorrowedExecutionIrRequestedBytes,
    /// Requested bytes for boxed descriptor and identity payloads.
    BoxedPayloadRequestedBytes,
}

/// Exact static counts plus separately classified requested memory observed by
/// a certificate.
///
/// Requested borrowed-overlay and boxed payload bytes exclude allocator
/// headers and capacity slack. Borrowed-overlay bytes also exclude the
/// simultaneously live semantic source from which the overlay is cloned.
/// Retained runtime bytes, code binding state, and resident process storage
/// remain unavailable rather than being inferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatepointSchemaObservation {
    /// Verified descriptors.
    pub descriptors: usize,
    /// Dynamic term-root entries.
    pub roots: usize,
    /// Materialization entries.
    pub materializations: usize,
    /// Runtime input synchronization entries.
    pub sync_inputs: usize,
    /// Runtime output synchronization entries.
    pub sync_outputs: usize,
    /// Continue-edge reload entries.
    pub reloads: usize,
    /// Canonical value-location entries.
    pub locations: usize,
    /// Declared process-resident storage slots.
    pub resident_slots: usize,
    /// Semantic action requirements.
    pub actions: usize,
    /// Values retained by action reconstruction recipes.
    pub action_materializations: usize,
    /// Compact action ordinals repeated by exception recipes.
    pub exception_actions: usize,
    /// Semantic effect requirements.
    pub effects: usize,
    /// Size of the certificate Rust owner itself.
    pub certificate_owner_bytes: usize,
    /// Requested bytes for descriptor Rust owners.
    pub descriptor_owner_requested_bytes: usize,
    /// Requested owner and directly boxed payload bytes for the borrowed
    /// [`CompilerExecutionIr`] overlay. This includes projected instruction,
    /// subsite, and action payload, but excludes allocator headers and capacity
    /// slack. It also excludes the simultaneously live
    /// [`dreamvm_ir::FunctionFacts`] source from which the current owned
    /// overlay is cloned. This is reported separately as compiler-only memory
    /// and is not retained descriptor memory.
    pub borrowed_execution_ir_requested_bytes: usize,
    /// Requested bytes in all boxed descriptor and identity payloads.
    pub boxed_payload_requested_bytes: usize,
}

/// Source-stable semantic identity bound by a schema certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatepointExecutionIdentity {
    schema: StatepointSchemaVersion,
    source: FunctionSourceIdentity,
    range: Range<InstructionOffset>,
    instruction_sources: Box<[InstructionSource]>,
}

impl StatepointExecutionIdentity {
    /// Return the descriptor schema version.
    pub const fn schema(&self) -> StatepointSchemaVersion {
        self.schema
    }

    /// Return the exact source-stable function identity.
    pub const fn source(&self) -> FunctionSourceIdentity {
        self.source
    }

    /// Return the canonical module-global instruction range.
    pub fn instruction_range(&self) -> Range<InstructionOffset> {
        self.range.clone()
    }

    /// Return every instruction source in canonical sequence order.
    pub const fn instruction_sources(&self) -> &[InstructionSource] {
        &self.instruction_sources
    }

    fn from_execution(
        execution: &CompilerExecutionIr,
    ) -> Result<Self, StatepointSchemaResourceError> {
        let mut instruction_sources = reserved_vec(
            StatepointVerifierInventory::ExecutionIdentitySources,
            execution.instructions().len(),
        )?;
        instruction_sources.extend(
            execution
                .instructions()
                .iter()
                .map(|instruction| instruction.source),
        );
        Ok(Self {
            schema: STATEPOINT_SCHEMA_VERSION,
            source: execution.source,
            range: execution.instruction_range(),
            instruction_sources: instruction_sources.into_boxed_slice(),
        })
    }
}

/// Transient proof that one exact execution IR has complete static descriptors.
///
/// The certificate has no native entry, code binding, runtime pointer,
/// physical address, artifact identity, or publication capability.
/// It owns no clone of the complete semantic overlay, but its borrow keeps the
/// caller-owned overlay live for the certificate lifetime. The borrowed value
/// cannot become a lifetime-free durable artifact. Durable binding remains
/// blocked until a canonical semantic fingerprint is designed and
/// independently verified.
#[derive(Debug)]
pub struct StatepointSchemaCertificate<'execution> {
    identity: StatepointExecutionIdentity,
    execution: &'execution CompilerExecutionIr,
    descriptors: Box<[StaticStatepointDescriptor]>,
    observation: StatepointSchemaObservation,
}

impl<'semantic> StatepointSchemaCertificate<'semantic> {
    /// Return the exact semantic execution identity bound by this certificate.
    pub const fn identity(&self) -> &StatepointExecutionIdentity {
        &self.identity
    }

    /// Return the verified descriptors in canonical source/subsite order.
    pub const fn descriptors(&self) -> &[StaticStatepointDescriptor] {
        &self.descriptors
    }

    /// Return exact static counts and requested owner/payload bytes.
    pub const fn observation(&self) -> StatepointSchemaObservation {
        self.observation
    }

    /// Rebind this certificate to the exact compiler execution input.
    ///
    /// This is the common non-executing consumption seam for future live JIT
    /// and private AOT planning. It diagnoses schema, semantic source,
    /// canonical MFA, range, and source-sequence mismatches separately, then
    /// requires full equality of reachability, accesses, effects, statepoints,
    /// actions, transfers, and unresolved proofs.
    ///
    /// # Errors
    ///
    /// Returns [`StatepointSchemaBindingError`] when any identity or semantic
    /// fact differs.
    pub fn bind<'certificate, 'candidate>(
        &'certificate self,
        execution: &'candidate CompilerExecutionIr,
    ) -> Result<
        BoundStatepointSchemaCertificate<'certificate, 'semantic, 'candidate>,
        StatepointSchemaBindingError,
    > {
        if self.identity.schema != STATEPOINT_SCHEMA_VERSION {
            return Err(StatepointSchemaBindingError::Schema {
                certificate: self.identity.schema,
                current: STATEPOINT_SCHEMA_VERSION,
            });
        }
        if self.execution.source != execution.source {
            return Err(StatepointSchemaBindingError::SourceIdentity);
        }
        if self.execution.function != execution.function {
            return Err(StatepointSchemaBindingError::FunctionIdentity);
        }
        if self.execution.instruction_range() != execution.instruction_range() {
            return Err(StatepointSchemaBindingError::InstructionRange);
        }
        if self
            .execution
            .instructions()
            .iter()
            .map(|instruction| instruction.source)
            .ne(execution
                .instructions()
                .iter()
                .map(|instruction| instruction.source))
        {
            return Err(StatepointSchemaBindingError::InstructionSourceSequence);
        }
        if self.execution != execution {
            return Err(StatepointSchemaBindingError::SemanticFacts);
        }
        Ok(BoundStatepointSchemaCertificate {
            certificate: self,
            execution,
        })
    }
}

/// Borrowed proof that a certificate and execution overlay agree exactly.
#[derive(Debug)]
pub struct BoundStatepointSchemaCertificate<'certificate, 'source, 'candidate> {
    certificate: &'certificate StatepointSchemaCertificate<'source>,
    execution: &'candidate CompilerExecutionIr,
}

impl BoundStatepointSchemaCertificate<'_, '_, '_> {
    /// Return the verified static descriptors.
    pub const fn descriptors(&self) -> &[StaticStatepointDescriptor] {
        self.certificate.descriptors()
    }

    /// Return the exact semantic execution overlay consumed by this binding.
    pub const fn execution(&self) -> &CompilerExecutionIr {
        self.execution
    }
}

/// Why a static certificate cannot bind to a compiler execution overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StatepointSchemaBindingError {
    /// Descriptor schema changed after certificate construction.
    #[error("statepoint certificate schema does not match the current schema")]
    Schema {
        /// Schema carried by the certificate.
        certificate: StatepointSchemaVersion,
        /// Current schema required by the consumer.
        current: StatepointSchemaVersion,
    },
    /// Source-stable function identity differs.
    #[error("statepoint certificate semantic source identity does not match")]
    SourceIdentity,
    /// Canonical MFA differs.
    #[error("statepoint certificate function identity does not match")]
    FunctionIdentity,
    /// Canonical instruction range differs.
    #[error("statepoint certificate instruction range does not match")]
    InstructionRange,
    /// Canonical instruction source sequence differs.
    #[error("statepoint certificate instruction source sequence does not match")]
    InstructionSourceSequence,
    /// Reachability, accesses, actions, effects, statepoints, or unresolved
    /// proofs differ despite matching source identities.
    #[error("statepoint certificate semantic facts do not match")]
    SemanticFacts,
}

/// One typed reason a definition lacks a complete static schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatepointSchemaBlocker {
    /// Semantic analysis retained an unresolved source outcome proof.
    UnresolvedOutcome {
        /// Exact missing source proof.
        proof: UnresolvedOutcomeProof,
    },
    /// A reachable instruction lacks complete structural pre-state.
    ProofDependentInstruction {
        /// Exact instruction source.
        source: InstructionSource,
        /// Exact missing proof.
        proof: UnresolvedOutcomeProof,
    },
    /// The definition contains more statepoints than the schema can identify.
    TooManyStatepoints,
    /// A verifier-owned inventory length overflowed `usize`.
    InventoryLengthOverflow {
        /// Inventory whose exact length could not be represented.
        inventory: StatepointVerifierInventory,
    },
    /// A verifier-owned inventory could not reserve its exact requested size.
    InventoryReservationFailed {
        /// Inventory whose allocation failed closed.
        inventory: StatepointVerifierInventory,
        /// Minimum total element capacity requested at failure.
        requested: usize,
    },
    /// A schema observation counter or byte calculation overflowed.
    ObservationOverflow {
        /// Exact counter or requested-memory field that overflowed.
        field: StatepointSchemaObservationField,
    },
    /// Semantic IR repeats one source, subsite, and reason identity.
    DuplicateSemanticStatepointIdentity {
        /// Repeated semantic statepoint.
        statepoint: ExecutionStatepoint,
    },
    /// No compiler result names one reachable semantic statepoint.
    MissingStatepointResult {
        /// Missing semantic statepoint.
        statepoint: ExecutionStatepoint,
    },
    /// More than one compiler result names the same source/reason/subsite.
    DuplicateStatepointResult {
        /// Duplicated semantic statepoint identity.
        statepoint: ExecutionStatepoint,
    },
    /// A compiler result names no reachable semantic statepoint.
    UnexpectedStatepointResult {
        /// Unexpected compiler claim.
        statepoint: ExecutionStatepoint,
    },
    /// A result's semantic root contract differs from the execution IR.
    StatepointSemanticMismatch {
        /// Authoritative semantic statepoint.
        expected: ExecutionStatepoint,
        /// Compiler-supplied statepoint claim.
        actual: ExecutionStatepoint,
    },
    /// `BackendDataflow` has no exact compiler-owned root result.
    BackendDataflowUnresolved {
        /// Statepoint requiring compiler liveness.
        statepoint: ExecutionStatepoint,
    },
    /// A backend-dataflow result belongs to another source or subsite.
    BackendDataflowIdentityMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Source carried by the compiler result.
        result_source: InstructionSource,
        /// Subsite carried by the compiler result.
        result_subsite: InstructionSubsite,
    },
    /// An opcode-owned exact root contract received an extraneous dataflow
    /// claim.
    UnexpectedBackendDataflowResult {
        /// Statepoint whose roots are already authoritative.
        statepoint: ExecutionStatepoint,
    },
    /// The compiler supplied no exact non-register term-liveness result.
    MissingAdditionalTermRootResult {
        /// Statepoint requiring complete compiler liveness.
        statepoint: ExecutionStatepoint,
    },
    /// A non-register term-liveness result belongs to another statepoint.
    AdditionalTermRootIdentityMismatch {
        /// Semantic statepoint requiring the liveness result.
        statepoint: ExecutionStatepoint,
        /// Source carried by the compiler result.
        result_source: InstructionSource,
        /// Subsite carried by the compiler result.
        result_subsite: InstructionSubsite,
    },
    /// Additional-root evidence names a register or a non-term value.
    InvalidAdditionalTermRoot {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Invalid additional root.
        root: StatepointValue,
    },
    /// A live-X prefix cannot be represented by the logical register type.
    RootIndexOutOfRange {
        /// Unrepresentable prefix extent.
        live: u32,
    },
    /// An exact semantic or compiler root set repeats a logical root.
    DuplicateRoot {
        /// Statepoint containing the duplicate.
        statepoint: ExecutionStatepoint,
        /// Repeated root.
        root: StatepointValue,
    },
    /// The compiler omitted the materialization inventory.
    MissingMaterializationInventory {
        /// Statepoint missing the inventory.
        statepoint: ExecutionStatepoint,
    },
    /// The materialization inventory repeats a logical value.
    DuplicateMaterialization {
        /// Statepoint containing the duplicate.
        statepoint: ExecutionStatepoint,
        /// Repeated logical value.
        value: StatepointValue,
    },
    /// A semantic root is absent from the materialization inventory.
    RootNotMaterialized {
        /// Statepoint containing the root.
        statepoint: ExecutionStatepoint,
        /// Missing root.
        root: StatepointValue,
    },
    /// A dynamic term materialization is absent from the exact root set.
    UnrootedDynamicTerm {
        /// Statepoint containing the term.
        statepoint: ExecutionStatepoint,
        /// Untracked dynamic term.
        value: StatepointValue,
    },
    /// The compiler omitted static storage extents and resident slots.
    MissingStorageLayout {
        /// Statepoint missing the layout.
        statepoint: ExecutionStatepoint,
    },
    /// Static storage evidence belongs to another source or subsite.
    StorageLayoutIdentityMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Source carried by the layout.
        layout_source: InstructionSource,
        /// Subsite carried by the layout.
        layout_subsite: InstructionSubsite,
    },
    /// A static storage layout declares one resident field more than once.
    DuplicateResidentSlot {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Repeated resident field.
        field: StatepointResidentField,
    },
    /// The compiler omitted the canonical location inventory.
    MissingLocationInventory {
        /// Statepoint missing the inventory.
        statepoint: ExecutionStatepoint,
    },
    /// A materialized value has no canonical location.
    MissingLocation {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Unlocated logical value.
        value: StatepointValue,
    },
    /// A logical value has more than one canonical location entry.
    DuplicateLocationForValue {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Multiply located logical value.
        value: StatepointValue,
    },
    /// A location entry names a value outside the materialization inventory.
    LocationForUnmaterializedValue {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Unexpected logical value.
        value: StatepointValue,
    },
    /// Two logical values claim the same canonical storage location.
    AliasedCanonicalLocation {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// First logical value.
        first: StatepointValue,
        /// Second logical value.
        second: StatepointValue,
        /// Aliased location.
        location: StatepointLocation,
    },
    /// A location carries the wrong representation for its logical value.
    LocationRepresentationMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Logical value.
        value: StatepointValue,
        /// Required representation.
        expected: StatepointValueRepresentation,
        /// Location representation.
        actual: StatepointValueRepresentation,
    },
    /// A running-bank location names a different logical register.
    RunningBankRegisterMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Logical value assigned to the bank.
        value: StatepointValue,
        /// X-register index named by the location.
        index: u16,
    },
    /// A running-bank location exceeds the declared bank extent.
    RunningBankOutOfBounds {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Selected X-register index.
        index: u16,
        /// Declared running-bank words.
        words: u32,
    },
    /// An activation-spill location exceeds the declared spill extent.
    ActivationSpillOutOfBounds {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Selected word ordinal.
        word: u32,
        /// Declared spill words.
        words: u32,
    },
    /// A resident location names no declared resident slot.
    ResidentSlotUnavailable {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Undeclared resident field.
        field: StatepointResidentField,
    },
    /// A resident location disagrees with its declared slot shape.
    ResidentSlotMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Resident field.
        field: StatepointResidentField,
    },
    /// A resident field is incompatible with the logical value assigned to it.
    ResidentFieldValueMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Logical value.
        value: StatepointValue,
        /// Incompatible resident field.
        field: StatepointResidentField,
    },
    /// A literal location has no exact runtime binding proof in V1.
    UnboundLiteralLocation {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Logical value assigned to the literal.
        value: StatepointValue,
        /// Unbound literal ordinal.
        ordinal: u32,
    },
    /// Raw term-word constant bits are not a validated immediate.
    UnvalidatedTermConstant {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Logical value assigned to the constant.
        value: StatepointValue,
        /// Unvalidated raw bits.
        bits: u64,
    },
    /// A dynamic root resolves to immutable storage.
    ImmutableRootLocation {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Dynamic root.
        root: StatepointValue,
        /// Immutable location.
        location: StatepointLocation,
    },
    /// The compiler omitted sealed synchronization evidence.
    MissingSynchronizationResolution {
        /// Statepoint missing synchronization evidence.
        statepoint: ExecutionStatepoint,
    },
    /// Synchronization evidence belongs to another source or subsite.
    SynchronizationIdentityMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Source carried by the synchronization evidence.
        resolution_source: InstructionSource,
        /// Subsite carried by the synchronization evidence.
        resolution_subsite: InstructionSubsite,
    },
    /// The runtime input synchronization inventory repeats a field.
    DuplicateSyncInput {
        /// Statepoint containing the duplicate.
        statepoint: ExecutionStatepoint,
        /// Repeated execution field.
        field: StatepointExecutionField,
    },
    /// The runtime output synchronization inventory repeats a field.
    DuplicateSyncOutput {
        /// Statepoint containing the duplicate.
        statepoint: ExecutionStatepoint,
        /// Repeated execution field.
        field: StatepointExecutionField,
    },
    /// An execution-field input names a different published field.
    SyncInputFieldMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Field read by the operation.
        field: StatepointExecutionField,
        /// Different field named as its source.
        source: StatepointExecutionField,
    },
    /// A synchronization input names an unavailable materialized value.
    SyncInputValueNotMaterialized {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Field read by the operation.
        field: StatepointExecutionField,
        /// Unavailable source value.
        value: StatepointValue,
    },
    /// A synchronization output names no authoritative semantic action.
    SyncOutputActionOutOfRange {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Field written during reconstruction.
        field: StatepointExecutionField,
        /// Unknown action ordinal.
        action: StaticActionId,
    },
    /// The compiler omitted the continue-edge reload inventory.
    MissingReloadInventory {
        /// Statepoint missing the inventory.
        statepoint: ExecutionStatepoint,
    },
    /// The reload inventory repeats a logical value.
    DuplicateReload {
        /// Statepoint containing the duplicate.
        statepoint: ExecutionStatepoint,
        /// Repeated logical value.
        value: StatepointValue,
    },
    /// A reload value has no materialized source.
    ReloadNotMaterialized {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Unavailable reload value.
        value: StatepointValue,
    },
    /// The compiler omitted the semantic action inventory.
    MissingActionInventory {
        /// Statepoint missing the inventory.
        statepoint: ExecutionStatepoint,
    },
    /// Semantic IR has no exact structural state and action inventory for one
    /// reachable statepoint site.
    StatepointSiteFactsUnavailable {
        /// Statepoint whose exact site facts remain unavailable.
        statepoint: ExecutionStatepoint,
    },
    /// One instruction has more actions than the compact schema can identify.
    TooManyActions {
        /// Statepoint whose instruction exceeds the action vocabulary.
        statepoint: ExecutionStatepoint,
    },
    /// One authoritative action has no reconstruction result.
    MissingAction {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Missing semantic action.
        action: StaticActionId,
    },
    /// A semantic action has more than one reconstruction result.
    DuplicateAction {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Duplicated action.
        action: StaticActionId,
    },
    /// A reconstruction result names no authoritative semantic action.
    UnexpectedAction {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Unexpected action.
        action: StaticActionId,
    },
    /// Action reconstructions do not preserve canonical CFG order.
    ActionOrderMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
    },
    /// One action reconstruction repeats a logical value.
    DuplicateActionMaterialization {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Owning action.
        action: StaticActionId,
        /// Repeated logical value.
        value: StatepointValue,
    },
    /// An action reconstruction requires an unmaterialized value.
    ActionValueNotMaterialized {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Owning action.
        action: StaticActionId,
        /// Unavailable value.
        value: StatepointValue,
    },
    /// The compiler omitted the semantic effect inventory.
    MissingEffectInventory {
        /// Statepoint missing the inventory.
        statepoint: ExecutionStatepoint,
    },
    /// One subsite has more effects than the compact schema can identify.
    TooManyEffects {
        /// Statepoint whose subsite exceeds the effect vocabulary.
        statepoint: ExecutionStatepoint,
    },
    /// One authoritative effect has no protocol result.
    MissingEffect {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Missing semantic effect.
        effect: StaticEffectId,
    },
    /// A semantic effect has more than one protocol result.
    DuplicateEffect {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Duplicated effect.
        effect: StaticEffectId,
    },
    /// A protocol result names no authoritative semantic effect.
    UnexpectedEffect {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Unexpected effect.
        effect: StaticEffectId,
    },
    /// Effect resolutions do not preserve semantic execution order.
    EffectOrderMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
    },
    /// The selected protocol disagrees with the semantic effect class.
    EffectProtocolMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Semantic effect.
        effect: StaticEffectId,
        /// Protocol required by that effect.
        expected: StatepointEffectProtocol,
        /// Protocol supplied by the compiler.
        actual: StatepointEffectProtocol,
    },
    /// A single-commit effect lacks an exact phase, receipt, and resume policy.
    MissingSingleCommitPolicy {
        /// Statepoint whose effect cannot yet be admitted.
        statepoint: ExecutionStatepoint,
        /// Exact subsite-local semantic effect ordinal.
        effect: StaticEffectId,
        /// Exact semantic effect requiring the policy.
        semantic: SemanticEffect,
    },
    /// The compiler omitted sealed reduction and interrupt policy evidence.
    MissingPolicyResolution {
        /// Statepoint missing the policy.
        statepoint: ExecutionStatepoint,
    },
    /// Policy evidence belongs to another source or subsite.
    PolicyIdentityMismatch {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Source carried by the policy evidence.
        policy_source: InstructionSource,
        /// Subsite carried by the policy evidence.
        policy_subsite: InstructionSubsite,
    },
    /// A bounded-region interrupt policy permits zero work and is not a useful
    /// coverage statement.
    EmptyInterruptBound {
        /// Statepoint carrying the empty bound.
        statepoint: ExecutionStatepoint,
    },
    /// The compiler omitted the exception reconstruction decision.
    MissingExceptionResolution {
        /// Statepoint missing the decision.
        statepoint: ExecutionStatepoint,
    },
    /// Semantic exception behavior exists but the compiler supplied no recipe.
    MissingExceptionReconstruction {
        /// Statepoint requiring reconstruction.
        statepoint: ExecutionStatepoint,
    },
    /// The compiler supplied exception reconstruction where semantics has no
    /// exception action or raise effect.
    UnexpectedExceptionReconstruction {
        /// Statepoint with the unexpected recipe.
        statepoint: ExecutionStatepoint,
    },
    /// Exception reconstruction repeats a logical value.
    DuplicateExceptionMaterialization {
        /// Statepoint containing the duplicate.
        statepoint: ExecutionStatepoint,
        /// Repeated logical value.
        value: StatepointValue,
    },
    /// Exception reconstruction requires an unmaterialized value.
    ExceptionValueNotMaterialized {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
        /// Unavailable logical value.
        value: StatepointValue,
    },
    /// Exception reconstruction omitted the class code.
    MissingExceptionClass {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
    },
    /// Exception reconstruction omitted the reason term.
    MissingExceptionReason {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
    },
    /// Exception reconstruction omitted both supported trace forms.
    MissingExceptionTrace {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
    },
    /// Exception reconstruction supplied both trace representations.
    AmbiguousExceptionTrace {
        /// Statepoint being verified.
        statepoint: ExecutionStatepoint,
    },
}

/// Aggregate fail-closed result from static statepoint verification.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("static statepoint schema is incomplete")]
pub struct StatepointSchemaRejection {
    storage: StatepointSchemaRejectionStorage,
}

impl StatepointSchemaRejection {
    /// Return every typed blocker found during one deterministic pass.
    ///
    /// A terminal resource rejection has no allocated blocker inventory. Use
    /// [`Self::resource_error`] to inspect that independent failure.
    pub fn blockers(&self) -> &[StatepointSchemaBlocker] {
        match &self.storage {
            StatepointSchemaRejectionStorage::Blockers(blockers) => blockers,
            StatepointSchemaRejectionStorage::Resource(_) => &[],
        }
    }

    /// Return a terminal resource failure reported outside an active semantic
    /// blocker pass.
    pub const fn resource_error(&self) -> Option<StatepointSchemaResourceError> {
        match &self.storage {
            StatepointSchemaRejectionStorage::Blockers(_) => None,
            StatepointSchemaRejectionStorage::Resource(error) => Some(*error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StatepointSchemaRejectionStorage {
    Blockers(Vec<StatepointSchemaBlocker>),
    Resource(StatepointSchemaResourceError),
}

/// Terminal checked-arithmetic or allocation failure during schema assembly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatepointSchemaResourceError {
    /// An exact verifier inventory length overflowed `usize`.
    InventoryLengthOverflow {
        /// Inventory whose length could not be represented.
        inventory: StatepointVerifierInventory,
    },
    /// A verifier inventory could not reserve its required capacity.
    InventoryReservationFailed {
        /// Inventory whose reservation failed.
        inventory: StatepointVerifierInventory,
        /// Minimum total element capacity requested.
        requested: usize,
    },
    /// A schema counter or requested-memory calculation overflowed.
    ObservationOverflow {
        /// Counter or requested-memory field that overflowed.
        field: StatepointSchemaObservationField,
    },
}

impl From<StatepointSchemaResourceError> for StatepointSchemaBlocker {
    fn from(error: StatepointSchemaResourceError) -> Self {
        match error {
            StatepointSchemaResourceError::InventoryLengthOverflow { inventory } => {
                Self::InventoryLengthOverflow { inventory }
            }
            StatepointSchemaResourceError::InventoryReservationFailed {
                inventory,
                requested,
            } => Self::InventoryReservationFailed {
                inventory,
                requested,
            },
            StatepointSchemaResourceError::ObservationOverflow { field } => {
                Self::ObservationOverflow { field }
            }
        }
    }
}

fn resource_rejection(error: StatepointSchemaResourceError) -> StatepointSchemaRejection {
    StatepointSchemaRejection {
        storage: StatepointSchemaRejectionStorage::Resource(error),
    }
}

fn reserved_vec<T>(
    inventory: StatepointVerifierInventory,
    requested: usize,
) -> Result<Vec<T>, StatepointSchemaResourceError> {
    let mut values = Vec::new();
    values.try_reserve_exact(requested).map_err(|_| {
        StatepointSchemaResourceError::InventoryReservationFailed {
            inventory,
            requested,
        }
    })?;
    Ok(values)
}

fn reserved_hash_set<T: Eq + std::hash::Hash>(
    inventory: StatepointVerifierInventory,
    requested: usize,
) -> Result<HashSet<T>, StatepointSchemaResourceError> {
    let mut values = HashSet::new();
    values.try_reserve(requested).map_err(|_| {
        StatepointSchemaResourceError::InventoryReservationFailed {
            inventory,
            requested,
        }
    })?;
    Ok(values)
}

fn reserved_hash_map<K: Eq + std::hash::Hash, V>(
    inventory: StatepointVerifierInventory,
    requested: usize,
) -> Result<HashMap<K, V>, StatepointSchemaResourceError> {
    let mut values = HashMap::new();
    values.try_reserve(requested).map_err(|_| {
        StatepointSchemaResourceError::InventoryReservationFailed {
            inventory,
            requested,
        }
    })?;
    Ok(values)
}

fn checked_inventory_add(
    current: usize,
    additional: usize,
    inventory: StatepointVerifierInventory,
) -> Result<usize, StatepointSchemaResourceError> {
    current
        .checked_add(additional)
        .ok_or(StatepointSchemaResourceError::InventoryLengthOverflow { inventory })
}

#[derive(Debug)]
struct StatepointSchemaBlockerInventory {
    values: Vec<StatepointSchemaBlocker>,
    closed: bool,
}

impl StatepointSchemaBlockerInventory {
    fn new(requested: usize) -> Result<Self, StatepointSchemaResourceError> {
        let with_emergency_slot =
            checked_inventory_add(requested, 1, StatepointVerifierInventory::Blockers)?;
        Ok(Self {
            values: reserved_vec(StatepointVerifierInventory::Blockers, with_emergency_slot)?,
            closed: false,
        })
    }

    fn push(&mut self, blocker: StatepointSchemaBlocker) {
        if self.closed || !self.ensure_spare(2) {
            return;
        }
        self.values.push(blocker);
    }

    fn extend(&mut self, blockers: impl IntoIterator<Item = StatepointSchemaBlocker>) {
        for blocker in blockers {
            self.push(blocker);
        }
    }

    const fn len(&self) -> usize {
        self.values.len()
    }

    const fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    fn into_rejection(self) -> StatepointSchemaRejection {
        StatepointSchemaRejection {
            storage: StatepointSchemaRejectionStorage::Blockers(self.values),
        }
    }

    fn into_resource_rejection(
        mut self,
        error: StatepointSchemaResourceError,
    ) -> StatepointSchemaRejection {
        self.push(error.into());
        self.into_rejection()
    }

    fn ensure_spare(&mut self, additional: usize) -> bool {
        let requested = match self.values.len().checked_add(additional) {
            Some(requested) => requested,
            None => {
                self.close(StatepointSchemaResourceError::InventoryLengthOverflow {
                    inventory: StatepointVerifierInventory::Blockers,
                });
                return false;
            }
        };
        if self.values.capacity() >= requested {
            return true;
        }
        if self.values.try_reserve(additional).is_err() {
            self.close(StatepointSchemaResourceError::InventoryReservationFailed {
                inventory: StatepointVerifierInventory::Blockers,
                requested,
            });
            return false;
        }
        true
    }

    fn close(&mut self, error: StatepointSchemaResourceError) {
        debug_assert!(self.values.capacity() > self.values.len());
        self.values.push(error.into());
        self.closed = true;
    }
}

fn checked_observation_add(
    field: StatepointSchemaObservationField,
    current: &mut usize,
    additional: usize,
) -> Result<(), StatepointSchemaResourceError> {
    *current = current
        .checked_add(additional)
        .ok_or(StatepointSchemaResourceError::ObservationOverflow { field })?;
    Ok(())
}

fn checked_requested_bytes(
    field: StatepointSchemaObservationField,
    count: usize,
    item_size: usize,
) -> Result<usize, StatepointSchemaResourceError> {
    count
        .checked_mul(item_size)
        .ok_or(StatepointSchemaResourceError::ObservationOverflow { field })
}

fn checked_observation_bytes(
    field: StatepointSchemaObservationField,
    current: &mut usize,
    count: usize,
    item_size: usize,
) -> Result<(), StatepointSchemaResourceError> {
    checked_observation_add(
        field,
        current,
        checked_requested_bytes(field, count, item_size)?,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StatepointKey {
    source: InstructionSource,
    subsite: InstructionSubsite,
    reason: StatepointReason,
}

#[derive(Debug, Clone, Copy)]
struct IndexedCompilerResult<'result> {
    first: &'result StatepointCompilerResult,
    duplicate: bool,
}

impl From<&ExecutionStatepoint> for StatepointKey {
    fn from(statepoint: &ExecutionStatepoint) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            reason: statepoint.reason,
        }
    }
}

fn statepoint_value_key(value: StatepointValue) -> (u8, u32, u8) {
    match value {
        StatepointValue::TermRegister(Register::X(index)) => (0, u32::from(index), 0),
        StatepointValue::TermRegister(Register::Y(index)) => (1, u32::from(index), 0),
        StatepointValue::FloatRegister(FReg(index)) => (2, index, 0),
        StatepointValue::CompilerValue {
            ordinal,
            representation,
        } => (3, ordinal, representation_key(representation)),
        StatepointValue::HelperResult {
            ordinal,
            representation,
        } => (4, u32::from(ordinal), representation_key(representation)),
        StatepointValue::Continuation {
            ordinal,
            representation,
        } => (5, u32::from(ordinal), representation_key(representation)),
        StatepointValue::ExceptionClassCode => (6, 0, 0),
        StatepointValue::ExceptionReason => (7, 0, 0),
        StatepointValue::ExceptionTraceTerm => (8, 0, 0),
        StatepointValue::ExceptionTraceHandle => (9, 0, 0),
        StatepointValue::ReductionCursor => (10, 0, 0),
        StatepointValue::InterruptEpoch => (11, 0, 0),
    }
}

const fn representation_key(representation: StatepointValueRepresentation) -> u8 {
    match representation {
        StatepointValueRepresentation::TermWord => 0,
        StatepointValueRepresentation::UnboxedInteger => 1,
        StatepointValueRepresentation::UnboxedFloat => 2,
        StatepointValueRepresentation::MachineWord => 3,
    }
}

fn execution_field_key(field: StatepointExecutionField) -> (u8, u16) {
    match field {
        StatepointExecutionField::HeapCursor => (0, 0),
        StatepointExecutionField::StackCursor => (1, 0),
        StatepointExecutionField::ReductionBudget => (2, 0),
        StatepointExecutionField::InterruptEpoch => (3, 0),
        StatepointExecutionField::EffectPhase => (4, 0),
        StatepointExecutionField::MailboxCursor => (5, 0),
        StatepointExecutionField::ExceptionState => (6, 0),
        StatepointExecutionField::ActionState => (7, 0),
        StatepointExecutionField::HelperField(index) => (8, index),
    }
}

fn resident_field_key(field: StatepointResidentField) -> (u8, u16) {
    match field {
        StatepointResidentField::ExceptionClassCode => (0, 0),
        StatepointResidentField::ExceptionReason => (1, 0),
        StatepointResidentField::ExceptionTraceTerm => (2, 0),
        StatepointResidentField::ExceptionTraceHandle => (3, 0),
        StatepointResidentField::HelperResult(index) => (4, index),
        StatepointResidentField::Continuation(index) => (5, index),
    }
}

fn duplicate_values(values: &[StatepointValue]) -> Vec<StatepointValue> {
    let mut seen = HashSet::new();
    let mut duplicate_set = HashSet::new();
    let mut duplicates = Vec::new();
    for &value in values {
        if !seen.insert(value) && duplicate_set.insert(value) {
            duplicates.push(value);
        }
    }
    duplicates
}

fn duplicate_fields(
    fields: impl IntoIterator<Item = StatepointExecutionField>,
) -> Vec<StatepointExecutionField> {
    let mut seen = HashSet::new();
    let mut duplicate_set = HashSet::new();
    let mut duplicates = Vec::new();
    for field in fields {
        if !seen.insert(field) && duplicate_set.insert(field) {
            duplicates.push(field);
        }
    }
    duplicates
}

fn canonical_values(values: &[StatepointValue]) -> Box<[StatepointValue]> {
    let mut values = values.to_vec();
    values.sort_by_key(|value| statepoint_value_key(*value));
    values.into_boxed_slice()
}

fn canonical_sync_inputs(inputs: &[StatepointSyncInput]) -> Box<[StatepointSyncInput]> {
    let mut inputs = inputs.to_vec();
    inputs.sort_by_key(|input| execution_field_key(input.field));
    inputs.into_boxed_slice()
}

fn canonical_sync_outputs(outputs: &[StatepointSyncOutput]) -> Box<[StatepointSyncOutput]> {
    let mut outputs = outputs.to_vec();
    outputs.sort_by_key(|output| execution_field_key(output.field));
    outputs.into_boxed_slice()
}

fn required_effect_protocol(effect: SemanticEffect) -> StatepointEffectProtocol {
    match effect.kind {
        SemanticEffectKind::RuntimeCall(_)
        | SemanticEffectKind::Heap(dreamvm_ir::HeapEffect::Ensure { .. }) => {
            StatepointEffectProtocol::RuntimeBoundary
        }
        SemanticEffectKind::Mailbox(MailboxEffect::Commit) | SemanticEffectKind::SendCommit => {
            StatepointEffectProtocol::SingleCommit
        }
        SemanticEffectKind::Suspend => StatepointEffectProtocol::Suspension,
        SemanticEffectKind::Raise(_) => StatepointEffectProtocol::Exception,
        SemanticEffectKind::Heap(dreamvm_ir::HeapEffect::Consume(_))
        | SemanticEffectKind::Frame(_)
        | SemanticEffectKind::Handler(_)
        | SemanticEffectKind::Mailbox(
            MailboxEffect::Inspect | MailboxEffect::Advance | MailboxEffect::Reset,
        )
        | SemanticEffectKind::ReceiveMarker(_) => StatepointEffectProtocol::InternalMutation,
    }
}

fn action_resume(action: &ExecutionAction) -> StaticResumePoint {
    action
        .target
        .map_or(StaticResumePoint::LeaveFunction, StaticResumePoint::Site)
}

fn is_exception_action(action: &ExecutionAction) -> bool {
    matches!(
        action.kind,
        ControlFlowEdgeKind::ExceptionToHandler { .. } | ControlFlowEdgeKind::ExceptionEscape
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum LocationStorageIdentity {
    RunningX(u16),
    ActivationWord(u32),
    Resident(StatepointResidentField),
    BindingLiteral(u32),
    Constant(u64, StatepointValueRepresentation),
}

fn storage_identity(location: StatepointLocation) -> LocationStorageIdentity {
    match location {
        StatepointLocation::RunningXBank { index } => LocationStorageIdentity::RunningX(index),
        StatepointLocation::ActivationWordSpill { word, .. } => {
            LocationStorageIdentity::ActivationWord(word)
        }
        StatepointLocation::ResidentWordField { field, .. } => {
            LocationStorageIdentity::Resident(field)
        }
        StatepointLocation::BindingLiteral { ordinal } => {
            LocationStorageIdentity::BindingLiteral(ordinal)
        }
        StatepointLocation::Constant {
            bits,
            representation,
        } => LocationStorageIdentity::Constant(bits, representation),
    }
}

fn root_values(
    result: &StatepointCompilerResult,
    blockers: &mut StatepointSchemaBlockerInventory,
) -> Box<[StatepointValue]> {
    let statepoint = &result.statepoint;
    let registers: Vec<Register> = match &statepoint.roots {
        StatepointRoots::BackendDataflow => match &result.backend_dataflow {
            None => {
                blockers.push(StatepointSchemaBlocker::BackendDataflowUnresolved {
                    statepoint: statepoint.clone(),
                });
                Vec::new()
            }
            Some(dataflow)
                if dataflow.source != statepoint.source
                    || dataflow.subsite != statepoint.subsite =>
            {
                blockers.push(StatepointSchemaBlocker::BackendDataflowIdentityMismatch {
                    statepoint: statepoint.clone(),
                    result_source: dataflow.source,
                    result_subsite: dataflow.subsite,
                });
                Vec::new()
            }
            Some(dataflow) => match dataflow.timing {
                CompilerDataflowRootTiming::BeforeInstruction => dataflow.roots.to_vec(),
            },
        },
        StatepointRoots::LiveXPrefix(live) => {
            if result.backend_dataflow.is_some() {
                blockers.push(StatepointSchemaBlocker::UnexpectedBackendDataflowResult {
                    statepoint: statepoint.clone(),
                });
            }
            if *live > u32::from(u16::MAX) + 1 {
                blockers.push(StatepointSchemaBlocker::RootIndexOutOfRange { live: *live });
                Vec::new()
            } else {
                (0..*live)
                    .map(|index| {
                        Register::X(u16::try_from(index).expect("validated live-X prefix fits u16"))
                    })
                    .collect()
            }
        }
        StatepointRoots::Exact(registers) => {
            if result.backend_dataflow.is_some() {
                blockers.push(StatepointSchemaBlocker::UnexpectedBackendDataflowResult {
                    statepoint: statepoint.clone(),
                });
            }
            registers.to_vec()
        }
    };

    let mut roots = registers
        .into_iter()
        .map(StatepointValue::TermRegister)
        .collect::<Vec<_>>();
    match &result.additional_term_roots {
        None => blockers.push(StatepointSchemaBlocker::MissingAdditionalTermRootResult {
            statepoint: statepoint.clone(),
        }),
        Some(additional)
            if additional.source != statepoint.source
                || additional.subsite != statepoint.subsite =>
        {
            blockers.push(
                StatepointSchemaBlocker::AdditionalTermRootIdentityMismatch {
                    statepoint: statepoint.clone(),
                    result_source: additional.source,
                    result_subsite: additional.subsite,
                },
            );
        }
        Some(additional) => {
            for &root in additional.roots.iter() {
                if root.representation() != StatepointValueRepresentation::TermWord
                    || matches!(root, StatepointValue::TermRegister(_))
                {
                    blockers.push(StatepointSchemaBlocker::InvalidAdditionalTermRoot {
                        statepoint: statepoint.clone(),
                        root,
                    });
                } else {
                    roots.push(root);
                }
            }
        }
    }
    for root in duplicate_values(&roots) {
        blockers.push(StatepointSchemaBlocker::DuplicateRoot {
            statepoint: statepoint.clone(),
            root,
        });
    }
    canonical_values(&roots)
}

fn validate_storage_layout(
    statepoint: &ExecutionStatepoint,
    supplied: Option<&CompilerStorageLayoutResolution>,
    blockers: &mut StatepointSchemaBlockerInventory,
) -> StatepointStorageLayout {
    let mut layout = match supplied {
        None => {
            blockers.push(StatepointSchemaBlocker::MissingStorageLayout {
                statepoint: statepoint.clone(),
            });
            StatepointStorageLayout {
                running_x_words: 0,
                activation_spill_words: 0,
                resident_slots: Box::new([]),
            }
        }
        Some(resolution) => resolution.layout.clone(),
    };
    if let Some(resolution) = supplied
        && (resolution.source != statepoint.source || resolution.subsite != statepoint.subsite)
    {
        blockers.push(StatepointSchemaBlocker::StorageLayoutIdentityMismatch {
            statepoint: statepoint.clone(),
            layout_source: resolution.source,
            layout_subsite: resolution.subsite,
        });
    }
    let mut seen = HashSet::new();
    for slot in layout.resident_slots.iter() {
        if !seen.insert(slot.field) {
            blockers.push(StatepointSchemaBlocker::DuplicateResidentSlot {
                statepoint: statepoint.clone(),
                field: slot.field,
            });
        }
    }
    layout
        .resident_slots
        .sort_by_key(|slot| resident_field_key(slot.field));
    layout
}

fn validate_locations(
    statepoint: &ExecutionStatepoint,
    storage: &StatepointStorageLayout,
    roots: &[StatepointValue],
    materialize: &[StatepointValue],
    locations: &[StatepointValueLocation],
    blockers: &mut StatepointSchemaBlockerInventory,
) -> Box<[StatepointValueLocation]> {
    let materialized = materialize.iter().copied().collect::<HashSet<_>>();
    let resident_slots = storage
        .resident_slots
        .iter()
        .map(|slot| (slot.field, *slot))
        .collect::<HashMap<_, _>>();
    let mut by_value = HashMap::new();
    let mut by_storage = HashMap::new();

    for &binding in locations {
        if by_value.insert(binding.value, binding).is_some() {
            blockers.push(StatepointSchemaBlocker::DuplicateLocationForValue {
                statepoint: statepoint.clone(),
                value: binding.value,
            });
        }
        if !materialized.contains(&binding.value) {
            blockers.push(StatepointSchemaBlocker::LocationForUnmaterializedValue {
                statepoint: statepoint.clone(),
                value: binding.value,
            });
        }

        let expected = binding.value.representation();
        let actual = binding.location.representation();
        if expected != actual {
            blockers.push(StatepointSchemaBlocker::LocationRepresentationMismatch {
                statepoint: statepoint.clone(),
                value: binding.value,
                expected,
                actual,
            });
        }

        match binding.location {
            StatepointLocation::RunningXBank { index } => {
                if binding.value != StatepointValue::TermRegister(Register::X(index)) {
                    blockers.push(StatepointSchemaBlocker::RunningBankRegisterMismatch {
                        statepoint: statepoint.clone(),
                        value: binding.value,
                        index,
                    });
                }
                if u32::from(index) >= storage.running_x_words {
                    blockers.push(StatepointSchemaBlocker::RunningBankOutOfBounds {
                        statepoint: statepoint.clone(),
                        index,
                        words: storage.running_x_words,
                    });
                }
            }
            StatepointLocation::ActivationWordSpill { word, .. } => {
                if word >= storage.activation_spill_words {
                    blockers.push(StatepointSchemaBlocker::ActivationSpillOutOfBounds {
                        statepoint: statepoint.clone(),
                        word,
                        words: storage.activation_spill_words,
                    });
                }
            }
            StatepointLocation::ResidentWordField {
                field,
                representation,
                mutability,
            } => {
                if !field.accepts(binding.value) {
                    blockers.push(StatepointSchemaBlocker::ResidentFieldValueMismatch {
                        statepoint: statepoint.clone(),
                        value: binding.value,
                        field,
                    });
                }
                match resident_slots.get(&field) {
                    None => blockers.push(StatepointSchemaBlocker::ResidentSlotUnavailable {
                        statepoint: statepoint.clone(),
                        field,
                    }),
                    Some(slot)
                        if slot.representation != representation
                            || slot.mutability != mutability =>
                    {
                        blockers.push(StatepointSchemaBlocker::ResidentSlotMismatch {
                            statepoint: statepoint.clone(),
                            field,
                        });
                    }
                    Some(_) => {}
                }
            }
            StatepointLocation::BindingLiteral { ordinal } => {
                blockers.push(StatepointSchemaBlocker::UnboundLiteralLocation {
                    statepoint: statepoint.clone(),
                    value: binding.value,
                    ordinal,
                });
            }
            StatepointLocation::Constant {
                bits,
                representation: StatepointValueRepresentation::TermWord,
            } => blockers.push(StatepointSchemaBlocker::UnvalidatedTermConstant {
                statepoint: statepoint.clone(),
                value: binding.value,
                bits,
            }),
            StatepointLocation::Constant { .. } => {}
        }

        if let Some(first) = by_storage.insert(storage_identity(binding.location), binding.value)
            && first != binding.value
        {
            blockers.push(StatepointSchemaBlocker::AliasedCanonicalLocation {
                statepoint: statepoint.clone(),
                first,
                second: binding.value,
                location: binding.location,
            });
        }
    }

    for &value in materialize {
        if !by_value.contains_key(&value) {
            blockers.push(StatepointSchemaBlocker::MissingLocation {
                statepoint: statepoint.clone(),
                value,
            });
        }
    }
    for &root in roots {
        if let Some(binding) = by_value.get(&root)
            && binding.location.mutability() != StatepointLocationMutability::Writable
        {
            blockers.push(StatepointSchemaBlocker::ImmutableRootLocation {
                statepoint: statepoint.clone(),
                root,
                location: binding.location,
            });
        }
    }

    let mut canonical = locations.to_vec();
    canonical.sort_by_key(|binding| statepoint_value_key(binding.value));
    canonical.into_boxed_slice()
}

fn validate_actions(
    statepoint: &ExecutionStatepoint,
    expected: &[ExecutionAction],
    supplied: &[CompilerActionReconstruction],
    materialize: &[StatepointValue],
    blockers: &mut StatepointSchemaBlockerInventory,
) -> Box<[StatepointActionRequirement]> {
    if expected.len() > u32::MAX as usize {
        blockers.push(StatepointSchemaBlocker::TooManyActions {
            statepoint: statepoint.clone(),
        });
        return Box::new([]);
    }
    let materialized = materialize.iter().copied().collect::<HashSet<_>>();
    let mut by_action = match reserved_vec(StatepointVerifierInventory::ActionIndex, expected.len())
    {
        Ok(index) => index,
        Err(blocker) => {
            blockers.push(blocker.into());
            return Box::new([]);
        }
    };
    by_action.resize(expected.len(), None);
    let mut order_matches = supplied.len() == expected.len();
    for (position, reconstruction) in supplied.iter().enumerate() {
        let ordinal = reconstruction.action.0 as usize;
        if ordinal >= expected.len() {
            blockers.push(StatepointSchemaBlocker::UnexpectedAction {
                statepoint: statepoint.clone(),
                action: reconstruction.action,
            });
        } else if by_action[ordinal].replace(reconstruction).is_some() {
            blockers.push(StatepointSchemaBlocker::DuplicateAction {
                statepoint: statepoint.clone(),
                action: reconstruction.action,
            });
        }
        if ordinal != position {
            order_matches = false;
        }
        for value in duplicate_values(&reconstruction.materialize) {
            blockers.push(StatepointSchemaBlocker::DuplicateActionMaterialization {
                statepoint: statepoint.clone(),
                action: reconstruction.action,
                value,
            });
        }
        for &value in reconstruction.materialize.iter() {
            if !materialized.contains(&value) {
                blockers.push(StatepointSchemaBlocker::ActionValueNotMaterialized {
                    statepoint: statepoint.clone(),
                    action: reconstruction.action,
                    value,
                });
            }
        }
    }
    for (ordinal, reconstruction) in by_action.iter().enumerate() {
        if reconstruction.is_none() {
            blockers.push(StatepointSchemaBlocker::MissingAction {
                statepoint: statepoint.clone(),
                action: StaticActionId(ordinal as u32),
            });
        }
    }
    if !order_matches {
        blockers.push(StatepointSchemaBlocker::ActionOrderMismatch {
            statepoint: statepoint.clone(),
        });
    }

    let mut requirements = match reserved_vec(
        StatepointVerifierInventory::ActionRequirements,
        expected.len(),
    ) {
        Ok(requirements) => requirements,
        Err(blocker) => {
            blockers.push(blocker.into());
            return Box::new([]);
        }
    };
    for (ordinal, action) in expected.iter().enumerate() {
        if let Some(reconstruction) = by_action[ordinal] {
            requirements.push(StatepointActionRequirement {
                action: StaticActionId(ordinal as u32),
                semantic: action.clone(),
                resume: action_resume(action),
                materialize: canonical_values(&reconstruction.materialize),
            });
        }
    }
    requirements.into_boxed_slice()
}

fn validate_effects(
    statepoint: &ExecutionStatepoint,
    expected: &[SemanticEffect],
    supplied: &[CompilerEffectResolution],
    blockers: &mut StatepointSchemaBlockerInventory,
) -> Box<[StatepointEffectRequirement]> {
    if expected.len() > u32::MAX as usize {
        blockers.push(StatepointSchemaBlocker::TooManyEffects {
            statepoint: statepoint.clone(),
        });
        return Box::new([]);
    }
    let mut by_effect = match reserved_vec(StatepointVerifierInventory::EffectIndex, expected.len())
    {
        Ok(index) => index,
        Err(blocker) => {
            blockers.push(blocker.into());
            return Box::new([]);
        }
    };
    by_effect.resize(expected.len(), None);
    let mut order_matches = supplied.len() == expected.len();
    for (position, resolution) in supplied.iter().enumerate() {
        let ordinal = resolution.effect.0 as usize;
        if ordinal >= expected.len() {
            blockers.push(StatepointSchemaBlocker::UnexpectedEffect {
                statepoint: statepoint.clone(),
                effect: resolution.effect,
            });
        } else {
            if by_effect[ordinal].replace(resolution).is_some() {
                blockers.push(StatepointSchemaBlocker::DuplicateEffect {
                    statepoint: statepoint.clone(),
                    effect: resolution.effect,
                });
            }
            let required = required_effect_protocol(expected[ordinal]);
            if resolution.protocol != required {
                blockers.push(StatepointSchemaBlocker::EffectProtocolMismatch {
                    statepoint: statepoint.clone(),
                    effect: resolution.effect,
                    expected: required,
                    actual: resolution.protocol,
                });
            }
        }
        if ordinal != position {
            order_matches = false;
        }
    }
    for (ordinal, resolution) in by_effect.iter().enumerate() {
        if resolution.is_none() {
            blockers.push(StatepointSchemaBlocker::MissingEffect {
                statepoint: statepoint.clone(),
                effect: StaticEffectId(ordinal as u32),
            });
        }
    }
    if !order_matches {
        blockers.push(StatepointSchemaBlocker::EffectOrderMismatch {
            statepoint: statepoint.clone(),
        });
    }

    let mut requirements = match reserved_vec(
        StatepointVerifierInventory::EffectRequirements,
        expected.len(),
    ) {
        Ok(requirements) => requirements,
        Err(blocker) => {
            blockers.push(blocker.into());
            return Box::new([]);
        }
    };
    for (ordinal, effect) in expected.iter().enumerate() {
        requirements.push(StatepointEffectRequirement {
            effect: StaticEffectId(ordinal as u32),
            semantic: *effect,
            protocol: required_effect_protocol(*effect),
        });
    }
    requirements.into_boxed_slice()
}

fn validate_exception(
    statepoint: &ExecutionStatepoint,
    expected_actions: &[ExecutionAction],
    effects: &[SemanticEffect],
    supplied: &CompilerExceptionResolution,
    materialize: &[StatepointValue],
    blockers: &mut StatepointSchemaBlockerInventory,
) -> StatepointExceptionRequirement {
    let mut actions = match reserved_vec(
        StatepointVerifierInventory::ExceptionActions,
        expected_actions.len(),
    ) {
        Ok(actions) => actions,
        Err(blocker) => {
            blockers.push(blocker.into());
            return StatepointExceptionRequirement::NotApplicable;
        }
    };
    for (ordinal, action) in expected_actions.iter().enumerate() {
        if is_exception_action(action)
            && let Ok(ordinal) = u32::try_from(ordinal)
        {
            actions.push(StaticActionId(ordinal));
        }
    }
    let required = !actions.is_empty()
        || effects
            .iter()
            .any(|effect| matches!(effect.kind, SemanticEffectKind::Raise(_)));
    match (required, &supplied.kind) {
        (false, CompilerExceptionResolutionKind::NotApplicable) => {
            StatepointExceptionRequirement::NotApplicable
        }
        (false, CompilerExceptionResolutionKind::Reconstruct { .. }) => {
            blockers.push(StatepointSchemaBlocker::UnexpectedExceptionReconstruction {
                statepoint: statepoint.clone(),
            });
            StatepointExceptionRequirement::NotApplicable
        }
        (true, CompilerExceptionResolutionKind::NotApplicable) => {
            blockers.push(StatepointSchemaBlocker::MissingExceptionReconstruction {
                statepoint: statepoint.clone(),
            });
            StatepointExceptionRequirement::Reconstruct {
                actions: actions.into_boxed_slice(),
                materialize: Box::new([]),
            }
        }
        (
            true,
            CompilerExceptionResolutionKind::Reconstruct {
                materialize: values,
            },
        ) => {
            for value in duplicate_values(values) {
                blockers.push(StatepointSchemaBlocker::DuplicateExceptionMaterialization {
                    statepoint: statepoint.clone(),
                    value,
                });
            }
            for &value in values.iter() {
                if !materialize.contains(&value) {
                    blockers.push(StatepointSchemaBlocker::ExceptionValueNotMaterialized {
                        statepoint: statepoint.clone(),
                        value,
                    });
                }
            }
            if !values.contains(&StatepointValue::ExceptionClassCode) {
                blockers.push(StatepointSchemaBlocker::MissingExceptionClass {
                    statepoint: statepoint.clone(),
                });
            }
            if !values.contains(&StatepointValue::ExceptionReason) {
                blockers.push(StatepointSchemaBlocker::MissingExceptionReason {
                    statepoint: statepoint.clone(),
                });
            }
            match (
                values.contains(&StatepointValue::ExceptionTraceTerm),
                values.contains(&StatepointValue::ExceptionTraceHandle),
            ) {
                (false, false) => blockers.push(StatepointSchemaBlocker::MissingExceptionTrace {
                    statepoint: statepoint.clone(),
                }),
                (true, true) => blockers.push(StatepointSchemaBlocker::AmbiguousExceptionTrace {
                    statepoint: statepoint.clone(),
                }),
                (true, false) | (false, true) => {}
            }
            StatepointExceptionRequirement::Reconstruct {
                actions: actions.into_boxed_slice(),
                materialize: canonical_values(values),
            }
        }
    }
}

fn validate_synchronization(
    statepoint: &ExecutionStatepoint,
    supplied: Option<&CompilerSynchronizationResolution>,
    materialize: &[StatepointValue],
    action_count: usize,
    blockers: &mut StatepointSchemaBlockerInventory,
) -> (Box<[StatepointSyncInput]>, Box<[StatepointSyncOutput]>) {
    let Some(synchronization) = supplied else {
        blockers.push(StatepointSchemaBlocker::MissingSynchronizationResolution {
            statepoint: statepoint.clone(),
        });
        return (Box::new([]), Box::new([]));
    };
    if synchronization.source != statepoint.source || synchronization.subsite != statepoint.subsite
    {
        blockers.push(StatepointSchemaBlocker::SynchronizationIdentityMismatch {
            statepoint: statepoint.clone(),
            resolution_source: synchronization.source,
            resolution_subsite: synchronization.subsite,
        });
    }

    for field in duplicate_fields(synchronization.inputs.iter().map(|input| input.field)) {
        blockers.push(StatepointSchemaBlocker::DuplicateSyncInput {
            statepoint: statepoint.clone(),
            field,
        });
    }
    for input in synchronization.inputs.iter() {
        match input.source {
            StatepointSyncInputSource::ExecutionField(source) if source != input.field => {
                blockers.push(StatepointSchemaBlocker::SyncInputFieldMismatch {
                    statepoint: statepoint.clone(),
                    field: input.field,
                    source,
                });
            }
            StatepointSyncInputSource::MaterializedValue(value)
                if !materialize.contains(&value) =>
            {
                blockers.push(StatepointSchemaBlocker::SyncInputValueNotMaterialized {
                    statepoint: statepoint.clone(),
                    field: input.field,
                    value,
                });
            }
            StatepointSyncInputSource::ExecutionField(_)
            | StatepointSyncInputSource::MaterializedValue(_) => {}
        }
    }

    for field in duplicate_fields(synchronization.outputs.iter().map(|output| output.field)) {
        blockers.push(StatepointSchemaBlocker::DuplicateSyncOutput {
            statepoint: statepoint.clone(),
            field,
        });
    }
    for output in synchronization.outputs.iter() {
        if let StatepointSyncOutputWriter::Action(action) = output.writer
            && action.0 as usize >= action_count
        {
            blockers.push(StatepointSchemaBlocker::SyncOutputActionOutOfRange {
                statepoint: statepoint.clone(),
                field: output.field,
                action,
            });
        }
    }

    (
        canonical_sync_inputs(&synchronization.inputs),
        canonical_sync_outputs(&synchronization.outputs),
    )
}

fn validate_policy(
    statepoint: &ExecutionStatepoint,
    supplied: Option<&CompilerStatepointPolicy>,
    blockers: &mut StatepointSchemaBlockerInventory,
) -> Option<(StatepointReductionRule, StatepointInterruptRule)> {
    let Some(policy) = supplied else {
        blockers.push(StatepointSchemaBlocker::MissingPolicyResolution {
            statepoint: statepoint.clone(),
        });
        return None;
    };
    if policy.source != statepoint.source || policy.subsite != statepoint.subsite {
        blockers.push(StatepointSchemaBlocker::PolicyIdentityMismatch {
            statepoint: statepoint.clone(),
            policy_source: policy.source,
            policy_subsite: policy.subsite,
        });
    }
    if policy.interrupt == (StatepointInterruptRule::CoveredByBoundedRegion { max_reductions: 0 }) {
        blockers.push(StatepointSchemaBlocker::EmptyInterruptBound {
            statepoint: statepoint.clone(),
        });
    }
    Some((policy.reduction, policy.interrupt))
}

fn verify_descriptor(
    id: StaticStatepointId,
    pre_state: InstructionState,
    site_actions: &[ExecutionAction],
    node_effects: &[SemanticEffect],
    result: &StatepointCompilerResult,
    blockers: &mut StatepointSchemaBlockerInventory,
) -> Option<StaticStatepointDescriptor> {
    let initial_blockers = blockers.len();
    let statepoint = &result.statepoint;
    let roots = root_values(result, blockers);

    let materialize = match &result.materialize {
        Some(values) => {
            for value in duplicate_values(values) {
                blockers.push(StatepointSchemaBlocker::DuplicateMaterialization {
                    statepoint: statepoint.clone(),
                    value,
                });
            }
            canonical_values(values)
        }
        None => {
            blockers.push(StatepointSchemaBlocker::MissingMaterializationInventory {
                statepoint: statepoint.clone(),
            });
            Box::new([])
        }
    };
    let root_set = roots.iter().copied().collect::<HashSet<_>>();
    let materialized_set = materialize.iter().copied().collect::<HashSet<_>>();
    for &root in roots.iter() {
        if !materialized_set.contains(&root) {
            blockers.push(StatepointSchemaBlocker::RootNotMaterialized {
                statepoint: statepoint.clone(),
                root,
            });
        }
    }
    for &value in materialize.iter() {
        if value.representation() == StatepointValueRepresentation::TermWord
            && !root_set.contains(&value)
        {
            blockers.push(StatepointSchemaBlocker::UnrootedDynamicTerm {
                statepoint: statepoint.clone(),
                value,
            });
        }
    }

    let storage = validate_storage_layout(statepoint, result.storage.as_ref(), blockers);
    let locations = match &result.locations {
        Some(locations) => validate_locations(
            statepoint,
            &storage,
            &roots,
            &materialize,
            locations,
            blockers,
        ),
        None => {
            blockers.push(StatepointSchemaBlocker::MissingLocationInventory {
                statepoint: statepoint.clone(),
            });
            Box::new([])
        }
    };

    let (sync_in, sync_out) = validate_synchronization(
        statepoint,
        result.synchronization.as_ref(),
        &materialize,
        site_actions.len(),
        blockers,
    );
    let reload = match &result.reload {
        Some(values) => {
            for value in duplicate_values(values) {
                blockers.push(StatepointSchemaBlocker::DuplicateReload {
                    statepoint: statepoint.clone(),
                    value,
                });
            }
            for &value in values.iter() {
                if !materialized_set.contains(&value) {
                    blockers.push(StatepointSchemaBlocker::ReloadNotMaterialized {
                        statepoint: statepoint.clone(),
                        value,
                    });
                }
            }
            canonical_values(values)
        }
        None => {
            blockers.push(StatepointSchemaBlocker::MissingReloadInventory {
                statepoint: statepoint.clone(),
            });
            Box::new([])
        }
    };

    let subsite_effect_count = node_effects
        .iter()
        .filter(|effect| effect.subsite == statepoint.subsite)
        .count();
    let mut effects_at_subsite = match reserved_vec(
        StatepointVerifierInventory::SubsiteEffects,
        subsite_effect_count,
    ) {
        Ok(effects) => effects,
        Err(blocker) => {
            blockers.push(blocker.into());
            return None;
        }
    };
    effects_at_subsite.extend(
        node_effects
            .iter()
            .filter(|effect| effect.subsite == statepoint.subsite)
            .copied(),
    );
    for (ordinal, effect) in effects_at_subsite.iter().copied().enumerate() {
        if required_effect_protocol(effect) == StatepointEffectProtocol::SingleCommit
            && let Ok(ordinal) = u32::try_from(ordinal)
        {
            blockers.push(StatepointSchemaBlocker::MissingSingleCommitPolicy {
                statepoint: statepoint.clone(),
                effect: StaticEffectId(ordinal),
                semantic: effect,
            });
        }
    }
    let effects = match &result.effects {
        Some(supplied) => validate_effects(statepoint, &effects_at_subsite, supplied, blockers),
        None => {
            blockers.push(StatepointSchemaBlocker::MissingEffectInventory {
                statepoint: statepoint.clone(),
            });
            Box::new([])
        }
    };

    let actions = match &result.actions {
        Some(supplied) => {
            validate_actions(statepoint, site_actions, supplied, &materialize, blockers)
        }
        None => {
            blockers.push(StatepointSchemaBlocker::MissingActionInventory {
                statepoint: statepoint.clone(),
            });
            Box::new([])
        }
    };
    let exception = match &result.exception {
        Some(supplied) => validate_exception(
            statepoint,
            site_actions,
            &effects_at_subsite,
            supplied,
            &materialize,
            blockers,
        ),
        None => {
            blockers.push(StatepointSchemaBlocker::MissingExceptionResolution {
                statepoint: statepoint.clone(),
            });
            StatepointExceptionRequirement::NotApplicable
        }
    };

    let policy = validate_policy(statepoint, result.policy.as_ref(), blockers);

    if blockers.len() != initial_blockers {
        return None;
    }
    let (reduction, interrupt) = policy?;
    Some(StaticStatepointDescriptor {
        schema: STATEPOINT_SCHEMA_VERSION,
        id,
        source: statepoint.source,
        subsite: statepoint.subsite,
        reason: statepoint.reason,
        pre_state,
        storage,
        roots,
        materialize,
        sync_in,
        sync_out,
        reload,
        locations,
        actions,
        effects,
        reduction,
        interrupt,
        exception,
    })
}

fn action_direct_payload_bytes(
    action: &ExecutionAction,
    field: StatepointSchemaObservationField,
) -> Result<usize, StatepointSchemaResourceError> {
    let mut bytes = checked_requested_bytes(
        field,
        action.transfer.term_definitions().len(),
        size_of::<Register>(),
    )?;
    checked_observation_bytes(
        field,
        &mut bytes,
        action.transfer.float_definitions().len(),
        size_of::<FReg>(),
    )?;
    Ok(bytes)
}

fn borrowed_execution_ir_requested_bytes(
    execution: &CompilerExecutionIr,
) -> Result<usize, StatepointSchemaResourceError> {
    let field = StatepointSchemaObservationField::BorrowedExecutionIrRequestedBytes;
    let mut bytes = size_of::<CompilerExecutionIr>();
    checked_observation_bytes(
        field,
        &mut bytes,
        execution.instructions().len(),
        size_of::<dreamvm_ir::ExecutionInstruction>(),
    )?;
    checked_observation_bytes(
        field,
        &mut bytes,
        execution.unresolved_outcomes().len(),
        size_of::<UnresolvedOutcomeProof>(),
    )?;
    for instruction in execution.instructions() {
        checked_observation_bytes(
            field,
            &mut bytes,
            instruction.term_uses().len(),
            size_of::<Register>(),
        )?;
        checked_observation_bytes(
            field,
            &mut bytes,
            instruction.term_definitions().len(),
            size_of::<Register>(),
        )?;
        checked_observation_bytes(
            field,
            &mut bytes,
            instruction.float_uses().len(),
            size_of::<FReg>(),
        )?;
        checked_observation_bytes(
            field,
            &mut bytes,
            instruction.float_definitions().len(),
            size_of::<FReg>(),
        )?;
        checked_observation_bytes(
            field,
            &mut bytes,
            instruction.effects().len(),
            size_of::<SemanticEffect>(),
        )?;
        checked_observation_bytes(
            field,
            &mut bytes,
            instruction.statepoints().len(),
            size_of::<ExecutionStatepoint>(),
        )?;
        checked_observation_bytes(
            field,
            &mut bytes,
            instruction.actions().len(),
            size_of::<ExecutionAction>(),
        )?;
        checked_observation_bytes(
            field,
            &mut bytes,
            instruction.internal_subsites().len(),
            size_of::<InstructionSubsiteFacts>(),
        )?;
        for statepoint in instruction.statepoints() {
            if let StatepointRoots::Exact(registers) = &statepoint.roots {
                checked_observation_bytes(
                    field,
                    &mut bytes,
                    registers.len(),
                    size_of::<Register>(),
                )?;
            }
        }
        for action in instruction.actions() {
            checked_observation_add(
                field,
                &mut bytes,
                action_direct_payload_bytes(action, field)?,
            )?;
        }
        for subsite in instruction.internal_subsites() {
            checked_observation_bytes(
                field,
                &mut bytes,
                subsite.actions().len(),
                size_of::<ExecutionAction>(),
            )?;
            for action in subsite.actions() {
                checked_observation_add(
                    field,
                    &mut bytes,
                    action_direct_payload_bytes(action, field)?,
                )?;
            }
        }
    }
    Ok(bytes)
}

fn certificate_observation(
    execution: &CompilerExecutionIr,
    identity: &StatepointExecutionIdentity,
    descriptors: &[StaticStatepointDescriptor],
) -> Result<StatepointSchemaObservation, StatepointSchemaResourceError> {
    let payload_field = StatepointSchemaObservationField::BoxedPayloadRequestedBytes;
    let mut observation = StatepointSchemaObservation {
        descriptors: descriptors.len(),
        roots: 0,
        materializations: 0,
        sync_inputs: 0,
        sync_outputs: 0,
        reloads: 0,
        locations: 0,
        resident_slots: 0,
        actions: 0,
        action_materializations: 0,
        exception_actions: 0,
        effects: 0,
        certificate_owner_bytes: size_of::<StatepointSchemaCertificate<'_>>(),
        descriptor_owner_requested_bytes: checked_requested_bytes(
            StatepointSchemaObservationField::DescriptorOwnerRequestedBytes,
            descriptors.len(),
            size_of::<StaticStatepointDescriptor>(),
        )?,
        borrowed_execution_ir_requested_bytes: borrowed_execution_ir_requested_bytes(execution)?,
        boxed_payload_requested_bytes: checked_requested_bytes(
            payload_field,
            identity.instruction_sources.len(),
            size_of::<InstructionSource>(),
        )?,
    };
    for descriptor in descriptors {
        checked_observation_add(
            StatepointSchemaObservationField::Roots,
            &mut observation.roots,
            descriptor.roots.len(),
        )?;
        checked_observation_add(
            StatepointSchemaObservationField::Materializations,
            &mut observation.materializations,
            descriptor.materialize.len(),
        )?;
        checked_observation_add(
            StatepointSchemaObservationField::SyncInputs,
            &mut observation.sync_inputs,
            descriptor.sync_in.len(),
        )?;
        checked_observation_add(
            StatepointSchemaObservationField::SyncOutputs,
            &mut observation.sync_outputs,
            descriptor.sync_out.len(),
        )?;
        checked_observation_add(
            StatepointSchemaObservationField::Reloads,
            &mut observation.reloads,
            descriptor.reload.len(),
        )?;
        checked_observation_add(
            StatepointSchemaObservationField::Locations,
            &mut observation.locations,
            descriptor.locations.len(),
        )?;
        checked_observation_add(
            StatepointSchemaObservationField::ResidentSlots,
            &mut observation.resident_slots,
            descriptor.storage.resident_slots.len(),
        )?;
        checked_observation_add(
            StatepointSchemaObservationField::Actions,
            &mut observation.actions,
            descriptor.actions.len(),
        )?;
        checked_observation_add(
            StatepointSchemaObservationField::Effects,
            &mut observation.effects,
            descriptor.effects.len(),
        )?;

        for (count, item_size) in [
            (
                descriptor.storage.resident_slots.len(),
                size_of::<StatepointResidentSlot>(),
            ),
            (descriptor.roots.len(), size_of::<StatepointValue>()),
            (descriptor.materialize.len(), size_of::<StatepointValue>()),
            (descriptor.sync_in.len(), size_of::<StatepointSyncInput>()),
            (descriptor.sync_out.len(), size_of::<StatepointSyncOutput>()),
            (descriptor.reload.len(), size_of::<StatepointValue>()),
            (
                descriptor.locations.len(),
                size_of::<StatepointValueLocation>(),
            ),
            (
                descriptor.actions.len(),
                size_of::<StatepointActionRequirement>(),
            ),
            (
                descriptor.effects.len(),
                size_of::<StatepointEffectRequirement>(),
            ),
        ] {
            checked_observation_bytes(
                payload_field,
                &mut observation.boxed_payload_requested_bytes,
                count,
                item_size,
            )?;
        }
        for action in descriptor.actions.iter() {
            checked_observation_add(
                StatepointSchemaObservationField::ActionMaterializations,
                &mut observation.action_materializations,
                action.materialize.len(),
            )?;
            checked_observation_bytes(
                payload_field,
                &mut observation.boxed_payload_requested_bytes,
                action.materialize.len(),
                size_of::<StatepointValue>(),
            )?;
            checked_observation_add(
                payload_field,
                &mut observation.boxed_payload_requested_bytes,
                action_direct_payload_bytes(&action.semantic, payload_field)?,
            )?;
        }
        if let StatepointExceptionRequirement::Reconstruct {
            actions,
            materialize,
        } = &descriptor.exception
        {
            checked_observation_add(
                StatepointSchemaObservationField::ExceptionActions,
                &mut observation.exception_actions,
                actions.len(),
            )?;
            checked_observation_bytes(
                payload_field,
                &mut observation.boxed_payload_requested_bytes,
                actions.len(),
                size_of::<StaticActionId>(),
            )?;
            checked_observation_bytes(
                payload_field,
                &mut observation.boxed_payload_requested_bytes,
                materialize.len(),
                size_of::<StatepointValue>(),
            )?;
        }
    }
    Ok(observation)
}

/// Verify one complete set of compiler statepoint results against semantic IR.
///
/// The verifier derives source, roots, structural state, ordered actions, and
/// ordered effects only from `execution`. Compiler results may resolve only
/// the physical and policy facts that semantic IR deliberately does not own.
/// Internal instruction subsites certify only when the execution IR supplies
/// their exact pre-state and action inventory.
///
/// The returned certificate borrows `execution`; it is a transient planning
/// proof rather than a text-artifact or runtime binding.
///
/// # Errors
///
/// Returns [`StatepointSchemaRejection`] containing every typed blocker
/// found in one deterministic pass. No partial certificate is returned.
pub fn verify_statepoint_schema<'execution>(
    execution: &'execution CompilerExecutionIr,
    results: &[StatepointCompilerResult],
) -> Result<StatepointSchemaCertificate<'execution>, StatepointSchemaRejection> {
    let expected_count = execution
        .instructions()
        .iter()
        .try_fold(0usize, |count, instruction| {
            match &instruction.reachability {
                InstructionReachability::Reachable(_) => checked_inventory_add(
                    count,
                    instruction.statepoints().len(),
                    StatepointVerifierInventory::ExpectedStatepoints,
                ),
                InstructionReachability::Unreachable
                | InstructionReachability::ProofDependent { .. } => Ok(count),
            }
        })
        .map_err(resource_rejection)?;
    let initial_blocker_capacity = checked_inventory_add(
        execution.unresolved_outcomes().len(),
        execution.instructions().len(),
        StatepointVerifierInventory::Blockers,
    )
    .and_then(|count| {
        checked_inventory_add(count, results.len(), StatepointVerifierInventory::Blockers)
    })
    .and_then(|count| {
        checked_inventory_add(count, expected_count, StatepointVerifierInventory::Blockers)
    })
    .map_err(resource_rejection)?;
    let mut blockers = StatepointSchemaBlockerInventory::new(initial_blocker_capacity)
        .map_err(resource_rejection)?;
    blockers.extend(
        execution
            .unresolved_outcomes()
            .iter()
            .cloned()
            .map(|proof| StatepointSchemaBlocker::UnresolvedOutcome { proof }),
    );
    let mut expected = match reserved_vec(
        StatepointVerifierInventory::ExpectedStatepoints,
        expected_count,
    ) {
        Ok(expected) => expected,
        Err(error) => return Err(blockers.into_resource_rejection(error)),
    };
    for instruction in execution.instructions() {
        match &instruction.reachability {
            InstructionReachability::Unreachable => {}
            InstructionReachability::ProofDependent { proof } => {
                blockers.push(StatepointSchemaBlocker::ProofDependentInstruction {
                    source: instruction.source,
                    proof: proof.clone(),
                });
            }
            InstructionReachability::Reachable(_) => {
                for statepoint in instruction.statepoints().iter().cloned() {
                    if instruction.statepoint_facts(&statepoint).is_none() {
                        blockers.push(StatepointSchemaBlocker::StatepointSiteFactsUnavailable {
                            statepoint: statepoint.clone(),
                        });
                    }
                    expected.push(statepoint);
                }
            }
        }
    }
    if expected.len() > u32::MAX as usize {
        blockers.push(StatepointSchemaBlocker::TooManyStatepoints);
    }

    let mut expected_keys = match reserved_hash_set(
        StatepointVerifierInventory::SemanticStatepointKeys,
        expected.len(),
    ) {
        Ok(keys) => keys,
        Err(error) => return Err(blockers.into_resource_rejection(error)),
    };
    for statepoint in &expected {
        if !expected_keys.insert(StatepointKey::from(statepoint)) {
            blockers.push(
                StatepointSchemaBlocker::DuplicateSemanticStatepointIdentity {
                    statepoint: statepoint.clone(),
                },
            );
        }
    }
    let mut results_by_key: HashMap<StatepointKey, IndexedCompilerResult<'_>> =
        match reserved_hash_map(StatepointVerifierInventory::CompilerResults, results.len()) {
            Ok(index) => index,
            Err(error) => return Err(blockers.into_resource_rejection(error)),
        };
    for result in results {
        let key = StatepointKey::from(&result.statepoint);
        if !expected_keys.contains(&key) {
            blockers.push(StatepointSchemaBlocker::UnexpectedStatepointResult {
                statepoint: result.statepoint.clone(),
            });
        }
        if let Some(indexed) = results_by_key.get_mut(&key) {
            indexed.duplicate = true;
        } else {
            results_by_key.insert(
                key,
                IndexedCompilerResult {
                    first: result,
                    duplicate: false,
                },
            );
        }
    }

    let mut descriptors =
        match reserved_vec(StatepointVerifierInventory::Descriptors, expected.len()) {
            Ok(descriptors) => descriptors,
            Err(error) => return Err(blockers.into_resource_rejection(error)),
        };
    for (ordinal, statepoint) in expected.iter().enumerate() {
        let key = StatepointKey::from(statepoint);
        let result = match results_by_key.get(&key) {
            None => {
                blockers.push(StatepointSchemaBlocker::MissingStatepointResult {
                    statepoint: statepoint.clone(),
                });
                continue;
            }
            Some(indexed) if indexed.duplicate => {
                blockers.push(StatepointSchemaBlocker::DuplicateStatepointResult {
                    statepoint: statepoint.clone(),
                });
                continue;
            }
            Some(indexed) => indexed.first,
        };
        if result.statepoint != *statepoint {
            blockers.push(StatepointSchemaBlocker::StatepointSemanticMismatch {
                expected: statepoint.clone(),
                actual: result.statepoint.clone(),
            });
            continue;
        }
        let Ok(ordinal) = u32::try_from(ordinal) else {
            continue;
        };
        let Some(node) = execution.instruction(statepoint.source.offset) else {
            blockers.push(StatepointSchemaBlocker::UnexpectedStatepointResult {
                statepoint: statepoint.clone(),
            });
            continue;
        };
        let Some(site_facts) = node.statepoint_facts(statepoint) else {
            continue;
        };
        if let Some(descriptor) = verify_descriptor(
            StaticStatepointId(ordinal),
            site_facts.pre_state(),
            site_facts.actions(),
            node.effects(),
            result,
            &mut blockers,
        ) {
            descriptors.push(descriptor);
        }
    }

    if !blockers.is_empty() {
        return Err(blockers.into_rejection());
    }
    debug_assert_eq!(descriptors.len(), expected.len());
    let descriptors = descriptors.into_boxed_slice();
    let identity =
        StatepointExecutionIdentity::from_execution(execution).map_err(resource_rejection)?;
    let observation =
        certificate_observation(execution, &identity, &descriptors).map_err(resource_rejection)?;
    Ok(StatepointSchemaCertificate {
        identity,
        execution,
        descriptors,
        observation,
    })
}

#[cfg(test)]
mod tests {
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{
        BsMatchProofGap, DreamModule, FrameState, FrameTransfer, Instruction, InternalSiteProofGap,
        ModuleValue, Operand, lower,
    };
    use dreamvm_loader::parse_beam;

    use super::*;

    fn fixture_module(name: &str) -> DreamModule {
        let bifs = BifTable::new();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse committed fixture BEAM");
        lower(&repr, &bifs).expect("lower committed fixture")
    }

    fn fixture_execution(
        name: &str,
        function_name: &str,
        arity: u32,
    ) -> (DreamModule, CompilerExecutionIr) {
        let module = fixture_module(name);
        let function = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == function_name)
                    && function.arity == arity
            })
            .expect("fixture function");
        let execution = module
            .analyze_function(function)
            .expect("fixture semantic facts")
            .compiler_execution_ir();
        (module, execution)
    }

    fn test_only_exact_roots(statepoint: &ExecutionStatepoint) -> Vec<StatepointValue> {
        let registers: Vec<_> = match &statepoint.roots {
            StatepointRoots::BackendDataflow => vec![Register::X(0)],
            StatepointRoots::LiveXPrefix(live) => (0..*live)
                .map(|index| Register::X(u16::try_from(index).unwrap()))
                .collect(),
            StatepointRoots::Exact(registers) => registers.to_vec(),
        };
        registers
            .into_iter()
            .map(StatepointValue::TermRegister)
            .collect()
    }

    fn test_only_location(value: StatepointValue, ordinal: u32) -> StatepointValueLocation {
        let location = match value {
            StatepointValue::TermRegister(Register::X(index)) => {
                StatepointLocation::RunningXBank { index }
            }
            StatepointValue::TermRegister(Register::Y(_)) => {
                StatepointLocation::ActivationWordSpill {
                    word: ordinal,
                    representation: StatepointValueRepresentation::TermWord,
                    mutability: StatepointLocationMutability::Writable,
                }
            }
            StatepointValue::ExceptionClassCode => StatepointLocation::ResidentWordField {
                field: StatepointResidentField::ExceptionClassCode,
                representation: StatepointValueRepresentation::MachineWord,
                mutability: StatepointLocationMutability::ReadOnly,
            },
            StatepointValue::ExceptionReason => StatepointLocation::ResidentWordField {
                field: StatepointResidentField::ExceptionReason,
                representation: StatepointValueRepresentation::TermWord,
                mutability: StatepointLocationMutability::Writable,
            },
            StatepointValue::ExceptionTraceTerm => StatepointLocation::ResidentWordField {
                field: StatepointResidentField::ExceptionTraceTerm,
                representation: StatepointValueRepresentation::TermWord,
                mutability: StatepointLocationMutability::Writable,
            },
            StatepointValue::ExceptionTraceHandle => StatepointLocation::ResidentWordField {
                field: StatepointResidentField::ExceptionTraceHandle,
                representation: StatepointValueRepresentation::MachineWord,
                mutability: StatepointLocationMutability::ReadOnly,
            },
            StatepointValue::HelperResult {
                ordinal: helper,
                representation,
            } => StatepointLocation::ResidentWordField {
                field: StatepointResidentField::HelperResult(helper),
                representation,
                mutability: StatepointLocationMutability::Writable,
            },
            StatepointValue::Continuation {
                ordinal: continuation,
                representation,
            } => StatepointLocation::ResidentWordField {
                field: StatepointResidentField::Continuation(continuation),
                representation,
                mutability: StatepointLocationMutability::Writable,
            },
            _ => StatepointLocation::ActivationWordSpill {
                word: ordinal,
                representation: value.representation(),
                mutability: StatepointLocationMutability::Writable,
            },
        };
        StatepointValueLocation { value, location }
    }

    fn test_only_storage(
        statepoint: &ExecutionStatepoint,
        locations: &[StatepointValueLocation],
    ) -> CompilerStorageLayoutResolution {
        let running_x_words = locations
            .iter()
            .filter_map(|binding| match binding.location {
                StatepointLocation::RunningXBank { index } => Some(u32::from(index) + 1),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let activation_spill_words = locations
            .iter()
            .filter_map(|binding| match binding.location {
                StatepointLocation::ActivationWordSpill { word, .. } => Some(word + 1),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let resident_slots = locations
            .iter()
            .filter_map(|binding| match binding.location {
                StatepointLocation::ResidentWordField {
                    field,
                    representation,
                    mutability,
                } => Some(StatepointResidentSlot {
                    field,
                    representation,
                    mutability,
                }),
                _ => None,
            })
            .collect::<Vec<_>>();
        CompilerStorageLayoutResolution::exact(
            statepoint,
            running_x_words,
            activation_spill_words,
            resident_slots,
        )
    }

    fn test_results_for_exact_sites(
        execution: &CompilerExecutionIr,
    ) -> Vec<StatepointCompilerResult> {
        let mut results = Vec::new();
        for node in execution
            .instructions()
            .iter()
            .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
        {
            for statepoint in node.statepoints() {
                // This is synthetic compiler evidence for verifier tests. It
                // does not assert that the current emitter computed dataflow.
                let Some(site_facts) = node.statepoint_facts(statepoint) else {
                    continue;
                };
                let semantic_roots = test_only_exact_roots(statepoint);
                let effects_at_subsite = node
                    .effects()
                    .iter()
                    .filter(|effect| effect.subsite == statepoint.subsite)
                    .copied()
                    .collect::<Vec<_>>();
                let exception_required = site_facts.actions().iter().any(is_exception_action)
                    || effects_at_subsite
                        .iter()
                        .any(|effect| matches!(effect.kind, SemanticEffectKind::Raise(_)));
                let mut materialize = semantic_roots.clone();
                if exception_required {
                    materialize.extend([
                        StatepointValue::ExceptionClassCode,
                        StatepointValue::ExceptionReason,
                        StatepointValue::ExceptionTraceTerm,
                    ]);
                }
                let additional_roots = materialize
                    .iter()
                    .copied()
                    .filter(|value| {
                        value.representation() == StatepointValueRepresentation::TermWord
                            && !matches!(value, StatepointValue::TermRegister(_))
                    })
                    .collect::<Vec<_>>();
                let locations = materialize
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(ordinal, value)| test_only_location(value, ordinal as u32))
                    .collect::<Vec<_>>();
                let storage = test_only_storage(statepoint, &locations);
                let actions = site_facts
                    .actions()
                    .iter()
                    .enumerate()
                    .map(|(ordinal, _)| {
                        CompilerActionReconstruction::exact(
                            StaticActionId(ordinal as u32),
                            materialize.clone(),
                        )
                    })
                    .collect::<Vec<_>>();
                let effects = effects_at_subsite
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(ordinal, effect)| {
                        CompilerEffectResolution::exact(
                            StaticEffectId(ordinal as u32),
                            required_effect_protocol(effect),
                        )
                    })
                    .collect::<Vec<_>>();
                let exception = if exception_required {
                    CompilerExceptionResolution::reconstruct([
                        StatepointValue::ExceptionClassCode,
                        StatepointValue::ExceptionReason,
                        StatepointValue::ExceptionTraceTerm,
                    ])
                } else {
                    CompilerExceptionResolution::not_applicable()
                };
                let synchronization = CompilerSynchronizationResolution::exact(
                    statepoint,
                    [
                        StatepointSyncInput {
                            field: StatepointExecutionField::HeapCursor,
                            source: StatepointSyncInputSource::ExecutionField(
                                StatepointExecutionField::HeapCursor,
                            ),
                        },
                        StatepointSyncInput {
                            field: StatepointExecutionField::ReductionBudget,
                            source: StatepointSyncInputSource::ExecutionField(
                                StatepointExecutionField::ReductionBudget,
                            ),
                        },
                    ],
                    [
                        StatepointSyncOutput {
                            field: StatepointExecutionField::HeapCursor,
                            writer: StatepointSyncOutputWriter::RuntimeOperation,
                        },
                        StatepointSyncOutput {
                            field: StatepointExecutionField::ActionState,
                            writer: StatepointSyncOutputWriter::RuntimeOperation,
                        },
                    ],
                );
                let mut result = StatepointCompilerResult::new(statepoint.clone())
                    .with_additional_term_roots(CompilerAdditionalTermRootResult::exact(
                        statepoint,
                        additional_roots,
                    ))
                    .with_storage(storage)
                    .with_materialization(materialize.clone(), locations)
                    .with_synchronization(synchronization)
                    .with_reload(semantic_roots.clone())
                    .with_actions(actions)
                    .with_effects(effects)
                    .with_policy(CompilerStatepointPolicy::exact(
                        statepoint,
                        StatepointReductionRule::NoAdditionalCharge,
                        StatepointInterruptRule::PollBefore,
                    ))
                    .with_exception(exception);
                if matches!(statepoint.roots, StatepointRoots::BackendDataflow) {
                    let registers = semantic_roots
                        .iter()
                        .map(|value| match value {
                            StatepointValue::TermRegister(register) => *register,
                            _ => unreachable!("test backend roots are term registers"),
                        })
                        .collect::<Vec<_>>();
                    result = result.with_backend_dataflow(CompilerDataflowRootResult::exact(
                        statepoint, registers,
                    ));
                }
                results.push(result);
            }
        }
        results
    }

    fn complete_test_results(execution: &CompilerExecutionIr) -> Vec<StatepointCompilerResult> {
        let expected = execution
            .instructions()
            .iter()
            .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
            .map(|node| node.statepoints().len())
            .sum::<usize>();
        let results = test_results_for_exact_sites(execution);
        assert_eq!(
            results.len(),
            expected,
            "test fixture contains a statepoint without exact semantic site facts"
        );
        results
    }

    fn rejection_has(
        rejection: &StatepointSchemaRejection,
        predicate: impl Fn(&StatepointSchemaBlocker) -> bool,
    ) -> bool {
        rejection.blockers().iter().any(predicate)
    }

    fn expect_rejection(
        execution: &CompilerExecutionIr,
        results: &[StatepointCompilerResult],
    ) -> StatepointSchemaRejection {
        verify_statepoint_schema(execution, results)
            .expect_err("mutated compiler evidence must fail closed")
    }

    #[test]
    fn real_instruction_statepoint_issues_one_transient_exact_certificate() {
        let (_module, execution) = fixture_execution("register_storage_pressure", "over16", 17);
        let results = complete_test_results(&execution);
        let certificate = verify_statepoint_schema(&execution, &results)
            .expect("complete instruction statepoint certifies");

        assert_eq!(certificate.identity().schema(), STATEPOINT_SCHEMA_VERSION);
        assert_eq!(certificate.descriptors().len(), 1);
        let descriptor = &certificate.descriptors()[0];
        assert_eq!(descriptor.id().get(), 0);
        assert_eq!(descriptor.roots().len(), 17);
        assert_eq!(
            descriptor.roots(),
            &(0..17)
                .map(|index| StatepointValue::TermRegister(Register::X(index)))
                .collect::<Vec<_>>()
        );
        assert_eq!(STATEPOINT_ROOT_ALIGNMENT, size_of::<u64>());
        assert_eq!(descriptor.storage().running_x_words, 17);
        assert_eq!(descriptor.storage().activation_spill_words, 0);
        let instruction = execution
            .instruction(descriptor.source().offset)
            .expect("descriptor source instruction");
        assert!(
            descriptor
                .actions()
                .iter()
                .map(StatepointActionRequirement::semantic)
                .eq(instruction.actions())
        );
        assert!(
            descriptor
                .effects()
                .iter()
                .map(|requirement| {
                    (
                        requirement.effect(),
                        requirement.semantic(),
                        requirement.protocol(),
                    )
                })
                .eq(instruction
                    .effects()
                    .iter()
                    .filter(|effect| effect.subsite == descriptor.subsite())
                    .copied()
                    .enumerate()
                    .map(|(ordinal, effect)| {
                        (
                            StaticEffectId(ordinal as u32),
                            effect,
                            required_effect_protocol(effect),
                        )
                    }))
        );
        let bound = certificate.bind(&execution).unwrap();
        assert_eq!(bound.descriptors(), certificate.descriptors());

        let observation = certificate.observation();
        assert_eq!(observation.descriptors, 1);
        assert_eq!(observation.roots, 17);
        assert_eq!(observation.locations, 17);
        assert!(observation.certificate_owner_bytes > 0);
        assert!(observation.descriptor_owner_requested_bytes > 0);
        assert!(observation.boxed_payload_requested_bytes > 0);
        assert!(observation.borrowed_execution_ir_requested_bytes > 0);
    }

    #[test]
    fn real_sparse_subsites_publish_safe_facts_and_require_compiler_results() {
        let (_module, execution) = fixture_execution("try_catch_test", "catch_throw", 1);
        let sparse = execution
            .statepoints()
            .filter(|statepoint| matches!(statepoint.roots, StatepointRoots::Exact(_)))
            .cloned()
            .collect::<Vec<_>>();
        assert!(sparse.iter().any(|statepoint| {
            statepoint.roots == StatepointRoots::Exact(vec![Register::X(1), Register::X(2)])
        }));
        assert!(sparse.iter().any(|statepoint| {
            statepoint.roots == StatepointRoots::Exact(vec![Register::X(1)])
        }));
        assert!(sparse.iter().all(|statepoint| match &statepoint.roots {
            StatepointRoots::Exact(roots) => !roots.contains(&Register::X(0)),
            _ => false,
        }));
        for statepoint in &sparse {
            let node = execution
                .instruction(statepoint.source.offset)
                .expect("sparse statepoint source belongs to execution IR");
            let facts = node
                .statepoint_facts(statepoint)
                .expect("collector-safe catch_end subsite facts");
            assert_eq!(facts.site(), statepoint.site());
            assert_eq!(facts.actions().len(), 1);
            assert_eq!(facts.actions()[0].source, statepoint.site());
            assert!(
                !execution.unresolved_outcomes().iter().any(|proof| matches!(
                    proof,
                    UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                        instruction,
                        subsite,
                        gap: dreamvm_ir::InternalSiteProofGap::WholeFrameYInitializationUnavailable,
                    } if *instruction == statepoint.source.offset && *subsite == statepoint.subsite
                ))
            );
        }

        let rejection = expect_rejection(&execution, &[]);
        for statepoint in &sparse {
            assert!(rejection_has(&rejection, |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::MissingStatepointResult { statepoint: missing }
                    if missing == statepoint
            )));
        }
        assert!(!rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::StatepointSiteFactsUnavailable { statepoint }
                if matches!(
                    statepoint.subsite,
                    InstructionSubsite::CatchEndStacktrace
                        | InstructionSubsite::CatchEndExitTuple
                )
        )));
        assert!(!rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::UnresolvedOutcome {
                proof: UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                    subsite: InstructionSubsite::CatchEndStacktrace
                        | InstructionSubsite::CatchEndExitTuple,
                    ..
                }
            }
        )));
    }

    #[test]
    fn real_bs_match_subsites_fail_closed_without_outer_validator_proofs() {
        let (_module, execution) = fixture_execution("bin_match", "parse_header", 1);
        assert!(execution.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                gap: dreamvm_ir::BsMatchProofGap::SitePrerequisite { .. },
                ..
            }
        )));
        let commands = execution
            .instructions()
            .iter()
            .flat_map(|node| node.statepoints().iter())
            .filter(|statepoint| {
                matches!(statepoint.subsite, InstructionSubsite::BsMatchCommand(_))
            })
            .collect::<Vec<_>>();
        assert_eq!(commands.len(), 3);
        assert_eq!(
            commands
                .iter()
                .map(|statepoint| (statepoint.subsite, statepoint.roots.clone()))
                .collect::<Vec<_>>(),
            [
                (
                    InstructionSubsite::BsMatchCommand(1),
                    StatepointRoots::LiveXPrefix(1),
                ),
                (
                    InstructionSubsite::BsMatchCommand(2),
                    StatepointRoots::LiveXPrefix(2),
                ),
                (
                    InstructionSubsite::BsMatchCommand(3),
                    StatepointRoots::LiveXPrefix(3),
                ),
            ]
        );
        for (statepoint, live) in commands.iter().zip([1, 2, 3]) {
            let node = execution
                .instruction(statepoint.source.offset)
                .expect("statepoint source belongs to execution IR");
            assert!(node.statepoint_facts(statepoint).is_none());
            let InstructionSubsite::BsMatchCommand(command) = statepoint.subsite else {
                unreachable!("filtered command statepoint")
            };
            for gap in [
                InternalSiteProofGap::MatchContextTypeUnavailable,
                InternalSiteProofGap::WholeFrameYInitializationUnavailable,
            ] {
                assert!(execution.unresolved_outcomes().iter().any(|proof| matches!(
                    proof,
                    UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                        command: actual_command,
                        gap: BsMatchProofGap::SitePrerequisite { gap: actual_gap },
                        ..
                    } if *actual_command == command && *actual_gap == gap
                )));
            }
            assert!(execution.unresolved_outcomes().iter().any(|proof| matches!(
                proof,
                UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                    command: actual_command,
                    gap: BsMatchProofGap::LivePrefixInitializationUnproven {
                        live: actual_live,
                    },
                    ..
                } if *actual_command == command && *actual_live == live
            )));
        }
        assert!(
            !execution.unresolved_outcomes().iter().any(|proof| matches!(
                proof,
                UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                    gap: BsMatchProofGap::PriorCommandUnresolved { .. },
                    ..
                }
            ))
        );

        let rejection = expect_rejection(&execution, &[]);
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::UnresolvedOutcome {
                proof: UnresolvedOutcomeProof::UnprovenBsMatchCommand { .. }
            }
        )));
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::StatepointSiteFactsUnavailable { statepoint }
                if matches!(statepoint.subsite, InstructionSubsite::BsMatchCommand(_))
        )));
    }

    #[test]
    fn backend_dataflow_needs_an_exact_compiler_owned_result() {
        let (_module, execution) = fixture_execution("wait_timeout_test", "block", 0);
        let complete = complete_test_results(&execution);
        assert!(
            complete
                .iter()
                .any(|result| matches!(result.statepoint.roots, StatepointRoots::BackendDataflow))
        );
        let rejection = expect_rejection(&execution, &complete);
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingSingleCommitPolicy {
                semantic: SemanticEffect {
                    kind: SemanticEffectKind::Mailbox(MailboxEffect::Commit),
                    ..
                },
                ..
            }
        )));

        let mut missing = complete;
        let result = missing
            .iter_mut()
            .find(|result| matches!(result.statepoint.roots, StatepointRoots::BackendDataflow))
            .unwrap();
        result.backend_dataflow = None;
        let rejection = expect_rejection(&execution, &missing);
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::BackendDataflowUnresolved { .. }
        )));
    }

    #[test]
    fn compiler_created_dynamic_terms_join_the_exact_root_inventory() {
        let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
        let complete = complete_test_results(&execution);
        let mut missing_root = complete.clone();
        let value = StatepointValue::CompilerValue {
            ordinal: 99,
            representation: StatepointValueRepresentation::TermWord,
        };
        let result = &mut missing_root[0];
        let mut materialize = result.materialize.as_ref().unwrap().to_vec();
        materialize.push(value);
        result.materialize = Some(materialize.into_boxed_slice());
        let word = result
            .storage
            .as_ref()
            .unwrap()
            .layout
            .activation_spill_words;
        result
            .storage
            .as_mut()
            .unwrap()
            .layout
            .activation_spill_words += 1;
        let mut locations = result.locations.as_ref().unwrap().to_vec();
        locations.push(StatepointValueLocation {
            value,
            location: StatepointLocation::ActivationWordSpill {
                word,
                representation: StatepointValueRepresentation::TermWord,
                mutability: StatepointLocationMutability::Writable,
            },
        });
        result.locations = Some(locations.into_boxed_slice());

        let rejection = expect_rejection(&execution, &missing_root);
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::UnrootedDynamicTerm { value: missing, .. }
                if *missing == value
        )));

        let result = &mut missing_root[0];
        let statepoint = result.statepoint.clone();
        let mut additional = result
            .additional_term_roots
            .as_ref()
            .unwrap()
            .roots
            .to_vec();
        additional.push(value);
        result.additional_term_roots = Some(CompilerAdditionalTermRootResult::exact(
            &statepoint,
            additional,
        ));
        let certificate = verify_statepoint_schema(&execution, &missing_root)
            .expect("exact compiler term liveness makes the dynamic value a root");
        assert!(certificate.descriptors()[0].roots().contains(&value));
    }

    #[test]
    fn static_storage_bounds_and_term_owners_fail_closed() {
        let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
        let complete = complete_test_results(&execution);

        let mut running_oob = complete.clone();
        running_oob[0]
            .storage
            .as_mut()
            .unwrap()
            .layout
            .running_x_words = 0;
        assert!(rejection_has(
            &expect_rejection(&execution, &running_oob),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::RunningBankOutOfBounds { .. }
            )
        ));

        let mut foreign_storage = complete.clone();
        foreign_storage[0].storage.as_mut().unwrap().subsite =
            InstructionSubsite::BsMatchCommand(0);
        assert!(rejection_has(
            &expect_rejection(&execution, &foreign_storage),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::StorageLayoutIdentityMismatch { .. }
            )
        ));

        let mut spill_oob = complete.clone();
        spill_oob[0].locations.as_mut().unwrap()[0].location =
            StatepointLocation::ActivationWordSpill {
                word: 0,
                representation: StatepointValueRepresentation::TermWord,
                mutability: StatepointLocationMutability::Writable,
            };
        assert!(rejection_has(
            &expect_rejection(&execution, &spill_oob),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::ActivationSpillOutOfBounds { .. }
            )
        ));

        let mut raw_term = complete.clone();
        raw_term[0].locations.as_mut().unwrap()[0].location = StatepointLocation::Constant {
            bits: 0x1000,
            representation: StatepointValueRepresentation::TermWord,
        };
        assert!(rejection_has(
            &expect_rejection(&execution, &raw_term),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::UnvalidatedTermConstant { bits: 0x1000, .. }
            )
        ));

        let mut unbound_literal = complete.clone();
        unbound_literal[0].locations.as_mut().unwrap()[0].location =
            StatepointLocation::BindingLiteral { ordinal: 7 };
        assert!(rejection_has(
            &expect_rejection(&execution, &unbound_literal),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::UnboundLiteralLocation { ordinal: 7, .. }
            )
        ));

        let mut incompatible_resident = complete;
        let value = StatepointValue::CompilerValue {
            ordinal: 3,
            representation: StatepointValueRepresentation::UnboxedInteger,
        };
        let result = &mut incompatible_resident[0];
        let mut materialize = result.materialize.as_ref().unwrap().to_vec();
        materialize.push(value);
        result.materialize = Some(materialize.into_boxed_slice());
        let slot = StatepointResidentSlot {
            field: StatepointResidentField::HelperResult(3),
            representation: StatepointValueRepresentation::UnboxedInteger,
            mutability: StatepointLocationMutability::Writable,
        };
        let mut slots = result
            .storage
            .as_ref()
            .unwrap()
            .layout
            .resident_slots
            .to_vec();
        slots.push(slot);
        result.storage.as_mut().unwrap().layout.resident_slots = slots.into_boxed_slice();
        let mut locations = result.locations.as_ref().unwrap().to_vec();
        locations.push(StatepointValueLocation {
            value,
            location: StatepointLocation::ResidentWordField {
                field: slot.field,
                representation: slot.representation,
                mutability: slot.mutability,
            },
        });
        result.locations = Some(locations.into_boxed_slice());
        assert!(rejection_has(
            &expect_rejection(&execution, &incompatible_resident),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::ResidentFieldValueMismatch { value: found, .. }
                    if *found == value
            )
        ));
    }

    #[test]
    fn every_root_location_mutation_fails_closed() {
        let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
        let complete = complete_test_results(&execution);
        let roots = test_only_exact_roots(&complete[0].statepoint);

        for root in roots.iter().copied() {
            let mut mutated = complete.clone();
            let locations = mutated[0].locations.as_mut().unwrap();
            *locations = locations
                .iter()
                .copied()
                .filter(|binding| binding.value != root)
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let rejection = expect_rejection(&execution, &mutated);
            assert!(rejection_has(&rejection, |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::MissingLocation { value, .. } if *value == root
            )));
        }

        let root = roots[0];
        let mut duplicate = complete.clone();
        let first = duplicate[0].locations.as_ref().unwrap()[0];
        let mut locations = duplicate[0].locations.as_ref().unwrap().to_vec();
        locations.push(first);
        duplicate[0].locations = Some(locations.into_boxed_slice());
        assert!(rejection_has(
            &expect_rejection(&execution, &duplicate),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::DuplicateLocationForValue { value, .. }
                    if *value == root
            )
        ));

        let mut mistyped = complete.clone();
        mistyped[0].locations.as_mut().unwrap()[0].location =
            StatepointLocation::ActivationWordSpill {
                word: 0,
                representation: StatepointValueRepresentation::UnboxedFloat,
                mutability: StatepointLocationMutability::Writable,
            };
        assert!(rejection_has(
            &expect_rejection(&execution, &mistyped),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::LocationRepresentationMismatch { .. }
            )
        ));

        let mut immutable = complete.clone();
        immutable[0].locations.as_mut().unwrap()[0].location =
            StatepointLocation::BindingLiteral { ordinal: 0 };
        assert!(rejection_has(
            &expect_rejection(&execution, &immutable),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::ImmutableRootLocation { .. }
            )
        ));

        let mut wrong_bank = complete.clone();
        wrong_bank[0].locations.as_mut().unwrap()[0].location =
            StatepointLocation::RunningXBank { index: 1 };
        assert!(rejection_has(
            &expect_rejection(&execution, &wrong_bank),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::RunningBankRegisterMismatch { .. }
            )
        ));

        let mut aliased = complete;
        let first_location = aliased[0].locations.as_ref().unwrap()[0].location;
        aliased[0].locations.as_mut().unwrap()[1].location = first_location;
        assert!(rejection_has(
            &expect_rejection(&execution, &aliased),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::AliasedCanonicalLocation { .. }
            )
        ));
    }

    #[test]
    fn every_required_inventory_mutation_fails_closed() {
        let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
        let complete = complete_test_results(&execution);
        let root = test_only_exact_roots(&complete[0].statepoint)[0];

        let mut missing_root = complete.clone();
        let values = missing_root[0].materialize.as_ref().unwrap();
        missing_root[0].materialize = Some(
            values
                .iter()
                .copied()
                .filter(|value| *value != root)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        assert!(rejection_has(
            &expect_rejection(&execution, &missing_root),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::RootNotMaterialized { root: value, .. }
                    if *value == root
            )
        ));

        let action_count = complete[0].actions.as_ref().unwrap().len();
        assert!(action_count > 0);
        for removed in 0..action_count {
            let mut mutated = complete.clone();
            let mut actions = mutated[0].actions.as_ref().unwrap().to_vec();
            actions.remove(removed);
            mutated[0].actions = Some(actions.into_boxed_slice());
            assert!(rejection_has(
                &expect_rejection(&execution, &mutated),
                |blocker| matches!(blocker, StatepointSchemaBlocker::MissingAction { .. })
            ));
        }

        let effect_count = complete[0].effects.as_ref().unwrap().len();
        assert!(effect_count > 0);
        for removed in 0..effect_count {
            let mut mutated = complete.clone();
            let mut effects = mutated[0].effects.as_ref().unwrap().to_vec();
            effects.remove(removed);
            mutated[0].effects = Some(effects.into_boxed_slice());
            assert!(rejection_has(
                &expect_rejection(&execution, &mutated),
                |blocker| matches!(blocker, StatepointSchemaBlocker::MissingEffect { .. })
            ));
        }

        let mut wrong_protocol = complete.clone();
        let protocol = &mut wrong_protocol[0].effects.as_mut().unwrap()[0].protocol;
        *protocol = if *protocol == StatepointEffectProtocol::SingleCommit {
            StatepointEffectProtocol::InternalMutation
        } else {
            StatepointEffectProtocol::SingleCommit
        };
        assert!(rejection_has(
            &expect_rejection(&execution, &wrong_protocol),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::EffectProtocolMismatch { .. }
            )
        ));

        let mut wrong_sync_source = complete.clone();
        wrong_sync_source[0]
            .synchronization
            .as_mut()
            .unwrap()
            .inputs[0]
            .source =
            StatepointSyncInputSource::ExecutionField(StatepointExecutionField::ReductionBudget);
        assert!(rejection_has(
            &expect_rejection(&execution, &wrong_sync_source),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::SyncInputFieldMismatch { .. }
            )
        ));

        let mut unknown_sync_writer = complete.clone();
        unknown_sync_writer[0]
            .synchronization
            .as_mut()
            .unwrap()
            .outputs[0]
            .writer = StatepointSyncOutputWriter::Action(StaticActionId(u32::MAX));
        assert!(rejection_has(
            &expect_rejection(&execution, &unknown_sync_writer),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::SyncOutputActionOutOfRange { .. }
            )
        ));

        let mut foreign_policy = complete.clone();
        foreign_policy[0].policy.as_mut().unwrap().subsite = InstructionSubsite::BsMatchCommand(0);
        assert!(rejection_has(
            &expect_rejection(&execution, &foreign_policy),
            |blocker| matches!(
                blocker,
                StatepointSchemaBlocker::PolicyIdentityMismatch { .. }
            )
        ));

        let clearers: [fn(&mut StatepointCompilerResult); 6] = [
            |result: &mut StatepointCompilerResult| result.additional_term_roots = None,
            |result: &mut StatepointCompilerResult| result.storage = None,
            |result: &mut StatepointCompilerResult| result.synchronization = None,
            |result: &mut StatepointCompilerResult| result.reload = None,
            |result: &mut StatepointCompilerResult| result.policy = None,
            |result: &mut StatepointCompilerResult| result.exception = None,
        ];
        for clear in clearers {
            let mut mutated = complete.clone();
            clear(&mut mutated[0]);
            assert!(!expect_rejection(&execution, &mutated).blockers().is_empty());
        }

        let mut deterministic = complete;
        deterministic[0].synchronization = None;
        deterministic[0].policy = None;
        deterministic[0].reload = None;
        assert_eq!(
            expect_rejection(&execution, &deterministic),
            expect_rejection(&execution, &deterministic),
            "lookup hash seeds must not influence blocker ordering"
        );
    }

    #[test]
    fn certificate_rebinding_compares_complete_semantic_facts() {
        let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
        let results = complete_test_results(&execution);
        let certificate = verify_statepoint_schema(&execution, &results).unwrap();

        let mut changed_module = fixture_module("register_storage_pressure");
        let function = changed_module
            .functions
            .iter()
            .find(|function| {
                changed_module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "over8")
                    && function.arity == 9
            })
            .unwrap()
            .clone();
        let range = changed_module
            .function_instruction_range(&function)
            .unwrap();
        let changed = changed_module.instructions[range]
            .iter_mut()
            .find_map(|instruction| match instruction {
                Instruction::PutTuple { dst, .. } => Some(dst),
                Instruction::Move {
                    src: Operand::Register(_),
                    dst,
                } => Some(dst),
                _ => None,
            })
            .expect("fixture has a semantic register definition");
        *changed = Register::X(31);
        let changed_execution = changed_module
            .analyze_function(&function)
            .expect("mutated fixture remains structurally analyzable")
            .compiler_execution_ir();

        assert_eq!(execution.source, changed_execution.source);
        assert_eq!(execution.function, changed_execution.function);
        assert_eq!(
            execution.instruction_range(),
            changed_execution.instruction_range()
        );
        assert!(
            execution
                .instructions()
                .iter()
                .map(|instruction| instruction.source)
                .eq(changed_execution
                    .instructions()
                    .iter()
                    .map(|instruction| instruction.source))
        );
        assert!(matches!(
            certificate.bind(&changed_execution),
            Err(StatepointSchemaBindingError::SemanticFacts)
        ));
    }

    #[test]
    fn exception_recipes_reference_exact_retained_handler_actions() {
        let (_module, execution) = fixture_execution("try_catch_test", "catch_throw", 1);
        let results = test_results_for_exact_sites(&execution);
        let result = results
            .iter()
            .find(|result| {
                result.statepoint.subsite == InstructionSubsite::Instruction
                    && execution
                        .instruction(result.statepoint.source.offset)
                        .is_some_and(|instruction| {
                            instruction.actions().iter().any(|action| {
                                is_exception_action(action)
                                    && matches!(&action.transfer.frame, FrameTransfer::Restore(_))
                            })
                        })
            })
            .expect("catch fixture has an instruction exception statepoint");
        let instruction = execution
            .instruction(result.statepoint.source.offset)
            .expect("statepoint source instruction");
        let pre_state = match instruction.reachability {
            InstructionReachability::Reachable(state) => state,
            _ => panic!("selected statepoint must be reachable"),
        };
        assert!(pre_state.active_handler.is_some());

        let mut blockers =
            StatepointSchemaBlockerInventory::new(0).expect("reserve test descriptor blockers");
        let descriptor = verify_descriptor(
            StaticStatepointId(0),
            pre_state,
            instruction.actions(),
            instruction.effects(),
            result,
            &mut blockers,
        )
        .unwrap_or_else(|| panic!("complete descriptor rejected: {blockers:?}"));
        let StatepointExceptionRequirement::Reconstruct { actions, .. } = descriptor.exception()
        else {
            panic!("handler action must retain an exception recipe");
        };
        assert!(!actions.is_empty());
        assert!(actions.iter().all(|action| {
            let requirement = &descriptor.actions()[action.get() as usize];
            requirement.action() == *action && is_exception_action(requirement.semantic())
        }));
        assert!(actions.iter().any(|action| {
            matches!(
                &descriptor.actions()[action.get() as usize]
                    .semantic()
                    .transfer
                    .frame,
                FrameTransfer::Restore(_)
            )
        }));
    }

    #[test]
    fn missing_runtime_policies_remain_typed_fail_closed_inputs() {
        let (_module, execution) = fixture_execution("wait_timeout_test", "block", 0);
        let complete = complete_test_results(&execution);
        let rejection = expect_rejection(&execution, &complete);
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingSingleCommitPolicy {
                semantic: SemanticEffect {
                    kind: SemanticEffectKind::Mailbox(MailboxEffect::Commit),
                    ..
                },
                ..
            }
        )));

        let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
        let mut missing_policy = complete_test_results(&execution);
        missing_policy[0].policy = None;
        let rejection = expect_rejection(&execution, &missing_policy);
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingPolicyResolution { .. }
        )));
    }

    #[test]
    fn schema_observation_and_inventory_bounds_fail_closed() {
        let field = StatepointSchemaObservationField::BoxedPayloadRequestedBytes;
        assert_eq!(
            checked_requested_bytes(field, usize::MAX, 2),
            Err(StatepointSchemaResourceError::ObservationOverflow { field })
        );
        let mut counter = usize::MAX;
        assert_eq!(
            checked_observation_add(field, &mut counter, 1),
            Err(StatepointSchemaResourceError::ObservationOverflow { field })
        );
        assert_eq!(counter, usize::MAX);
        assert!(matches!(
            reserved_vec::<u8>(StatepointVerifierInventory::Descriptors, usize::MAX),
            Err(StatepointSchemaResourceError::InventoryReservationFailed {
                inventory: StatepointVerifierInventory::Descriptors,
                requested: usize::MAX,
            })
        ));
        assert!(matches!(
            reserved_hash_set::<u8>(
                StatepointVerifierInventory::SemanticStatepointKeys,
                usize::MAX,
            ),
            Err(StatepointSchemaResourceError::InventoryReservationFailed {
                inventory: StatepointVerifierInventory::SemanticStatepointKeys,
                requested: usize::MAX,
            })
        ));
        assert!(matches!(
            reserved_hash_map::<u8, u8>(StatepointVerifierInventory::CompilerResults, usize::MAX,),
            Err(StatepointSchemaResourceError::InventoryReservationFailed {
                inventory: StatepointVerifierInventory::CompilerResults,
                requested: usize::MAX,
            })
        ));

        let mut blockers =
            StatepointSchemaBlockerInventory::new(0).expect("reserve the emergency blocker slot");
        assert!(!blockers.ensure_spare(usize::MAX));
        blockers.push(StatepointSchemaBlocker::TooManyStatepoints);
        let rejection = blockers.into_rejection();
        assert_eq!(rejection.blockers().len(), 1);
        assert!(matches!(
            rejection.blockers()[0],
            StatepointSchemaBlocker::InventoryReservationFailed {
                inventory: StatepointVerifierInventory::Blockers,
                requested: usize::MAX,
            }
        ));

        let resource = StatepointSchemaResourceError::ObservationOverflow { field };
        let rejection = resource_rejection(resource);
        assert!(rejection.blockers().is_empty());
        assert_eq!(rejection.resource_error(), Some(resource));
    }

    #[test]
    fn effect_protocols_preserve_commit_suspend_and_raise_boundaries() {
        let protocol = |kind| {
            required_effect_protocol(SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind,
            })
        };
        assert_eq!(
            protocol(SemanticEffectKind::Mailbox(MailboxEffect::Commit)),
            StatepointEffectProtocol::SingleCommit
        );
        assert_eq!(
            protocol(SemanticEffectKind::SendCommit),
            StatepointEffectProtocol::SingleCommit
        );
        assert_eq!(
            protocol(SemanticEffectKind::Suspend),
            StatepointEffectProtocol::Suspension
        );
        assert_eq!(
            protocol(SemanticEffectKind::Raise(dreamvm_ir::RaiseEffect::May)),
            StatepointEffectProtocol::Exception
        );
    }

    #[test]
    fn exception_values_have_one_unambiguous_representation() {
        assert_eq!(
            StatepointValue::ExceptionClassCode.representation(),
            StatepointValueRepresentation::MachineWord
        );
        assert_eq!(
            StatepointValue::ExceptionReason.representation(),
            StatepointValueRepresentation::TermWord
        );
        assert_eq!(
            StatepointValue::ExceptionTraceTerm.representation(),
            StatepointValueRepresentation::TermWord
        );
        assert_eq!(
            StatepointValue::ExceptionTraceHandle.representation(),
            StatepointValueRepresentation::MachineWord
        );

        let (_module, execution) = fixture_execution("try_catch_test", "catch_throw", 1);
        let mut empty_recipe = test_results_for_exact_sites(&execution);
        let result = empty_recipe
            .iter_mut()
            .find(|result| {
                matches!(
                    result.exception.as_ref().map(|resolution| &resolution.kind),
                    Some(CompilerExceptionResolutionKind::Reconstruct { .. })
                )
            })
            .expect("real catch fixture has an exception reconstruction site");
        result.exception = Some(CompilerExceptionResolution::reconstruct([]));
        let rejection = expect_rejection(&execution, &empty_recipe);
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingExceptionClass { .. }
        )));
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingExceptionReason { .. }
        )));
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingExceptionTrace { .. }
        )));
    }

    #[test]
    fn borrowed_loop_plan_binds_real_counter_fixture_and_symbolic_tail() {
        let bifs = BifTable::new();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
            .expect("committed counter fixture parses");
        let module = lower(&repr, &bifs).expect("committed counter fixture lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "add_loop")
                    && function.arity == 2
            })
            .expect("fixture contains the recursive counter loop");

        let plan = prepare_borrowed_loop_plan(&module, function, &bifs)
            .expect("real counter loop is within the closed borrowed-loop grammar");
        let shape = plan.shape();
        assert_eq!(shape.arity, 2);
        assert_eq!(shape.count_argument, 1);
        assert_eq!(shape.frame_slots, 2);
        assert_eq!(
            plan.entry_argument_role(0),
            Some(BorrowedLoopValue::Argument(0))
        );
        assert_eq!(
            plan.entry_argument_role(1),
            Some(BorrowedLoopValue::Counter)
        );
        assert_eq!(plan.entry_argument_role(2), None);
        match plan.sites()[shape.effect_call as usize].operation {
            BorrowedLoopOperation::CallExt {
                arity: 3,
                module: module_atom,
                function: function_atom,
            } => {
                assert_eq!(
                    module.atom(module_atom).map(|atom| atom.as_str()),
                    Some("counters")
                );
                assert_eq!(
                    module.atom(function_atom).map(|atom| atom.as_str()),
                    Some("add")
                );
            }
            operation => panic!("unexpected effect operation: {operation:?}"),
        }
        let decrement = plan.sites()[shape.small_decrement as usize];
        assert!(
            matches!(
                decrement.operation,
                BorrowedLoopOperation::SmallSubtract {
                    bif: BorrowedLoopBif::ErlangSubtract,
                    left: Register::Y(0),
                    right: BorrowedLoopOperand::Literal(ModuleValue::Small(1)),
                    destination: Register::X(1),
                    live: 0,
                }
            ),
            "unexpected decrement source fact: {:?}",
            decrement.operation
        );
        assert_eq!(
            decrement.registers_before.value(Register::Y(0)),
            BorrowedLoopValue::Counter
        );
        let effect = plan.sites()[shape.effect_call as usize];
        assert_eq!(
            effect.registers_before.value(Register::X(0)),
            BorrowedLoopValue::LoopCarriedArgument(0)
        );
        assert_eq!(
            effect.registers_before.value(Register::X(1)),
            BorrowedLoopValue::Literal(ModuleValue::Small(1))
        );
        assert_eq!(
            plan.tail_arguments()[usize::from(shape.count_argument)],
            BorrowedLoopValue::CounterMinusOne
        );
        assert_eq!(
            plan.backedge_argument_role(0),
            Some(BorrowedLoopValue::LoopCarriedArgument(0))
        );
        assert_eq!(
            plan.backedge_argument_role(1),
            Some(BorrowedLoopValue::CounterMinusOne)
        );
        assert_eq!(plan.backedge_argument_role(2), None);
        assert_eq!(
            plan.sites()[shape.deallocate as usize].post_frame,
            FrameState::NoFrame
        );
    }

    #[test]
    fn borrowed_loop_plan_seals_effect_result_backedge_argument() {
        let bifs = BifTable::new();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("callext_bif_loop"))
            .expect("committed CallExt loop fixture parses");
        let module = lower(&repr, &bifs).expect("committed CallExt loop fixture lowers");
        let function = module
            .functions
            .iter()
            .find(|function| {
                module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "run")
                    && function.arity == 2
            })
            .expect("fixture contains the CallExt loop");

        let plan = prepare_borrowed_loop_plan(&module, function, &bifs)
            .expect("real CallExt loop is within the closed borrowed-loop grammar");
        let shape = plan.shape();
        assert_eq!(shape.count_argument, 0);
        assert_eq!(
            plan.entry_argument_role(1),
            Some(BorrowedLoopValue::Argument(1))
        );
        let effect = plan.sites()[shape.effect_call as usize];
        assert_eq!(
            effect.registers_before.value(Register::X(0)),
            BorrowedLoopValue::LoopCarriedArgument(1)
        );
        assert_eq!(
            plan.backedge_argument_role(0),
            Some(BorrowedLoopValue::CounterMinusOne)
        );
        assert_eq!(
            plan.backedge_argument_role(1),
            Some(BorrowedLoopValue::EffectResult)
        );
    }
}
