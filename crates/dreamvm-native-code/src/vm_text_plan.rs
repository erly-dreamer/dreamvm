//! Backend-neutral input and deliberately dormant VM native-text planning.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU64, NonZeroUsize};

use crate::{ArtifactDimensionKind, Fingerprint, RuntimeIdentity};

/// Runtime facts available before the VM's BIF table is finalized.
///
/// The composition root supplies the exact runtime bundle and feature set.
/// Capabilities and ABI inventories remain absent until the scheduler has
/// built the table it will actually use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialRuntimeIdentity {
    otp_release: String,
    runtime_profile: String,
    runtime_archives: BTreeMap<String, Fingerprint>,
    features: BTreeSet<String>,
}

impl PartialRuntimeIdentity {
    /// Construct the exact pre-scheduler runtime facts.
    pub fn new(
        otp_release: impl Into<String>,
        runtime_profile: impl Into<String>,
        runtime_archives: BTreeMap<String, Fingerprint>,
        features: BTreeSet<String>,
    ) -> Self {
        Self {
            otp_release: otp_release.into(),
            runtime_profile: runtime_profile.into(),
            runtime_archives,
            features,
        }
    }

    /// Complete the identity with facts produced by actual VM assembly.
    pub fn finalize(
        &self,
        capabilities: BTreeSet<String>,
        helper_abi: Fingerprint,
        bif_abi: Fingerprint,
    ) -> RuntimeIdentity {
        RuntimeIdentity {
            otp_release: self.otp_release.clone(),
            runtime_profile: self.runtime_profile.clone(),
            runtime_archives: self.runtime_archives.clone(),
            features: self.features.clone(),
            capabilities,
            helper_abi,
            bif_abi,
        }
    }
}

/// Nonzero fixed-capacity limits for a future VM-local text owner.
///
/// The field types make a missing or zero limit unrepresentable. The
/// constructor checks relationships between capacities, but performs no
/// aggregate reservation arithmetic. The later store must use checked
/// arithmetic when it combines counts with byte dimensions.
///
/// No default exists because a silent generic budget would become policy
/// without workload evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextCapacityLimits {
    max_entries: NonZeroUsize,
    max_terminal_outcomes: NonZeroUsize,
    max_inflight_builds: NonZeroUsize,
    max_total_joiners: NonZeroUsize,
    max_joiners_per_build: NonZeroUsize,
}

impl VmNativeTextCapacityLimits {
    /// Validate the future store's fixed-capacity relationships.
    ///
    /// # Errors
    ///
    /// Returns a typed error when in-flight builds exceed entry capacity or
    /// one build could admit more joiners than the VM-wide joiner capacity.
    pub fn new(
        max_entries: NonZeroUsize,
        max_terminal_outcomes: NonZeroUsize,
        max_inflight_builds: NonZeroUsize,
        max_total_joiners: NonZeroUsize,
        max_joiners_per_build: NonZeroUsize,
    ) -> Result<Self, VmNativeTextLimitError> {
        if max_inflight_builds > max_entries {
            return Err(VmNativeTextLimitError::InflightBuildsExceedEntries {
                max_inflight_builds,
                max_entries,
            });
        }
        if max_joiners_per_build > max_total_joiners {
            return Err(VmNativeTextLimitError::PerBuildJoinersExceedTotal {
                max_joiners_per_build,
                max_total_joiners,
            });
        }
        Ok(Self {
            max_entries,
            max_terminal_outcomes,
            max_inflight_builds,
            max_total_joiners,
            max_joiners_per_build,
        })
    }

    /// Maximum retained artifact entries.
    pub const fn max_entries(self) -> NonZeroUsize {
        self.max_entries
    }

    /// Maximum retained terminal build outcomes.
    pub const fn max_terminal_outcomes(self) -> NonZeroUsize {
        self.max_terminal_outcomes
    }

    /// Maximum concurrent artifact builds.
    pub const fn max_inflight_builds(self) -> NonZeroUsize {
        self.max_inflight_builds
    }

    /// Maximum waiters across all in-flight builds.
    pub const fn max_total_joiners(self) -> NonZeroUsize {
        self.max_total_joiners
    }

    /// Maximum waiters admitted to one in-flight build.
    pub const fn max_joiners_per_build(self) -> NonZeroUsize {
        self.max_joiners_per_build
    }
}

/// Nonzero memory ceilings for a future VM-local text owner.
///
/// Every dimension mirrors a physically distinct P2 ledger category. Keeping
/// them separate prevents a later store from hiding mapped or transient bytes
/// inside a single undifferentiated cap. This value performs no aggregate
/// reservation arithmetic. The later store must use checked arithmetic when
/// it combines byte dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextMemoryLimits {
    max_retained_requested_bytes: NonZeroU64,
    max_text_mapped_bytes: NonZeroU64,
    max_material_mapped_bytes: NonZeroU64,
    max_metadata_bytes: NonZeroU64,
    max_transient_build_bytes: NonZeroU64,
}

impl VmNativeTextMemoryLimits {
    /// Construct nonzero memory ceilings without selecting policy values.
    pub const fn new(
        max_retained_requested_bytes: NonZeroU64,
        max_text_mapped_bytes: NonZeroU64,
        max_material_mapped_bytes: NonZeroU64,
        max_metadata_bytes: NonZeroU64,
        max_transient_build_bytes: NonZeroU64,
    ) -> Self {
        Self {
            max_retained_requested_bytes,
            max_text_mapped_bytes,
            max_material_mapped_bytes,
            max_metadata_bytes,
            max_transient_build_bytes,
        }
    }

    /// Maximum retained requested bytes.
    pub const fn max_retained_requested_bytes(self) -> NonZeroU64 {
        self.max_retained_requested_bytes
    }

    /// Maximum mapped executable-text bytes.
    pub const fn max_text_mapped_bytes(self) -> NonZeroU64 {
        self.max_text_mapped_bytes
    }

    /// Maximum mapped read-only material bytes.
    pub const fn max_material_mapped_bytes(self) -> NonZeroU64 {
        self.max_material_mapped_bytes
    }

    /// Maximum retained metadata bytes.
    pub const fn max_metadata_bytes(self) -> NonZeroU64 {
        self.max_metadata_bytes
    }

    /// Maximum aggregate transient build bytes.
    pub const fn max_transient_build_bytes(self) -> NonZeroU64 {
        self.max_transient_build_bytes
    }
}

/// Complete checked limits for a future VM-local native-text owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextLimits {
    capacity: VmNativeTextCapacityLimits,
    memory: VmNativeTextMemoryLimits,
}

impl VmNativeTextLimits {
    /// Join checked capacity and memory limits.
    pub const fn new(
        capacity: VmNativeTextCapacityLimits,
        memory: VmNativeTextMemoryLimits,
    ) -> Self {
        Self { capacity, memory }
    }

    /// Fixed-capacity limits.
    pub const fn capacity(self) -> VmNativeTextCapacityLimits {
        self.capacity
    }

    /// Memory ceilings.
    pub const fn memory(self) -> VmNativeTextMemoryLimits {
        self.memory
    }
}

/// Typed budget posture retained by a VM native-text plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmNativeTextBudgetPlan {
    /// No evidence-backed capacity or byte policy has been selected.
    Unselected,
    /// A future composition root deliberately selected checked limits.
    Selected(VmNativeTextLimits),
}

/// Exact runtime identity plus the dormant budget posture for one VM.
///
/// This value owns no store, compiler, map, publication hook, or callable
/// entry. It is only the checked input a later P3 owner may consume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNativeTextPlan {
    runtime: RuntimeIdentity,
    budget: VmNativeTextBudgetPlan,
}

impl VmNativeTextPlan {
    /// Exact finalized runtime identity for this VM.
    pub const fn runtime(&self) -> &RuntimeIdentity {
        &self.runtime
    }

    /// Deliberately selected or unselected budget posture.
    pub const fn budget(&self) -> VmNativeTextBudgetPlan {
        self.budget
    }
}

/// Generated expectation paired with independently observed live features.
///
/// This value deliberately carries no runtime profile or archive provenance.
/// A composition root binds those facts from the actual selected bundle, so
/// replacing a bundle cannot retain input derived from an earlier bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNativeTextPlanExpectation {
    expected: RuntimeIdentity,
    live_features: BTreeSet<String>,
}

impl VmNativeTextPlanExpectation {
    /// Pair a generated expectation with independently observed live features.
    pub const fn new(expected: RuntimeIdentity, live_features: BTreeSet<String>) -> Self {
        Self {
            expected,
            live_features,
        }
    }

    /// Bind live profile and archive provenance from the selected runtime.
    pub fn bind_runtime(
        &self,
        otp_release: impl Into<String>,
        runtime_profile: impl Into<String>,
        runtime_archives: BTreeMap<String, Fingerprint>,
    ) -> VmNativeTextPlanInput {
        VmNativeTextPlanInput {
            partial: PartialRuntimeIdentity::new(
                otp_release,
                runtime_profile,
                runtime_archives,
                self.live_features.clone(),
            ),
            expected: self.expected.clone(),
        }
    }
}

/// Bundle-bound input awaiting actual scheduler-owned runtime facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNativeTextPlanInput {
    partial: PartialRuntimeIdentity,
    expected: RuntimeIdentity,
}

impl VmNativeTextPlanInput {
    /// Complete and verify the identity after the actual BIF table exists.
    ///
    /// The returned plan is deliberately unbudgeted. A mismatch fails closed,
    /// leaving the caller without a native-text plan.
    ///
    /// # Errors
    ///
    /// Returns the first exact runtime dimension that differs from the
    /// generated expectation.
    pub fn finalize(
        &self,
        capabilities: BTreeSet<String>,
        helper_abi: Fingerprint,
        bif_abi: Fingerprint,
    ) -> Result<VmNativeTextPlan, VmNativeTextPlanError> {
        let runtime = self.partial.finalize(capabilities, helper_abi, bif_abi);
        if let Some(dimension) = runtime.first_mismatch(&self.expected) {
            return Err(VmNativeTextPlanError::RuntimeMismatch { dimension });
        }
        Ok(VmNativeTextPlan {
            runtime,
            budget: VmNativeTextBudgetPlan::Unselected,
        })
    }
}

/// Invalid relationship between future native-text capacity limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VmNativeTextLimitError {
    /// More builds could run than the store can ever retain.
    #[error(
        "native-text in-flight build capacity {max_inflight_builds} exceeds entry capacity {max_entries}"
    )]
    InflightBuildsExceedEntries {
        /// Configured in-flight build capacity.
        max_inflight_builds: NonZeroUsize,
        /// Configured retained-entry capacity.
        max_entries: NonZeroUsize,
    },
    /// One build could consume more waiters than the VM-wide budget.
    #[error(
        "native-text per-build joiner capacity {max_joiners_per_build} exceeds total joiner capacity {max_total_joiners}"
    )]
    PerBuildJoinersExceedTotal {
        /// Configured per-build joiner capacity.
        max_joiners_per_build: NonZeroUsize,
        /// Configured VM-wide joiner capacity.
        max_total_joiners: NonZeroUsize,
    },
}

/// Why exact VM native-text planning remained unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VmNativeTextPlanError {
    /// A live runtime fact differs from the generated expectation.
    #[error("native-text runtime identity differs at {dimension:?}")]
    RuntimeMismatch {
        /// First differing canonical runtime axis.
        dimension: ArtifactDimensionKind,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archives(byte: u8) -> BTreeMap<String, Fingerprint> {
        BTreeMap::from([("otp".to_owned(), Fingerprint::new([byte; 32]))])
    }

    fn live_features(feature: &str) -> BTreeSet<String> {
        BTreeSet::from([feature.to_owned()])
    }

    fn expected() -> RuntimeIdentity {
        RuntimeIdentity {
            otp_release: "29".to_owned(),
            runtime_profile: "otp".to_owned(),
            runtime_archives: archives(1),
            features: live_features("unsafe-jit"),
            capabilities: BTreeSet::from(["clock".to_owned()]),
            helper_abi: Fingerprint::new([2; 32]),
            bif_abi: Fingerprint::new([3; 32]),
        }
    }

    fn input(
        otp_release: &str,
        runtime_profile: &str,
        runtime_archives: BTreeMap<String, Fingerprint>,
        features: BTreeSet<String>,
    ) -> VmNativeTextPlanInput {
        VmNativeTextPlanExpectation::new(expected(), features).bind_runtime(
            otp_release,
            runtime_profile,
            runtime_archives,
        )
    }

    fn assert_mismatch(
        input: VmNativeTextPlanInput,
        capabilities: BTreeSet<String>,
        helper_abi: Fingerprint,
        bif_abi: Fingerprint,
        dimension: ArtifactDimensionKind,
    ) {
        assert_eq!(
            input.finalize(capabilities, helper_abi, bif_abi),
            Err(VmNativeTextPlanError::RuntimeMismatch { dimension })
        );
    }

    #[test]
    fn finalization_joins_actual_scheduler_facts_without_selecting_limits() {
        let input = input("29", "otp", archives(1), live_features("unsafe-jit"));
        let plan = input
            .finalize(
                BTreeSet::from(["clock".to_owned()]),
                Fingerprint::new([2; 32]),
                Fingerprint::new([3; 32]),
            )
            .expect("exact facts finalize");

        assert_eq!(plan.runtime(), &expected());
        assert_eq!(plan.budget(), VmNativeTextBudgetPlan::Unselected);
    }

    #[test]
    fn otp_release_mismatch_fails_closed_independently() {
        assert_mismatch(
            input("30", "otp", archives(1), live_features("unsafe-jit")),
            BTreeSet::from(["clock".to_owned()]),
            Fingerprint::new([2; 32]),
            Fingerprint::new([3; 32]),
            ArtifactDimensionKind::RuntimeOtpRelease,
        );
    }

    #[test]
    fn runtime_profile_mismatch_fails_closed_independently() {
        assert_mismatch(
            input("29", "minimal", archives(1), live_features("unsafe-jit")),
            BTreeSet::from(["clock".to_owned()]),
            Fingerprint::new([2; 32]),
            Fingerprint::new([3; 32]),
            ArtifactDimensionKind::RuntimeProfile,
        );
    }

    #[test]
    fn runtime_archive_mismatch_fails_closed_independently() {
        assert_mismatch(
            input("29", "otp", archives(9), live_features("unsafe-jit")),
            BTreeSet::from(["clock".to_owned()]),
            Fingerprint::new([2; 32]),
            Fingerprint::new([3; 32]),
            ArtifactDimensionKind::RuntimeArchives,
        );
    }

    #[test]
    fn runtime_feature_mismatch_fails_closed_independently() {
        assert_mismatch(
            input("29", "otp", archives(1), live_features("safe-interp")),
            BTreeSet::from(["clock".to_owned()]),
            Fingerprint::new([2; 32]),
            Fingerprint::new([3; 32]),
            ArtifactDimensionKind::RuntimeFeatures,
        );
    }

    #[test]
    fn capability_mismatch_fails_closed_independently() {
        assert_mismatch(
            input("29", "otp", archives(1), live_features("unsafe-jit")),
            BTreeSet::new(),
            Fingerprint::new([2; 32]),
            Fingerprint::new([3; 32]),
            ArtifactDimensionKind::RuntimeCapabilities,
        );
    }

    #[test]
    fn helper_abi_mismatch_fails_closed_independently() {
        assert_mismatch(
            input("29", "otp", archives(1), live_features("unsafe-jit")),
            BTreeSet::from(["clock".to_owned()]),
            Fingerprint::new([8; 32]),
            Fingerprint::new([3; 32]),
            ArtifactDimensionKind::RuntimeHelperAbi,
        );
    }

    #[test]
    fn bif_abi_mismatch_fails_closed_independently() {
        assert_mismatch(
            input("29", "otp", archives(1), live_features("unsafe-jit")),
            BTreeSet::from(["clock".to_owned()]),
            Fingerprint::new([2; 32]),
            Fingerprint::new([8; 32]),
            ArtifactDimensionKind::RuntimeBifAbi,
        );
    }

    #[test]
    fn capacity_relationships_are_checked_without_a_default_policy() {
        let one = NonZeroUsize::new(1).expect("nonzero");
        let two = NonZeroUsize::new(2).expect("nonzero");

        assert_eq!(
            VmNativeTextCapacityLimits::new(one, one, two, one, one),
            Err(VmNativeTextLimitError::InflightBuildsExceedEntries {
                max_inflight_builds: two,
                max_entries: one,
            })
        );
        assert_eq!(
            VmNativeTextCapacityLimits::new(two, one, one, one, two),
            Err(VmNativeTextLimitError::PerBuildJoinersExceedTotal {
                max_joiners_per_build: two,
                max_total_joiners: one,
            })
        );
    }
}
