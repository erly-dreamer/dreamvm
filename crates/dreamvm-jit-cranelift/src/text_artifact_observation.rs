//! Private data-only observations for future VM text-artifact budgets.
//!
//! These values deliberately carry no map, artifact owner, VM identity,
//! address, binding, publication token, or invocation capability. They join
//! the exact prepared-build declarations to the private P1/P2 loader ledger
//! and owner-local terminal accounting, then leave the artifact dropped.

#![cfg_attr(feature = "native-text-corpus", allow(missing_docs))]

use dreamvm_native_code::{
    ArtifactAbiRequirements, ArtifactDimensions, ArtifactKeyDigest,
    TEXT_ARTIFACT_UNAVAILABLE_COSTS, TextArtifactCacheDisposition, TextArtifactMapProtection,
    TextArtifactPipelineDisposition, TextArtifactPlatformUnwindDisposition,
    TextArtifactSourceMapDisposition, TextArtifactUnavailableCost,
};

/// Build identity recorded beside a native-text corpus measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeTextCorpusBuildObservation {
    pub jit_crate_version: String,
    pub cranelift_version: String,
    pub identity: NativeTextCorpusBuildIdentity,
}

/// Complete path-free basis which identifies the measured compiler build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeTextCorpusBuildIdentity {
    Exact(NativeTextCorpusExactBuildIdentity),
    Unavailable {
        reason: NativeTextCorpusBuildIdentityUnavailableReason,
    },
}

/// One exact source, compiler, target, profile, and feature basis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeTextCorpusExactBuildIdentity {
    pub source_revision: String,
    pub source_dirty: bool,
    pub rustc: NativeTextCorpusRustcIdentity,
    pub build_profile: String,
    pub target_triple: String,
    pub relevant_features: NativeTextCorpusFeatureBasis,
}

/// Path-free identifying fields from the Rust compiler which built the JIT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeTextCorpusRustcIdentity {
    pub release: String,
    pub commit_hash: String,
    pub host_triple: String,
}

/// Complete crate-local feature basis which can affect corpus production.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeTextCorpusFeatureBasis {
    pub unsafe_jit: bool,
    pub execution_word_jit: bool,
    pub unsafe_arena: bool,
    pub term_heap_kernel_migration: bool,
    pub native_text_corpus: bool,
    pub test_observability: bool,
    pub register_storage_tournament: bool,
    pub code_lifetime_tournament: bool,
    pub code_lifetime_tournament_loom: bool,
}

/// Stable reason that a required identifying build fact is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeTextCorpusBuildIdentityUnavailableReason {
    MissingSourceRevision,
    InvalidSourceRevision,
    MissingSourceDirtyState,
    InvalidSourceDirtyState,
    MissingRustcIdentity,
    InvalidRustcIdentity,
    MissingBuildProfile,
    InvalidBuildProfile,
    MissingTargetTriple,
    InvalidTargetTriple,
}

pub(crate) struct NativeTextCorpusBuildFacts<'a> {
    pub(crate) source_revision: Option<&'a str>,
    pub(crate) source_dirty: Option<&'a str>,
    pub(crate) rustc_release: Option<&'a str>,
    pub(crate) rustc_commit_hash: Option<&'a str>,
    pub(crate) rustc_host_triple: Option<&'a str>,
    pub(crate) build_profile: Option<&'a str>,
    pub(crate) target_triple: Option<&'a str>,
    pub(crate) relevant_features: NativeTextCorpusFeatureBasis,
}

pub(crate) fn native_text_corpus_build_identity(
    facts: NativeTextCorpusBuildFacts<'_>,
) -> NativeTextCorpusBuildIdentity {
    use NativeTextCorpusBuildIdentityUnavailableReason as Unavailable;

    let NativeTextCorpusBuildFacts {
        source_revision,
        source_dirty,
        rustc_release,
        rustc_commit_hash,
        rustc_host_triple,
        build_profile,
        target_triple,
        relevant_features,
    } = facts;

    let unavailable = |reason| NativeTextCorpusBuildIdentity::Unavailable { reason };
    let Some(source_revision) = source_revision else {
        return unavailable(Unavailable::MissingSourceRevision);
    };
    let Some(source_revision) = normalized_revision(source_revision) else {
        return unavailable(Unavailable::InvalidSourceRevision);
    };
    let source_dirty = match source_dirty {
        Some("clean") => false,
        Some("dirty") => true,
        Some(_) => return unavailable(Unavailable::InvalidSourceDirtyState),
        None => return unavailable(Unavailable::MissingSourceDirtyState),
    };
    let (Some(rustc_release), Some(rustc_commit_hash), Some(rustc_host_triple)) =
        (rustc_release, rustc_commit_hash, rustc_host_triple)
    else {
        return unavailable(Unavailable::MissingRustcIdentity);
    };
    let (Some(rustc_release), Some(rustc_commit_hash), Some(rustc_host_triple)) = (
        normalized_build_token(rustc_release),
        normalized_revision(rustc_commit_hash),
        normalized_build_token(rustc_host_triple),
    ) else {
        return unavailable(Unavailable::InvalidRustcIdentity);
    };
    let Some(build_profile) = build_profile else {
        return unavailable(Unavailable::MissingBuildProfile);
    };
    let Some(build_profile) = normalized_build_token(build_profile) else {
        return unavailable(Unavailable::InvalidBuildProfile);
    };
    let Some(target_triple) = target_triple else {
        return unavailable(Unavailable::MissingTargetTriple);
    };
    let Some(target_triple) = normalized_build_token(target_triple) else {
        return unavailable(Unavailable::InvalidTargetTriple);
    };
    NativeTextCorpusBuildIdentity::Exact(NativeTextCorpusExactBuildIdentity {
        source_revision,
        source_dirty,
        rustc: NativeTextCorpusRustcIdentity {
            release: rustc_release,
            commit_hash: rustc_commit_hash,
            host_triple: rustc_host_triple,
        },
        build_profile,
        target_triple,
        relevant_features,
    })
}

fn normalized_revision(value: &str) -> Option<String> {
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

fn normalized_build_token(value: &str) -> Option<String> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
    {
        return None;
    }
    Some(value.to_owned())
}

/// Whether the concrete safe loader is available on this measurement host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeTextCorpusHostSupport {
    Supported,
    Unavailable { reason: String },
}

/// A physical host fact which may be unavailable before a loader runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeTextCorpusMeasuredU64 {
    Exact(u64),
    Unavailable { reason: String },
}

/// Exact provider and host facts used to interpret a corpus measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeTextCorpusProviderObservation {
    pub dimensions: ArtifactDimensions,
    pub abi_requirements: ArtifactAbiRequirements,
    pub build: NativeTextCorpusBuildObservation,
    pub host_support: NativeTextCorpusHostSupport,
    pub target_page_size: NativeTextCorpusMeasuredU64,
}

/// Whether a byte extent is truthfully known before object construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactBudgetDeclaredBytes {
    /// Exact checked byte extent.
    Exact(u64),
    /// The extent depends on object emission or inspection and has no selected
    /// conservative admission envelope yet.
    UnavailableBeforeObjectInspection,
}

/// Exact prepared-build counts and truthful pre-build byte declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactBudgetDeclarations {
    pub artifact_count: u64,
    pub source_entry_count: u64,
    pub admitted_source_entry_count: u64,
    pub definition_count: u64,
    pub rejected_entry_count: u64,
    pub local_binding_count: u64,
    pub recipe_count: u64,
    pub recipe_member_count: u64,
    pub canonical_key_bytes: TextArtifactBudgetDeclaredBytes,
    pub identity_heap_payload_bytes: TextArtifactBudgetDeclaredBytes,
    pub object_bytes: TextArtifactBudgetDeclaredBytes,
    pub text_mapped_bytes: TextArtifactBudgetDeclaredBytes,
    pub material_mapped_bytes: TextArtifactBudgetDeclaredBytes,
    pub sealed_metadata_bytes: TextArtifactBudgetDeclaredBytes,
    pub retained_requested_bytes: TextArtifactBudgetDeclaredBytes,
    pub transient_build_bytes: TextArtifactBudgetDeclaredBytes,
}

/// Outcome of the diagnostic output buffer's one exact reservation callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactObjectReservationTerminal {
    /// The exact size passed the optional diagnostic bound and allocation.
    Accepted,
    /// The exact size exceeded the diagnostic-only bound before allocation.
    RejectedByLimit,
    /// Allocation failed after the exact size was known and accepted.
    AllocationFailed,
    /// The dependency violated its documented one-reservation protocol.
    ProtocolViolation,
}

/// Pointer-free evidence from the diagnostic output-buffer protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactObjectReservationObservation {
    /// Exact serialized size once the writer supplied its reservation.
    ///
    /// Protocol failures before that callback retain `None` rather than
    /// inventing an extent.
    pub exact_serialized_bytes: Option<u64>,
    pub diagnostic_limit_bytes: Option<u64>,
    pub allocation_attempted_before_exact_size: bool,
    pub allocation_attempted_after_exact_size: bool,
    pub terminal: TextArtifactObjectReservationTerminal,
}

/// Exact requested and mapped extents for one sealed physical map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactMapBudgetObservation {
    pub content_bytes: u64,
    pub logical_bytes: u64,
    pub mapped_bytes: u64,
    pub internal_padding_bytes: u64,
    pub tail_padding_bytes: u64,
    pub section_count: u32,
    pub protection: TextArtifactMapProtection,
}

/// Exact pointer-free extent for one map that P1 physically created.
///
/// P1 failures may occur before final protections exist, so this witness
/// deliberately records only the layout that was used to create the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactFailureMapExtent {
    pub content_bytes: u64,
    pub logical_bytes: u64,
    pub mapped_bytes: u64,
    pub internal_padding_bytes: u64,
    pub tail_padding_bytes: u64,
    pub section_count: u64,
}

/// Exact physical work completed before a P1 loader rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactP1FailureWitness {
    pub object_bytes: u64,
    pub text: Option<TextArtifactFailureMapExtent>,
    pub material: Option<TextArtifactFailureMapExtent>,
    pub applied_relocation_count: u64,
}

/// Exact unpublished-draft inventory consumed by a failing P2 seal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactP2FailureWitness {
    pub object_bytes: u64,
    pub text: TextArtifactFailureMapExtent,
    pub material: Option<TextArtifactFailureMapExtent>,
    pub planned_relocation_count: u64,
}

/// Typed physical witness for a rejection inside the real loader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactBudgetFailureWitness {
    P1Load(TextArtifactP1FailureWitness),
    P2Seal(TextArtifactP2FailureWitness),
}

/// Exact retained heap categories owned by the sealed artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactMetadataBudgetObservation {
    pub canonical_descriptor_bytes: u64,
    pub canonical_key_bytes: u64,
    pub section_inventory_bytes: u64,
    pub definition_inventory_bytes: u64,
    pub material_inventory_bytes: u64,
    pub relocation_inventory_bytes: u64,
    pub schema_owner_bytes: u64,
    pub concrete_owner_bytes: u64,
    pub retained_schema_bytes: u64,
    pub retained_heap_bytes: u64,
    pub source_map_bytes: u64,
    pub platform_unwind_bytes: u64,
}

/// Exact P1/P2 artifact dimensions after seal and before final drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactBudgetActuals {
    pub object_bytes: u64,
    pub definition_count: u64,
    pub material_count: u64,
    pub relocation_count: u64,
    pub text: TextArtifactMapBudgetObservation,
    pub material: Option<TextArtifactMapBudgetObservation>,
    pub logical_bytes: u64,
    pub mapped_bytes: u64,
    pub padding_bytes: u64,
    pub metadata: TextArtifactMetadataBudgetObservation,
    pub retained_requested_bytes: u64,
    pub material_payload_bytes: u64,
    pub relocation_field_bytes: u64,
    pub p1_build_scratch_peak_bytes: u64,
    pub p2_seal_scratch_peak_bytes: u64,
    pub transient_peak_bytes: u64,
    pub target_page_size: u64,
    pub section_count: u64,
    pub maximum_requested_alignment: Option<u64>,
    pub maximum_verified_alignment: Option<u64>,
    pub section_alignments_verified: bool,
    pub seal_completed: bool,
    pub cache: TextArtifactCacheDisposition,
    pub pipeline: TextArtifactPipelineDisposition,
    pub source_map: TextArtifactSourceMapDisposition,
    pub platform_unwind: TextArtifactPlatformUnwindDisposition,
    pub unavailable_costs: [TextArtifactUnavailableCost; TEXT_ARTIFACT_UNAVAILABLE_COSTS.len()],
}

/// Remaining reservation bytes after joining declarations to actuals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextArtifactBudgetSlack {
    pub object_bytes: TextArtifactBudgetDeclaredBytes,
    pub text_mapped_bytes: TextArtifactBudgetDeclaredBytes,
    pub material_mapped_bytes: TextArtifactBudgetDeclaredBytes,
    pub sealed_metadata_bytes: TextArtifactBudgetDeclaredBytes,
    pub retained_requested_bytes: TextArtifactBudgetDeclaredBytes,
    pub transient_build_bytes: TextArtifactBudgetDeclaredBytes,
}

/// Isolated physical-owner accounting at one observation boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextArtifactAccountingObservation {
    pub load_attempts: u64,
    pub build_failures: u64,
    pub successful_loads: u64,
    pub drafts_constructed: u64,
    pub object_bytes_received: u64,
    pub object_bytes_retired: u64,
    pub scratch_owners_received: u64,
    pub scratch_owners_retired: u64,
    pub maps_created: u64,
    pub mapped_bytes_created: u64,
    pub relocation_writes: u64,
    pub final_owner_drops: u64,
    pub proven_map_drop_completions: u64,
    pub proven_mapped_bytes_retired: u64,
    pub unconfirmed_map_reclaims: u64,
    pub unconfirmed_mapped_bytes: u64,
    pub contained_dependency_unwinds: u64,
    pub saturated: bool,
}

impl TextArtifactAccountingObservation {
    pub fn load_terminals_conserve(self) -> bool {
        !self.saturated
            && self
                .build_failures
                .checked_add(self.successful_loads)
                .is_some_and(|terminals| terminals == self.load_attempts)
    }

    pub fn final_owner_terminals_conserve(self, live_owners: u64) -> bool {
        !self.saturated
            && self
                .final_owner_drops
                .checked_add(live_owners)
                .is_some_and(|terminals| terminals == self.drafts_constructed)
    }

    pub fn object_terminals_conserve(self, live_object_bytes: u64) -> bool {
        !self.saturated
            && self
                .object_bytes_retired
                .checked_add(live_object_bytes)
                .is_some_and(|terminals| terminals == self.object_bytes_received)
    }

    pub fn scratch_terminals_conserve(self, live_scratch_owners: u64) -> bool {
        !self.saturated
            && self
                .scratch_owners_retired
                .checked_add(live_scratch_owners)
                .is_some_and(|terminals| terminals == self.scratch_owners_received)
    }

    pub fn map_terminals_conserve(self, live_maps: u64, live_mapped_bytes: u64) -> bool {
        if self.saturated {
            return false;
        }
        let Some(map_terminals) = self
            .proven_map_drop_completions
            .checked_add(self.unconfirmed_map_reclaims)
            .and_then(|terminals| terminals.checked_add(live_maps))
        else {
            return false;
        };
        let Some(byte_terminals) = self
            .proven_mapped_bytes_retired
            .checked_add(self.unconfirmed_mapped_bytes)
            .and_then(|terminals| terminals.checked_add(live_mapped_bytes))
        else {
            return false;
        };
        self.maps_created == map_terminals
            && self.mapped_bytes_created == byte_terminals
            && self.contained_dependency_unwinds == self.unconfirmed_map_reclaims
    }
}

/// Stable diagnostic phase that produced a typed non-artifact terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtifactBudgetFailureStage {
    KeyValidation,
    Planning,
    ConsumerProjection,
    Preparation,
    ObjectEmission,
    ObjectOutputReservation,
    P1Load,
    P2Seal,
    ObservationJoin,
}

/// Typed diagnostic failure without exposing its private backend error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextArtifactBudgetFailure {
    pub stage: TextArtifactBudgetFailureStage,
    pub detail: String,
}

/// Final state of one-pass budget observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextArtifactBudgetTerminal {
    Completed,
    NoDefinitions { rejected_entry_count: u64 },
    Rejected(TextArtifactBudgetFailure),
}

/// One complete pointer-free diagnostic observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextArtifactBudgetObservation {
    pub artifact: ArtifactKeyDigest,
    pub source_entry_count: u64,
    pub declarations: Option<TextArtifactBudgetDeclarations>,
    pub object_reservation: Option<TextArtifactObjectReservationObservation>,
    pub actuals: Option<TextArtifactBudgetActuals>,
    pub slack: Option<TextArtifactBudgetSlack>,
    pub accounting_while_live: Option<TextArtifactAccountingObservation>,
    pub accounting_after_drop: Option<TextArtifactAccountingObservation>,
    pub failure_witness: Option<TextArtifactBudgetFailureWitness>,
    pub terminal: TextArtifactBudgetTerminal,
}

impl TextArtifactBudgetObservation {
    pub(crate) fn rejected(
        artifact: ArtifactKeyDigest,
        source_entry_count: u64,
        declarations: Option<TextArtifactBudgetDeclarations>,
        object_reservation: Option<TextArtifactObjectReservationObservation>,
        accounting_after_drop: Option<TextArtifactAccountingObservation>,
        stage: TextArtifactBudgetFailureStage,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            artifact,
            source_entry_count,
            declarations,
            object_reservation,
            actuals: None,
            slack: None,
            accounting_while_live: None,
            accounting_after_drop,
            failure_witness: None,
            terminal: TextArtifactBudgetTerminal::Rejected(TextArtifactBudgetFailure {
                stage,
                detail: detail.into(),
            }),
        }
    }
}

/// Private result of traversing the real P1/P2 loader and final-drop seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextArtifactLoaderBudgetObservation {
    pub(crate) actuals: Option<TextArtifactBudgetActuals>,
    pub(crate) accounting_while_live: Option<TextArtifactAccountingObservation>,
    pub(crate) accounting_after_drop: TextArtifactAccountingObservation,
    pub(crate) failure: Option<TextArtifactBudgetFailure>,
    pub(crate) failure_witness: Option<TextArtifactBudgetFailureWitness>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
    const RUSTC_REVISION: &str = "89abcdef0123456789abcdef0123456789abcdef";

    const fn features() -> NativeTextCorpusFeatureBasis {
        NativeTextCorpusFeatureBasis {
            unsafe_jit: false,
            execution_word_jit: false,
            unsafe_arena: false,
            term_heap_kernel_migration: false,
            native_text_corpus: true,
            test_observability: false,
            register_storage_tournament: false,
            code_lifetime_tournament: false,
            code_lifetime_tournament_loom: false,
        }
    }

    fn identity(revision: Option<&str>, dirty: Option<&str>) -> NativeTextCorpusBuildIdentity {
        native_text_corpus_build_identity(NativeTextCorpusBuildFacts {
            source_revision: revision,
            source_dirty: dirty,
            rustc_release: Some("1.90.0"),
            rustc_commit_hash: Some(RUSTC_REVISION),
            rustc_host_triple: Some("x86_64-unknown-linux-gnu"),
            build_profile: Some("debug"),
            target_triple: Some("x86_64-unknown-linux-gnu"),
            relevant_features: features(),
        })
    }

    #[test]
    fn build_identity_distinguishes_clean_dirty_and_normalizes_revision() {
        let clean = identity(Some(&REVISION.to_ascii_uppercase()), Some("clean"));
        let dirty = identity(Some(REVISION), Some("dirty"));
        let NativeTextCorpusBuildIdentity::Exact(clean) = clean else {
            panic!("clean identity must be exact");
        };
        let NativeTextCorpusBuildIdentity::Exact(dirty) = dirty else {
            panic!("dirty identity must be exact");
        };
        assert_eq!(clean.source_revision, REVISION);
        assert!(!clean.source_dirty);
        assert!(dirty.source_dirty);
        assert_ne!(clean, dirty);
    }

    #[test]
    fn build_identity_types_missing_and_malicious_facts() {
        assert_eq!(
            identity(None, Some("clean")),
            NativeTextCorpusBuildIdentity::Unavailable {
                reason: NativeTextCorpusBuildIdentityUnavailableReason::MissingSourceRevision,
            }
        );
        assert_eq!(
            identity(Some("../../source"), Some("clean")),
            NativeTextCorpusBuildIdentity::Unavailable {
                reason: NativeTextCorpusBuildIdentityUnavailableReason::InvalidSourceRevision,
            }
        );
        assert_eq!(
            identity(Some(REVISION), Some("dirty\npath=/tmp/source")),
            NativeTextCorpusBuildIdentity::Unavailable {
                reason: NativeTextCorpusBuildIdentityUnavailableReason::InvalidSourceDirtyState,
            }
        );
        let invalid_target = native_text_corpus_build_identity(NativeTextCorpusBuildFacts {
            source_revision: Some(REVISION),
            source_dirty: Some("clean"),
            rustc_release: Some("1.90.0"),
            rustc_commit_hash: Some(RUSTC_REVISION),
            rustc_host_triple: Some("x86_64-unknown-linux-gnu"),
            build_profile: Some("debug"),
            target_triple: Some("/tmp/target"),
            relevant_features: features(),
        });
        assert_eq!(
            invalid_target,
            NativeTextCorpusBuildIdentity::Unavailable {
                reason: NativeTextCorpusBuildIdentityUnavailableReason::InvalidTargetTriple,
            }
        );
    }
}
