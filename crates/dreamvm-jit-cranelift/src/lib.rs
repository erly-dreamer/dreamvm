//! Compile hot BEAM instruction sequences to native code with Cranelift.
//!
//! This crate is an optional execution tier behind the interpreter. It lowers
//! supported `dreamvm_ir::DreamModule` regions to machine code and runs them
//! natively; unsupported instructions, guard misses, tracing, and recoverable
//! compiler failures all return to the interpreter, which stays the canonical
//! semantic path.
//!
//! ## Quick start
//!
//! Applications do not call this crate directly. The VM registers a leaf-JIT
//! hook at startup, and the interpreter reaches compiled regions as hot
//! functions warm up. Enable native execution with the `unsafe-jit` feature:
//!
//! ```ignore
//! // Built once per scheduler thread; the interpreter drives it as functions
//! // cross the hotness threshold.
//! let hook = dreamvm_jit_cranelift::leaf_jit_factory();
//! dreamvm_interp::register_leaf_jit_factory(move || hook);
//! ```
//!
//! In the default term profile, standalone compile-and-run tests can use
//! `run_or_interpret` to drive one function through the cache and fall back to
//! the interpreter on any failure. The selected term heap profile omits this
//! schedulerless owning-term route while retaining lowering and artifact
//! inspection.
//!
//! ## How the JIT relates to the interpreter
//!
//! BEAM semantics live in the interpreter (`dreamvm-interp`) and the BIF
//! crates. The JIT does not redefine them: generated code delegates term
//! operations and BIF dispatch to the same Rust implementations through thin
//! shims. A generated function borrows the process's register banks, call-
//! scoped services, and reduction budget through an ABI-headed `JitFrame`,
//! while a separate immutable code context binds the exact module generation.
//! Portable compound operands remain module-image coordinates during offline
//! planning and artifact emission. Before any native binding is published,
//! the JIT resolves them through that exact activated module. It never stores
//! an owning term or module owner in portable artifact bytes.
//!
//! Compilation is a whole-region decision. A candidate is admitted only when
//! every instruction in the region can preserve the required semantics; the
//! cache then remembers the outcome, so a region that cannot compile is never
//! retried on every call. The compiler combines a general dynamically typed
//! path with selective fixnum and type-lattice fast paths.
//!
//! Native execution shares the interpreter's reduction budget. Acyclic regions
//! and self-tail loops charge the standard cost along the path actually taken;
//! recursive groups use a conservative bounded-burst estimate and stay
//! preemptible. A pure region may restore its saved arguments and replay in the
//! interpreter after a guard miss, while process-aware regions return an exact
//! resume record so an already-observable effect is never repeated.
//!
//! ## Main entry points
//!
//! - In the default term profile, `run_or_interpret` compiles (if needed) and
//!   runs one function, falling back to the interpreter on any failure.
// `leaf_jit_factory` is re-exported only under `unsafe-jit`. Linking it
// unconditionally makes `cargo doc` on the default feature set emit
// "unresolved link to `leaf_jit_factory`", so the bullet carries the link in
// the build where the item exists and plain code text in the one where it
// does not.
#![cfg_attr(
    feature = "unsafe-jit",
    doc = "- [`leaf_jit_factory`] builds the per-thread hook the interpreter drives\n  (requires the `unsafe-jit` feature)."
)]
#![cfg_attr(
    not(feature = "unsafe-jit"),
    doc = "- `leaf_jit_factory` builds the per-thread hook the interpreter drives\n  (requires the `unsafe-jit` feature)."
)]
#![cfg_attr(
    feature = "test-observability",
    doc = "- [`NativeLiveCodeRecorder`] inventories exact finalized definitions\n  from observed live diagnostic compiles.\n- [`JitCodeObservation`] reports exact current compilation, text, binding,\n  cache, and duplicate-source work."
)]
#![cfg_attr(
    not(feature = "test-observability"),
    doc = "- `NativeLiveCodeRecorder` inventories exact finalized definitions\n  from observed live diagnostic compiles (requires `test-observability`).\n- `JitCodeObservation` reports exact current compilation, text, binding,\n  cache, and duplicate-source work (requires `test-observability`)."
)]
//! - [`JitCompiler`] lowers IR regions to Cranelift IR and native code.
//! - [`JitCache`] maps exact module generations to compiled or
//!   interpreter-only outcomes.
//! - [`DispatchTable`] resolves cross-module calls through versioned slots.
//! - [`emit_static_module_artifact`] produces the exact object and manifest
//!   pair consumed by generated-project assembly.
//! - [`project_static_module_aot`] exposes value-only admission and generated
//!   object shape for maintainer analysis without publication capability.
//! - [`NativeDiagnosticBatch`] and the observed compiler/artifact entry points
//!   collect one exact opt-in native diagnostic without changing normal
//!   compilation.
//! - [`decode_static_artifact_material`] validates and reconstructs typed
//!   runtime materials from retained object data.
//!
//! ## Related crates
//!
//! `dreamvm-interp` is the canonical executor and the fallback for anything
//! the JIT cannot handle. `dreamvm-ir` supplies the module IR that gets
//! compiled. `dreamvm-native-code` owns the shared native ABI this crate
//! targets. Application authors normally reach the JIT through the
//! `dreamvm-native` facade rather than depending on this crate directly.
//!
//! ## Runtime stance and safety
//!
//! Without `unsafe-jit`, the default term profile forbids unsafe code and
//! `run_or_interpret` stays an interpreter path. The selected term heap profile
//! removes that schedulerless owning-term entry while preserving safe lowering
//! and artifact inspection. The `unsafe-jit` feature enables raw register
//! access and transfer of control to generated machine code. Generated code
//! trusts validated IR and runtime-owned frame invariants; it is not a
//! hostile-code sandbox.

// Per ADR 0009 section 4: forbid unsafe_code in the default build.
// The `unsafe-jit` feature enables the unsafe shim implementations in
// `shims::shims_impl`. Allowing it there keeps the unsafe blast-radius minimal.
#![cfg_attr(not(feature = "unsafe-jit"), forbid(unsafe_code))]

mod artifact_material;
#[cfg(feature = "code-lifetime-tournament")]
mod code_lifetime_tournament;
#[cfg(feature = "test-observability")]
mod code_observation;
mod compiler;
mod context;
mod dispatch;
mod frame;
#[allow(dead_code)]
mod native_code_service;
#[cfg(feature = "register-storage-tournament")]
mod register_storage_tournament;
// ADR 0044 P1 and its first owner-local accounting precursor remain an
// inactive ownership seam. No runtime route can reach it until the later
// artifact seal, VM-local store, and binding packets exist.
#[allow(dead_code)]
mod safe_artifact_loader;
mod shims;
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

#[doc(hidden)]
pub use native_code_service::native_code_service_factory;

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
                            unsafe_arena: cfg!(feature = "unsafe-arena"),
                            term_heap_kernel_migration: cfg!(
                                feature = "term-heap-kernel-migration"
                            ),
                            native_text_corpus: cfg!(feature = "native-text-corpus"),
                            test_observability: cfg!(feature = "test-observability"),
                            register_storage_tournament: cfg!(
                                feature = "register-storage-tournament"
                            ),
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
    JitCodeObservation, JitCodeObservationError, JitCodeObservationSnapshot,
    JitCompileSourceIdentity, JitCompileSourceSnapshot, JitCurrentNativeDefinitionSnapshot,
    JitCurrentNativeLayouts, JitCurrentNativeObservationError, JitCurrentNativeObservationPacket,
    JitCurrentNativeUnavailable, JitNativeFrameField, JitNativeFrameFieldStores,
    JitNativeGuardSite, JitNativeHelperCallsite, JitNativePublicationKind,
    JitNativePublicationSite, JitNativeReturnSite, JitNativeReturnStatus,
    JitNativeSemanticExitSite,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use compiler::run_or_interpret;
pub use compiler::{
    CompiledFunction, ExtTargetView, ExtView, JitCache, JitCompiler, JitError,
    NativeDiagnosticBatch, StaticArtifactEmissionError, StaticDefinitionProjection,
    StaticEntryRejection, StaticModuleAotProjection, StaticModuleArtifact,
    StaticSourceEntryAdmission, StaticSourceEntryProjection, emit_static_module_artifact,
    emit_static_module_artifact_with_diagnostics, ext_caller_lowerings, jit_cache_insertions,
    lattice_activations, project_static_module_aot, recursive_scc_lowerings, static_artifact_key,
    static_bif_callext_lowerings, static_entry_native_attempts, static_entry_native_completions,
    static_entry_native_resumes,
};
#[cfg(feature = "unsafe-jit")]
pub use compiler::{CraneliftLeafJit, execute_jit, leaf_jit_factory};
#[cfg(feature = "test-observability")]
pub use compiler::{
    NativeLiveCodeCaptureClock, NativeLiveCodeCaptureError, NativeLiveCodeRecorder,
    dynamic_entry_native_completions,
};
pub use dispatch::{DispatchSlot, DispatchTable, dispatch_trampoline_hits};
#[cfg(feature = "register-storage-tournament")]
pub use register_storage_tournament::{
    CurrentRegisterStorageControl, DENSITY_PROCESS_COUNTS, DIRTY_CACHE_X_WORDS,
    FULL_SCHEDULER_X_WORDS, PROCESS_INLINE_X_WORDS, REGISTER_WORD_BYTES, RegisterBoundaryKind,
    RegisterBoundaryReplayPhase, RegisterBoundaryReplaySite, RegisterBoundaryWork,
    RegisterDensityPopulation, RegisterDensityRelationship, RegisterRootRewriteCapability,
    RegisterSemanticEffectSite, RegisterStatepointMask, RegisterStorageCandidate,
    RegisterStorageCandidatePacket, RegisterStorageDensity, RegisterStorageMemory,
    RegisterStorageTournamentError, RegisterStorageTournamentPacket, RegisterStorageUnavailable,
    RegisterStorageVerdict, RegisterStorageWork, TOURNAMENT_SCHEDULERS_PER_VM,
    run_register_storage_tournament,
};
pub use static_catalog::{
    StaticBifInventoryError, StaticCatalogInstallError, StaticEntryFallback,
    StaticMaterialFallback, install_linked_static_artifacts, static_bif_abi_fingerprint,
};
