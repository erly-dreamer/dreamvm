//! Lower validated BEAM regions into pointer-free native objects.
//!
//! [`emit_static_module_artifact`] produces a closed object and manifest;
//! [`project_static_module_aot`] reports admission and object shape. Lowering
//! preserves canonical interpreter semantics and reduction costs, while
//! unsupported regions return typed admission errors.
//!
//! The VM-local service builds the selected execution-word integer artifact
//! and retains its reconstruction packet. Exact code-server generation bindings
//! share that artifact without retaining idle callable activations. Runtime
//! invocation uses the direct default `execution-word-jit` feature and its
//! original scheduler execution loan. Disable default features to retain
//! interpreter execution without the generated tier.
//! The default selects bounded ABI 2.2 integer execution, including one
//! qualified closed user-module child. Broader native lifecycle, general
//! same-pid reconstruction and workload recovery remain separate obligations.
//! Retired integer ABI 2.0 artifacts are rejected. Other historical encodings
//! remain unchanged; the `LegacyOwningAbi12` tag remains
//! recognizable for artifact inspection and typed stale-product rejection.
//!
//! Portable compound operands remain module-image coordinates. Object bytes
//! contain material and helper identities rather than process-owned addresses.
//! The private text loader and seal evidence do not expose publication or
//! invocation capability.

// Object inspection without either execution feature forbids unsafe code.
#![cfg_attr(
    not(any(feature = "unsafe-jit", feature = "execution-word-jit")),
    forbid(unsafe_code)
)]

mod artifact_material;
#[cfg(feature = "code-lifetime-tournament")]
mod code_lifetime_tournament;
#[cfg(feature = "test-observability")]
mod code_observation;
mod compiler;
// Execution-word lowering seals reconstruction facts before object emission.
// Runtime invocation joins the original statepoint and execution-lease owners.
mod context;
#[allow(dead_code)]
mod execution_word_lowering;
mod legacy_layout;
#[allow(dead_code)]
mod native_code_service;
// The selected service owns sealed text and its original reconstruction packet.
// Scheduled invocation still requires the runtime execution loan.
#[allow(dead_code)]
mod safe_artifact_loader;
// Preserve the existing crate-private planning path while the shared schema
// and verifier live in their backend-neutral crate. No production compiler
// consumer invokes this alias yet.
#[allow(dead_code, unused_imports)]
pub(crate) use dreamvm_native_statepoint as statepoint;
mod static_catalog;
// Private data-only evidence for selecting later VM-local text-store budgets.
// This module owns no map, store, binding, publication, or invocation route.
#[allow(dead_code)]
mod text_artifact_observation;

#[cfg(feature = "nested-native-callers-consumer")]
#[doc(hidden)]
pub use native_code_service::nested_native_callers_benchmark;
#[cfg(feature = "execution-word-jit")]
#[doc(hidden)]
pub use native_code_service::selected_native_code_service_factory;
#[doc(hidden)]
pub use native_code_service::{
    execution_word_jit_is_compiled, native_code_service_factory,
    runtime_native_code_service_factory,
};

/// Pointer-free access to the real text-artifact budget diagnostic.
///
/// This module is intentionally available only through the non-default
/// `native-text-corpus` feature. It exposes values, not artifact owners,
/// addresses, maps, bindings, publication tokens, or invocation capability.
#[cfg(feature = "native-text-corpus")]
#[doc(hidden)]
pub mod native_text_corpus_diagnostic {
    #![allow(missing_docs)]

    pub use crate::text_artifact_observation::{
        NativeTextCorpusBuildIdentity, NativeTextCorpusBuildIdentityUnavailableReason,
        NativeTextCorpusBuildObservation, NativeTextCorpusExactBuildIdentity,
        NativeTextCorpusFeatureBasis, NativeTextCorpusHostSupport, NativeTextCorpusMeasuredU64,
        NativeTextCorpusProviderObservation, NativeTextCorpusRustcIdentity,
        TextArtifactAccountingObservation, TextArtifactBudgetActuals,
        TextArtifactBudgetDeclarations, TextArtifactBudgetDeclaredBytes, TextArtifactBudgetFailure,
        TextArtifactBudgetFailureStage, TextArtifactBudgetFailureWitness,
        TextArtifactBudgetObservation, TextArtifactBudgetSlack, TextArtifactBudgetTerminal,
        TextArtifactFailureMapExtent, TextArtifactMapBudgetObservation,
        TextArtifactMetadataBudgetObservation, TextArtifactObjectReservationObservation,
        TextArtifactObjectReservationTerminal, TextArtifactP1FailureWitness,
        TextArtifactP2FailureWitness,
    };
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::DreamModule;
    use dreamvm_native_code::{PersistentArtifactKey, RuntimeIdentity};

    /// Return the exact compiler/provider tuple and typed host measurement facts.
    #[must_use]
    pub fn observe_native_text_corpus_provider(
        runtime: RuntimeIdentity,
    ) -> NativeTextCorpusProviderObservation {
        let provider = crate::compiler::current_static_artifact_provider(runtime);
        let (host_support, target_page_size) = host_measurement_facts();
        NativeTextCorpusProviderObservation {
            dimensions: provider.dimensions().clone(),
            abi_requirements: provider.requirements(),
            build: NativeTextCorpusBuildObservation {
                jit_crate_version: env!("CARGO_PKG_VERSION").to_owned(),
                cranelift_version: cranelift_object::VERSION.to_owned(),
                identity: crate::text_artifact_observation::native_text_corpus_build_identity(
                    crate::text_artifact_observation::NativeTextCorpusBuildFacts {
                        source_revision: option_env!("DREAMVM_NATIVE_TEXT_SOURCE_REVISION"),
                        source_dirty: option_env!("DREAMVM_NATIVE_TEXT_SOURCE_DIRTY"),
                        rustc_release: option_env!("DREAMVM_NATIVE_TEXT_RUSTC_RELEASE"),
                        rustc_commit_hash: option_env!("DREAMVM_NATIVE_TEXT_RUSTC_COMMIT_HASH"),
                        rustc_host_triple: option_env!("DREAMVM_NATIVE_TEXT_RUSTC_HOST"),
                        build_profile: option_env!("DREAMVM_NATIVE_TEXT_BUILD_PROFILE"),
                        target_triple: option_env!("DREAMVM_NATIVE_TEXT_TARGET_TRIPLE"),
                        relevant_features: NativeTextCorpusFeatureBasis {
                            unsafe_jit: cfg!(feature = "unsafe-jit"),
                            execution_word_jit: crate::execution_word_jit_is_compiled(),
                            unsafe_arena: false,
                            term_heap_kernel_migration: true,
                            native_text_corpus: cfg!(feature = "native-text-corpus"),
                            test_observability: cfg!(feature = "test-observability"),
                            register_storage_tournament: false,
                            code_lifetime_tournament: cfg!(feature = "code-lifetime-tournament"),
                            code_lifetime_tournament_loom: cfg!(
                                feature = "code-lifetime-tournament-loom"
                            ),
                        },
                    },
                ),
            },
            host_support,
            target_page_size,
        }
    }

    fn host_measurement_facts() -> (NativeTextCorpusHostSupport, NativeTextCorpusMeasuredU64) {
        #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
        {
            let page_size = page_size::get();
            if page_size == 0 || !page_size.is_power_of_two() {
                let reason = format!("host page size `{page_size}` is not a nonzero power of two");
                return (
                    NativeTextCorpusHostSupport::Unavailable {
                        reason: reason.clone(),
                    },
                    NativeTextCorpusMeasuredU64::Unavailable { reason },
                );
            }
            let page_size = match u64::try_from(page_size) {
                Ok(page_size) => page_size,
                Err(_) => {
                    let reason = "host page size does not fit u64".to_owned();
                    return (
                        NativeTextCorpusHostSupport::Unavailable {
                            reason: reason.clone(),
                        },
                        NativeTextCorpusMeasuredU64::Unavailable { reason },
                    );
                }
            };
            (
                NativeTextCorpusHostSupport::Supported,
                NativeTextCorpusMeasuredU64::Exact(page_size),
            )
        }
        #[cfg(not(all(target_arch = "x86_64", target_os = "linux", not(miri))))]
        {
            let reason = format!(
                "safe artifact loader is unavailable for architecture {}, operating system {}{}",
                std::env::consts::ARCH,
                std::env::consts::OS,
                if cfg!(miri) { ", under miri" } else { "" }
            );
            (
                NativeTextCorpusHostSupport::Unavailable {
                    reason: reason.clone(),
                },
                NativeTextCorpusMeasuredU64::Unavailable { reason },
            )
        }
    }

    /// Traverse the real text-artifact diagnostic path and return values only.
    #[must_use]
    pub fn observe_text_artifact_budget(
        module: &DreamModule,
        key: &PersistentArtifactKey,
        bif_table: &BifTable,
        max_object_bytes: Option<usize>,
    ) -> TextArtifactBudgetObservation {
        crate::compiler::observe_text_artifact_budget(module, key, bif_table, max_object_bytes)
    }
}

pub use artifact_material::{
    DecodedArtifactMaterial, DecodedArtifactModuleValue, DecodedArtifactOperand,
    StaticArtifactMaterialDecodeError, decode_static_artifact_material,
};
#[cfg(feature = "code-lifetime-tournament")]
pub use code_lifetime_tournament::{
    ActiveFrameLease, AdmissionFailure, BindingAdmissionGate, BindingCounters, BindingExitKind,
    BindingId, BindingMemory, BindingMemorySnapshot, BindingPublicationError,
    BindingPublicationToken, BindingQuiescence, BindingState, BindingTableId, BindingTableSnapshot,
    BuildFinishError, BuildJoin, BuildPermit, BuildRejectReason, BuildRequest, BuildResolution,
    CURRENT_JIT_COMPILER_ARENA_VIRTUAL_RESERVE_BYTES, CanonicalDefinitionClosure, CodeBindingTable,
    CodeLifetimeMemoryUnavailable, CodeLifetimeProductionBlocker, CodeLifetimeTournamentPacket,
    Compact16ActiveLease, Compact16BindingRef, Compact16CodeBindingTable,
    Compact16ExactGenerationLease, Compact16ExitLease, Compact16PublicationToken,
    Compact16StatepointLease, Compact16SuspendedLease, Compact16TokenPolicy, CompactActiveLease,
    CompactAuthorityAccountedRetainedStateBounds, CompactAuthorityAccountedRetainedStateCandidate,
    CompactAuthorityAccountedRetainedStateCandidatePacket,
    CompactAuthorityAccountedRetainedStateCounts, CompactAuthorityAccountedRetainedStateError,
    CompactAuthorityAccountedRetainedStateExcluded,
    CompactAuthorityAccountedRetainedStateHolderBytes, CompactAuthorityAccountedRetainedStatePhase,
    CompactAuthorityAccountedRetainedStatePhaseEvidence,
    CompactAuthorityAccountedRetainedStatePopulation, CompactAuthorityAccountedRetainedStateRow,
    CompactAuthorityAccountedRetainedStateSharedBytes,
    CompactAuthorityAccountedRetainedStateTournamentPacket,
    CompactAuthorityAccountedRetainedStateTrace, CompactAuthorityMemoryLayout,
    CompactAuthorityMemorySnapshot, CompactAuthorityMemoryUnavailable, CompactBindingRef,
    CompactCodeBindingTable, CompactExactGenerationLease, CompactExitLease, CompactHolderLedger,
    CompactPublicationToken, CompactRetainedAuthorityMemorySnapshot, CompactRouteEpochState,
    CompactSharedMemorySnapshot, CompactStateLedger, CompactStatepointLease, CompactSuspendedLease,
    CompactTableLimits, CompactTableSnapshot, CompactTokenError, CompactTokenPolicy,
    DirectTextDependency, ExactGenerationLease, ExitRecordLease, Heap8ActiveLease, Heap8BindingRef,
    Heap8CodeBindingTable, Heap8ExactGenerationLease, Heap8ExitLease, Heap8PublicationToken,
    Heap8StatepointLease, Heap8SuspendedLease, Heap8TokenPolicy,
    MAX_COMPACT_AUTHORITY_ACCOUNTED_RETAINED_STATE_POPULATIONS, ModuleGeneration, ModuleId,
    NativeTextMemory, PublicationOutcome, STOPPED_TOKEN_DENSITY_PROCESS_COUNTS,
    ShareableTextIdentity, ShareableTextIdentityError, SoftPurgeOutcome, StableRuntimeTrampoline,
    StatepointLease, StoppedTokenDensityProjection, SuspendedBindingLease, TextArtifactId,
    TextArtifactRef, TextArtifactStore, TextBacking, TextStoreConfigError, TextStoreCounters,
    TextStoreId, TextStoreLifecycle, TextStoreLimits, TextStoreSnapshot, VmDomainId, VmLifecycle,
    Wide24ActiveLease, Wide24BindingRef, Wide24CodeBindingTable, Wide24ExactGenerationLease,
    Wide24ExitLease, Wide24PublicationToken, Wide24StatepointLease, Wide24SuspendedLease,
    Wide24TokenPolicy, capture_code_lifetime_tournament,
    capture_compact_authority_accounted_retained_state_tournament,
};
#[cfg(feature = "test-observability")]
pub use code_observation::{
    JitCompileSourceIdentity, JitCompileSourceSnapshot, JitCurrentNativeDefinitionSnapshot,
    JitCurrentNativeLayouts, JitCurrentNativeObservationError, JitCurrentNativeObservationPacket,
    JitCurrentNativeUnavailable, JitNativeFrameField, JitNativeFrameFieldStores,
    JitNativeGuardSite, JitNativeHelperCallsite, JitNativePublicationKind,
    JitNativePublicationSite, JitNativeReturnSite, JitNativeReturnStatus,
    JitNativeSemanticExitSite,
};
pub use compiler::{
    JitError, NativeDiagnosticBatch, StaticArtifactEmissionError, StaticDefinitionProjection,
    StaticEntryRejection, StaticModuleAotProjection, StaticModuleArtifact,
    StaticSourceEntryAdmission, StaticSourceEntryProjection, emit_static_module_artifact,
    emit_static_module_artifact_with_diagnostics, project_static_module_aot, static_artifact_key,
};

pub use static_catalog::{StaticBifInventoryError, static_bif_abi_fingerprint};
