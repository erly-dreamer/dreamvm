//! Fail-closed rejection vocabulary: the blocker enum, rejection, and resource errors.

use dreamvm_ir::{
    ExecutionStatepoint, InstructionSource, InstructionSubsite, SemanticEffect,
    UnresolvedOutcomeProof,
};
use thiserror::Error;

// @generated-imports
use crate::certificate::{StatepointSchemaObservationField, StatepointVerifierInventory};
use crate::value::{
    StatepointEffectProtocol, StatepointExecutionField, StatepointLocation,
    StatepointResidentField, StatepointValue, StatepointValueRepresentation, StaticActionId,
    StaticEffectId,
};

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
    pub(crate) storage: StatepointSchemaRejectionStorage,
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
pub(crate) enum StatepointSchemaRejectionStorage {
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
