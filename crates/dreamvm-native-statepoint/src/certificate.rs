//! Schema certificates: the verifier inventory, observations, execution identity, certificate, and its binding.

use std::mem::size_of;
use std::ops::Range;

use dreamvm_ir::{
    CompilerExecutionIr, FunctionSourceIdentity, InstructionOffset, InstructionSource,
};
use thiserror::Error;

// @generated-imports
use crate::blocker::StatepointSchemaResourceError;
use crate::value::{
    STATEPOINT_SCHEMA_VERSION, StatepointActionRequirement, StatepointEffectRequirement,
    StatepointExceptionRequirement, StatepointResidentSlot, StatepointSchemaVersion,
    StatepointSyncInput, StatepointSyncOutput, StatepointValue, StatepointValueLocation,
    StaticActionId, StaticStatepointDescriptor,
};
use crate::{
    action_direct_payload_bytes, borrowed_execution_ir_requested_bytes, checked_observation_add,
    checked_observation_bytes, checked_requested_bytes, reserved_vec,
};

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

    pub(crate) fn from_execution(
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
    pub(crate) identity: StatepointExecutionIdentity,
    pub(crate) execution: &'execution CompilerExecutionIr,
    pub(crate) descriptors: Box<[StaticStatepointDescriptor]>,
    pub(crate) observation: StatepointSchemaObservation,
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

pub(crate) fn certificate_observation(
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
