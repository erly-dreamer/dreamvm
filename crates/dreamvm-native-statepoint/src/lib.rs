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

use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::ops::Range;

use dreamvm_ir::{
    CompilerExecutionIr, ControlFlowEdgeKind, ExecutionAction, ExecutionStatepoint, FReg,
    FunctionSourceIdentity, InstructionOffset, InstructionReachability, InstructionSource,
    InstructionState, InstructionSubsite, InstructionSubsiteFacts, MailboxEffect, Register,
    SemanticEffect, SemanticEffectKind, StatepointReason, StatepointRoots, UnresolvedOutcomeProof,
};
use thiserror::Error;

mod canonical_encoding;
mod integer_recursion_before_instruction;
pub use integer_recursion_before_instruction::{
    INTEGER_CURRENT_Y_WORDS, INTEGER_RUNNING_X_WORDS, IntegerRecursionBeforeInstructionEmission,
    IntegerRecursionBeforeInstructionRejection, IntegerRecursionBeforeInstructionSchema,
    IntegerRecursionBeforeInstructionSite, IntegerRecursionInstructionDebit,
    IntegerRecursionStatepointOwnership, OwnedIntegerRecursionParentRecords,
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

// Whole-operation evidence constructors stay absent until their compiler
// authorities land; the verifier already handles both kinds.
#[allow(dead_code)]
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
    values.sort();
    values.into_boxed_slice()
}

fn canonical_sync_inputs(inputs: &[StatepointSyncInput]) -> Box<[StatepointSyncInput]> {
    let mut inputs = inputs.to_vec();
    inputs.sort_by_key(|input| input.field);
    inputs.into_boxed_slice()
}

fn canonical_sync_outputs(outputs: &[StatepointSyncOutput]) -> Box<[StatepointSyncOutput]> {
    let mut outputs = outputs.to_vec();
    outputs.sort_by_key(|output| output.field);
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
    layout.resident_slots.sort_by_key(|slot| slot.field);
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
    canonical.sort_by_key(|binding| binding.value);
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
mod tests;
mod value;
pub use value::*;
