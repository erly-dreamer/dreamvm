//! Define the versioned native-entry ABI, persistent artifact identity, helper
//! catalog, per-module artifact manifest, and target contract that DREAM's
//! native-code producers, static build, and runtime binding share.
//!
//! This is an internal contract crate: it names the vocabulary those components
//! exchange and does not compile, link, or invoke any code itself.
//!
//! # Quick start
//!
//! The target and ABI vocabulary is usable now without a codegen backend.
//! Classifying a target and negotiating a layout need no runtime:
//!
//! ```
//! use dreamvm_native_code::{
//!     AbiHeader, AbiKind, AbiLayout, AbiRequirement, AbiVersion,
//!     NativeExecutionProduct, SupportedTarget, TargetSpec,
//! };
//!
//! let target = TargetSpec::baseline_x86_64_linux();
//! assert_eq!(target.support(), Ok(SupportedTarget::X86_64LinuxElfBaseline));
//!
//! let provided = AbiHeader::new(
//!     AbiKind::CODE_CTX,
//!     NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
//!     AbiLayout::new(48, 8),
//! );
//! let requirement = AbiRequirement {
//!     kind: AbiKind::CODE_CTX,
//!     minimum_version: AbiVersion::new(1, 2),
//!     minimum_layout: AbiLayout::new(48, 8),
//! };
//! assert!(provided.check(requirement).is_ok());
//! ```
//!
//! # Background
//!
//! When DREAM compiles a BEAM function to native code, the result re-enters the
//! runtime through a fixed two-argument entry and a table of typed helpers
//! rather than calling runtime internals directly. Native code also cannot
//! persist raw pointers across a process restart, so DREAM separates three
//! opaque contexts: a call-scoped [`NativeFrame`], a VM-scoped [`RuntimeCtx`],
//! and a module-generation-scoped [`CodeCtx`]. [`AbiHeader`] negotiates the
//! version and layout of each at the boundary. This crate owns that contract;
//! the lowering, object emission, and execution live in the consumer crates.
//!
//! # Main entry points
//!
//! - [`AbiHeader`] and [`AbiRequirement`] negotiate a concrete native layout
//!   against a consumer's minimum version, kind, and size.
//! - [`NativeEntry`] and [`NativeTarget`] name the generated entry ABI and its
//!   inseparable entry/context binding.
//! - [`NativeHelper`] and [`validate_runtime_helper_table`] pin the typed
//!   runtime-helper catalog and reject an incompatible dense table before
//!   generated code can use it.
//! - [`PersistentArtifactKey`] canonically fingerprints every compiler, target,
//!   runtime, and schema dimension of one native artifact.
//! - [`ArtifactManifest`] binds that exact key to one finished object, its
//!   closed definition graph, runtime materials, ABI requirements, fallback
//!   entries, dense context bindings, and the distinct local relocations that
//!   remain at actual call sites in the finished object.
//!   Its typed material kinds can identify portable module-value coordinates
//!   without serializing a runtime term, activated module, or address. The
//!   backend owns the coordinate payload codec and exact-owner binding.
//! - [`ArtifactFunctionSymbol`] derives a deterministic, portable linker name
//!   from an exact artifact digest and stable local function identity.
//! - [`TextArtifactDescriptor`] validates the pointer-free declared value and
//!   exact ledger that a backend joins to its private executable-map owner.
//!   The VM-local store and generation binding remain later work.
//! - [`NativeDiagnosticRecord`] persists definition, rejection, semantic
//!   decision, source-attribution, and compiler evidence without extending the
//!   runtime manifest or native ABI.
//! - [`NativeDiagnosticDirectory`] explicitly opens or creates one opt-in
//!   sidecar directory and atomically persists canonical diagnostic records.
//! - [`NativeLiveCodeIndex`] binds finalized live-JIT address ranges to the
//!   existing diagnostic definition and producer identities for one explicit
//!   profiling run and code lifetime.
//! - [`NativeBoundaryProbe`] joins one exact diagnostic definition and BEAM
//!   call site to ephemeral runtime route and phase counts when the nondefault
//!   `test-observability` feature is enabled.
//! - [`TargetSpec::support`] classifies a target against the initial contract.
//! - [`StaticArtifactRegistration`] is an inert description of statically linked
//!   text; it installs no registry and calls no entry.
//!
//! # Related crates
//!
//! - [`dreamvm_loader`] owns the raw BEAM source identity
//!   ([`dreamvm_loader::BeamSourceIdentity`] and [`dreamvm_loader::RawBeamSha256`])
//!   that [`PersistentArtifactKey`] builds on.
//! - `dreamvm-jit-cranelift` is the Cranelift lowering and object-emission
//!   backend that produces artifacts described by this vocabulary.
//! - `dreamvm-interp` is the interpreter peer that shares the deoptimization
//!   and continuation protocol versions recorded in [`ArtifactSchemaVersions`].
//!
//! # Runtime stance
//!
//! Synchronous, with filesystem I/O confined to the explicitly constructed
//! [`NativeDiagnosticDirectory`]. Normal builds perform no async work, global
//! registration, native invocation, object loading, or executable-memory
//! management. The nondefault `test-observability` feature permits one
//! process-wide, RAII-scoped exact-site probe; it publishes no runtime entry
//! and changes no native ABI. The crate contains no `unsafe` block:
//! the unsafe [`NativeEntry`] type records the caller's obligation, but this
//! crate never invokes it. Only the deterministic baseline x86_64 Linux ELF
//! target is initially supported.

#![forbid(unsafe_code)]

mod abi;
mod artifact;
mod diagnostic_storage;
mod diagnostics;
mod helper;
mod live_code_index;
mod manifest;
mod native_code_service;
mod product;
mod registration;
mod runtime_observability;
mod symbol;
mod target;
mod text_artifact;
mod vm_text_plan;

pub use abi::{
    ABI_MAGIC, AbiCompatibilityError, AbiHeader, AbiKind, AbiLayout, AbiRequirement, AbiVersion,
    CodeCtx, HelperOrdinal, HelperSignatureId, NativeEntry, NativeFrame, NativeTarget, RuntimeCtx,
};
pub use artifact::{
    ARTIFACT_KEY_ENCODING_VERSION, ArtifactDimensionKind, ArtifactDimensions,
    ArtifactKeyDecodeError, ArtifactKeyDigest, ArtifactSchemaVersions, CodegenPolicy,
    CompilerIdentity, Fingerprint, PersistentArtifactError, PersistentArtifactKey, RuntimeIdentity,
};
pub use diagnostic_storage::{
    NATIVE_DIAGNOSTIC_STORAGE_MAX_FILE_NAME_BYTES, NATIVE_DIAGNOSTIC_STORAGE_MAX_RECORD_BYTES,
    NativeDiagnosticDirectory, NativeDiagnosticFileName, NativeDiagnosticStorageError,
    NativeDiagnosticWrite, NativeDiagnosticWriteStatus, native_diagnostic_file_name,
};
pub use diagnostics::{
    NATIVE_DIAGNOSTIC_ENCODING_VERSION, NATIVE_DIAGNOSTIC_SCHEMA_VERSION, NativeCodePlacement,
    NativeCompilerEvidence, NativeDefinitionDiagnostic, NativeDiagnosticArtifactKey,
    NativeDiagnosticBackend, NativeDiagnosticBytes, NativeDiagnosticCallingConvention,
    NativeDiagnosticDecodeLimits, NativeDiagnosticDefinition, NativeDiagnosticError,
    NativeDiagnosticMfa, NativeDiagnosticProducerIdentity, NativeDiagnosticProduct,
    NativeDiagnosticRecord, NativeDiagnosticRelocation, NativeDiagnosticRelocationKind,
    NativeDiagnosticRelocationTarget, NativeDiagnosticText, NativeDiagnosticValue,
    NativeEmissionRecipe, NativeExitKind, NativeGuardDisposition, NativeGuardKind,
    NativeMachineSourceRange, NativeRejectionDiagnostic, NativeRejectionPhase,
    NativeRejectionReason, NativeSemanticDecision, NativeSourceId, NativeSourceLocation,
    NativeSourceSite, NativeTypeFact, NativeTypeFactId, SharedNativeDefinitionIdentity,
    SyntheticSourceKind,
};
pub use helper::{
    FRAME_CODE_3_U64_TO_U64, HELPER_CATALOG_VERSION, HelperTableError, NativeHelper,
    RuntimeHelperBinding, UnknownHelperOrdinal, helper_abi_fingerprint,
    validate_runtime_helper_table,
};
pub use live_code_index::{
    NativeLiveCodeAddressRange, NativeLiveCodeEntry, NativeLiveCodeIndex, NativeLiveCodeIndexError,
    NativeLiveCodeLifetime, NativeLiveCodeRunEpoch, NativeLiveCodeTime,
};
pub use manifest::{
    ARTIFACT_MANIFEST_ENCODING_VERSION, ARTIFACT_MATERIAL_SYMBOL_ENCODING_VERSION,
    ArtifactAbiRequirements, ArtifactCallConvention, ArtifactDefinition, ArtifactDefinitionLinkage,
    ArtifactManifest, ArtifactManifestDecodeLimits, ArtifactManifestError, ArtifactMaterial,
    ArtifactMaterialKind, ArtifactObjectIdentity, ArtifactRelocation, ArtifactRelocationEncoding,
    ArtifactRelocationKind,
};
pub use native_code_service::{
    NativeCodeBackendWitness, NativeCodeCodeServerGrant, NativeCodeCodeServerWitness,
    NativeCodeServiceBackendFactory, NativeCodeServiceFactory, NativeCodeServiceLifecycle,
    NativeCodeServiceOwner,
};
pub use product::NativeExecutionProduct;
pub use registration::{
    ArtifactEntryOrdinal, ArtifactMaterialOrdinal, ArtifactProviderCompatibilityError,
    CandidateFallback, PlannedStaticEntry, PlannedStaticMaterial, RuntimeFingerprintKind,
    STATIC_ARTIFACT_CATALOG_SYMBOL_ENCODING_VERSION, StaticArtifactCandidate,
    StaticArtifactProvider, StaticArtifactRegistration, StaticArtifactRegistrationPlan,
    StaticArtifactValidationError, StaticEntryDescriptor, StaticMaterialDescriptor,
    ValidatedStaticArtifactRegistration,
};
pub use runtime_observability::{
    NativeBoundaryEvent, NativeBoundaryProbe, NativeBoundaryProbeError, NativeBoundaryScope,
    NativeBoundarySelector, NativeBoundarySnapshot, enter_native_boundary_callsite,
    enter_native_boundary_definition, record_native_boundary_event,
};
pub use symbol::{
    ARTIFACT_SYMBOL_ENCODING_VERSION, ArtifactFunctionSymbol, NativeFunctionIdentity,
    NativeFunctionRole,
};
pub use target::{
    CpuProfile, Endianness, ObjectFormat, SupportedTarget, TargetSpec, UnsupportedTarget,
};
pub use text_artifact::{
    TEXT_ARTIFACT_UNAVAILABLE_COSTS, TextArtifactCacheDisposition, TextArtifactDefinition,
    TextArtifactDefinitionOrdinal, TextArtifactDescriptor, TextArtifactDescriptorError,
    TextArtifactDescriptorInput, TextArtifactLedger, TextArtifactMapKind, TextArtifactMapLedger,
    TextArtifactMapProtection, TextArtifactMaterial, TextArtifactPipelineDisposition,
    TextArtifactPlatformUnwindDisposition, TextArtifactRelocation, TextArtifactRelocationOrdinal,
    TextArtifactSection, TextArtifactSectionOrdinal, TextArtifactSourceMapDisposition,
    TextArtifactUnavailableCost,
};
pub use vm_text_plan::{
    PartialRuntimeIdentity, VmNativeTextArtifactLimits, VmNativeTextBudgetDimension,
    VmNativeTextCapacityLimits, VmNativeTextLimitError, VmNativeTextLimits,
    VmNativeTextMemoryLimits, VmNativeTextPlan, VmNativeTextPlanError, VmNativeTextPlanExpectation,
    VmNativeTextPlanInput, VmNativeTextPrebuildDeclaration, VmNativeTextReservation,
    VmNativeTextReservationError, VmNativeTextRetainedActual,
};
