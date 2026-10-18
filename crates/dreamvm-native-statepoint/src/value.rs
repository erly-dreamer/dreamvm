//! Statepoint value vocabulary: schema and id types, value locations, resume points, and the static descriptor.

use dreamvm_ir::{
    ExecutionAction, FReg, InstructionSite, InstructionSource, InstructionState,
    InstructionSubsite, Register, SemanticEffect, StatepointReason,
};
/// Current static statepoint descriptor schema.
pub const STATEPOINT_SCHEMA_VERSION: StatepointSchemaVersion = StatepointSchemaVersion::V1;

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
pub struct StaticStatepointId(pub(crate) u32);

impl StaticStatepointId {
    /// Return the canonical source-order ordinal.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Representation of one logical value at a native statepoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
    pub(crate) fn accepts(self, value: StatepointValue) -> bool {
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
    pub(crate) const fn representation(self) -> StatepointValueRepresentation {
        match self {
            Self::RunningXBank { .. } | Self::BindingLiteral { .. } => {
                StatepointValueRepresentation::TermWord
            }
            Self::ActivationWordSpill { representation, .. }
            | Self::ResidentWordField { representation, .. }
            | Self::Constant { representation, .. } => representation,
        }
    }

    pub(crate) const fn mutability(self) -> StatepointLocationMutability {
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
    pub(crate) running_x_words: u32,
    pub(crate) activation_spill_words: u32,
    pub(crate) resident_slots: Box<[StatepointResidentSlot]>,
}

/// Runtime execution field synchronized at a statepoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
pub struct StaticActionId(pub(crate) u32);

impl StaticActionId {
    /// Return the canonical action ordinal at the statepoint site.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Statepoint-subsite-local semantic effect ordinal.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StaticEffectId(pub(crate) u32);

impl StaticEffectId {
    /// Return the canonical effect ordinal after subsite filtering.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Complete reconstruction requirement for one reachable semantic action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatepointActionRequirement {
    pub(crate) action: StaticActionId,
    pub(crate) semantic: ExecutionAction,
    pub(crate) resume: StaticResumePoint,
    pub(crate) materialize: Box<[StatepointValue]>,
}

impl StatepointActionRequirement {
    /// Return the ordinal of the exact action in [`dreamvm_ir::CompilerExecutionIr`].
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
    pub(crate) effect: StaticEffectId,
    /// Exact source-subsite semantic effect retained from execution IR.
    pub(crate) semantic: SemanticEffect,
    /// Required compiler/runtime protocol class.
    pub(crate) protocol: StatepointEffectProtocol,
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
/// resembles a semantic function. Only [`crate::verify_statepoint_schema`] may
/// produce this value. This precursor is not a runtime-bound descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticStatepointDescriptor {
    pub(crate) schema: StatepointSchemaVersion,
    pub(crate) id: StaticStatepointId,
    pub(crate) source: InstructionSource,
    pub(crate) subsite: InstructionSubsite,
    pub(crate) reason: StatepointReason,
    pub(crate) pre_state: InstructionState,
    pub(crate) storage: StatepointStorageLayout,
    pub(crate) roots: Box<[StatepointValue]>,
    pub(crate) materialize: Box<[StatepointValue]>,
    pub(crate) sync_in: Box<[StatepointSyncInput]>,
    pub(crate) sync_out: Box<[StatepointSyncOutput]>,
    pub(crate) reload: Box<[StatepointValue]>,
    pub(crate) locations: Box<[StatepointValueLocation]>,
    pub(crate) actions: Box<[StatepointActionRequirement]>,
    pub(crate) effects: Box<[StatepointEffectRequirement]>,
    pub(crate) reduction: StatepointReductionRule,
    pub(crate) interrupt: StatepointInterruptRule,
    pub(crate) exception: StatepointExceptionRequirement,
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
