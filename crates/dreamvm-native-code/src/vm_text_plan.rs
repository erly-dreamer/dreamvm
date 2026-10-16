//! Backend-neutral input and deliberately dormant VM native-text planning.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU64, NonZeroUsize};

use crate::{ArtifactDimensionKind, Fingerprint, RuntimeIdentity};

const MIB: u64 = 1024 * 1024;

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

/// Nonzero fixed-capacity limits for one VM-local text owner.
///
/// The field types make a missing or zero limit unrepresentable. The
/// constructor checks relationships between capacities. The separate
/// reservation witness performs the aggregate arithmetic that the concrete
/// store preserves when it combines counts with byte dimensions.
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
    /// Validate the store's fixed-capacity relationships.
    ///
    /// # Errors
    ///
    /// Returns a typed error when in-flight builds exceed entry capacity, one
    /// build could admit more joiners than the VM-wide joiner capacity, or the
    /// VM-wide joiner capacity cannot be reached through admitted builds.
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
        let max_reachable_joiners = max_inflight_builds
            .get()
            .checked_mul(max_joiners_per_build.get())
            .ok_or(VmNativeTextLimitError::LimitArithmeticOverflow {
                dimension: VmNativeTextBudgetDimension::TotalJoiners,
            })?;
        if max_total_joiners.get() > max_reachable_joiners {
            return Err(VmNativeTextLimitError::TotalJoinersExceedReachable {
                max_total_joiners,
                max_reachable_joiners,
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

/// Conservative per-artifact declarations available before object emission.
///
/// These are reservation bounds, not predictions. The concrete store reserves
/// the declared bytes before starting a build, rejects an actual that exceeds
/// any declaration, and releases unused reservation after the exact artifact ledger
/// is known. The declaration allocates nothing by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextArtifactLimits {
    max_object_bytes: NonZeroU64,
    max_text_mapped_bytes: NonZeroU64,
    max_material_mapped_bytes: NonZeroU64,
    max_metadata_bytes: NonZeroU64,
    max_retained_requested_bytes: NonZeroU64,
    max_transient_build_bytes: NonZeroU64,
}

impl VmNativeTextArtifactLimits {
    /// Construct one checked pre-build artifact envelope.
    ///
    /// # Errors
    ///
    /// Returns a typed error unless retained bytes equal the checked sum of
    /// text, material, and metadata, or when transient bytes cannot contain
    /// the complete object-output reservation.
    pub fn new(
        max_object_bytes: NonZeroU64,
        max_text_mapped_bytes: NonZeroU64,
        max_material_mapped_bytes: NonZeroU64,
        max_metadata_bytes: NonZeroU64,
        max_retained_requested_bytes: NonZeroU64,
        max_transient_build_bytes: NonZeroU64,
    ) -> Result<Self, VmNativeTextLimitError> {
        check_retained_component_sum(
            max_text_mapped_bytes,
            max_material_mapped_bytes,
            max_metadata_bytes,
            max_retained_requested_bytes,
        )?;
        if max_transient_build_bytes < max_object_bytes {
            return Err(VmNativeTextLimitError::TransientBelowObject {
                transient_build_bytes: max_transient_build_bytes,
                object_bytes: max_object_bytes,
            });
        }
        Ok(Self {
            max_object_bytes,
            max_text_mapped_bytes,
            max_material_mapped_bytes,
            max_metadata_bytes,
            max_retained_requested_bytes,
            max_transient_build_bytes,
        })
    }

    /// Maximum serialized object bytes for one build.
    pub const fn max_object_bytes(self) -> NonZeroU64 {
        self.max_object_bytes
    }

    /// Maximum executable-text mapping bytes for one artifact.
    pub const fn max_text_mapped_bytes(self) -> NonZeroU64 {
        self.max_text_mapped_bytes
    }

    /// Maximum read-only material mapping bytes for one artifact.
    pub const fn max_material_mapped_bytes(self) -> NonZeroU64 {
        self.max_material_mapped_bytes
    }

    /// Maximum sealed metadata bytes for one artifact.
    pub const fn max_metadata_bytes(self) -> NonZeroU64 {
        self.max_metadata_bytes
    }

    /// Maximum retained requested bytes for one artifact.
    pub const fn max_retained_requested_bytes(self) -> NonZeroU64 {
        self.max_retained_requested_bytes
    }

    /// Maximum transient requested bytes for one build.
    pub const fn max_transient_build_bytes(self) -> NonZeroU64 {
        self.max_transient_build_bytes
    }

    /// Produce the conservative fixed declaration admitted before emission.
    pub const fn prebuild_declaration(self) -> VmNativeTextPrebuildDeclaration {
        VmNativeTextPrebuildDeclaration {
            object_bytes: self.max_object_bytes,
            text_mapped_bytes: self.max_text_mapped_bytes,
            material_mapped_bytes: self.max_material_mapped_bytes,
            metadata_bytes: self.max_metadata_bytes,
            retained_requested_bytes: self.max_retained_requested_bytes,
            transient_build_bytes: self.max_transient_build_bytes,
        }
    }
}

/// Exact byte reservation declared before one artifact build begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextPrebuildDeclaration {
    object_bytes: NonZeroU64,
    text_mapped_bytes: NonZeroU64,
    material_mapped_bytes: NonZeroU64,
    metadata_bytes: NonZeroU64,
    retained_requested_bytes: NonZeroU64,
    transient_build_bytes: NonZeroU64,
}

impl VmNativeTextPrebuildDeclaration {
    /// Serialized object reservation.
    pub const fn object_bytes(self) -> NonZeroU64 {
        self.object_bytes
    }

    /// Executable-text map reservation.
    pub const fn text_mapped_bytes(self) -> NonZeroU64 {
        self.text_mapped_bytes
    }

    /// Read-only material map reservation.
    pub const fn material_mapped_bytes(self) -> NonZeroU64 {
        self.material_mapped_bytes
    }

    /// Sealed metadata reservation.
    pub const fn metadata_bytes(self) -> NonZeroU64 {
        self.metadata_bytes
    }

    /// Complete retained requested-byte reservation.
    pub const fn retained_requested_bytes(self) -> NonZeroU64 {
        self.retained_requested_bytes
    }

    /// Complete transient requested-byte reservation.
    pub const fn transient_build_bytes(self) -> NonZeroU64 {
        self.transient_build_bytes
    }
}

/// Nonzero aggregate memory ceilings for one VM-local text owner.
///
/// Every dimension mirrors a physically distinct artifact ledger category. Keeping
/// them separate prevents the store from hiding mapped or transient bytes
/// inside a single undifferentiated cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextMemoryLimits {
    max_retained_requested_bytes: NonZeroU64,
    max_text_mapped_bytes: NonZeroU64,
    max_material_mapped_bytes: NonZeroU64,
    max_metadata_bytes: NonZeroU64,
    max_transient_build_bytes: NonZeroU64,
}

impl VmNativeTextMemoryLimits {
    /// Construct checked nonzero aggregate memory ceilings.
    ///
    /// # Errors
    ///
    /// Returns a typed error unless retained requested bytes equal the checked
    /// sum of the separately bounded physical retained dimensions.
    pub fn new(
        max_retained_requested_bytes: NonZeroU64,
        max_text_mapped_bytes: NonZeroU64,
        max_material_mapped_bytes: NonZeroU64,
        max_metadata_bytes: NonZeroU64,
        max_transient_build_bytes: NonZeroU64,
    ) -> Result<Self, VmNativeTextLimitError> {
        check_retained_component_sum(
            max_text_mapped_bytes,
            max_material_mapped_bytes,
            max_metadata_bytes,
            max_retained_requested_bytes,
        )?;
        Ok(Self {
            max_retained_requested_bytes,
            max_text_mapped_bytes,
            max_material_mapped_bytes,
            max_metadata_bytes,
            max_transient_build_bytes,
        })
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

/// Complete checked limits for one VM-local native-text owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextLimits {
    capacity: VmNativeTextCapacityLimits,
    artifact: VmNativeTextArtifactLimits,
    memory: VmNativeTextMemoryLimits,
}

impl VmNativeTextLimits {
    /// Join checked capacity and memory limits.
    ///
    /// # Errors
    ///
    /// Returns a typed error if any per-artifact reservation exceeds its
    /// corresponding aggregate VM-local ceiling.
    pub fn new(
        capacity: VmNativeTextCapacityLimits,
        artifact: VmNativeTextArtifactLimits,
        memory: VmNativeTextMemoryLimits,
    ) -> Result<Self, VmNativeTextLimitError> {
        let dimensions = [
            (
                VmNativeTextBudgetDimension::TextMappedBytes,
                artifact.max_text_mapped_bytes.get(),
                memory.max_text_mapped_bytes.get(),
            ),
            (
                VmNativeTextBudgetDimension::MaterialMappedBytes,
                artifact.max_material_mapped_bytes.get(),
                memory.max_material_mapped_bytes.get(),
            ),
            (
                VmNativeTextBudgetDimension::MetadataBytes,
                artifact.max_metadata_bytes.get(),
                memory.max_metadata_bytes.get(),
            ),
            (
                VmNativeTextBudgetDimension::RetainedRequestedBytes,
                artifact.max_retained_requested_bytes.get(),
                memory.max_retained_requested_bytes.get(),
            ),
            (
                VmNativeTextBudgetDimension::TransientBuildBytes,
                artifact.max_transient_build_bytes.get(),
                memory.max_transient_build_bytes.get(),
            ),
        ];
        for (dimension, artifact_limit, aggregate_limit) in dimensions {
            if artifact_limit > aggregate_limit {
                return Err(VmNativeTextLimitError::ArtifactExceedsAggregate {
                    dimension,
                    artifact_limit,
                    aggregate_limit,
                });
            }
        }
        Ok(Self {
            capacity,
            artifact,
            memory,
        })
    }

    /// Fixed-capacity limits.
    pub const fn capacity(self) -> VmNativeTextCapacityLimits {
        self.capacity
    }

    /// Per-artifact pre-build declaration limits.
    pub const fn artifact(self) -> VmNativeTextArtifactLimits {
        self.artifact
    }

    /// Memory ceilings.
    pub const fn memory(self) -> VmNativeTextMemoryLimits {
        self.memory
    }

    /// Evidence-backed production envelope.
    ///
    /// The values reserve no memory by themselves. The concrete text service
    /// applies them without gaining binding, publication, or invocation
    /// authority.
    ///
    /// # Panics
    ///
    /// Panics if the source-defined production policy contains a zero or an
    /// invalid nested relationship. Tests pin every selected value.
    pub fn production() -> Self {
        let nonzero_usize = |value| NonZeroUsize::new(value).expect("production limit is nonzero");
        let nonzero_u64 = |value| NonZeroU64::new(value).expect("production limit is nonzero");
        let max_inflight_builds = nonzero_usize(8);
        let max_joiners_per_build = nonzero_usize(128);
        let max_total_joiners = nonzero_usize(
            max_inflight_builds
                .get()
                .checked_mul(max_joiners_per_build.get())
                .expect("production joiner capacity does not overflow"),
        );
        let capacity = VmNativeTextCapacityLimits::new(
            nonzero_usize(2_048),
            nonzero_usize(2_048),
            max_inflight_builds,
            max_total_joiners,
            max_joiners_per_build,
        )
        .expect("production capacity relationships are valid");
        let artifact = VmNativeTextArtifactLimits::new(
            nonzero_u64(4 * MIB),
            nonzero_u64(2 * MIB),
            nonzero_u64(MIB),
            nonzero_u64(MIB),
            nonzero_u64(4 * MIB),
            nonzero_u64(8 * MIB),
        )
        .expect("production artifact relationships are valid");
        let memory = VmNativeTextMemoryLimits::new(
            nonzero_u64(32 * MIB),
            nonzero_u64(16 * MIB),
            nonzero_u64(8 * MIB),
            nonzero_u64(8 * MIB),
            nonzero_u64(64 * MIB),
        )
        .expect("production aggregate relationships are valid");
        Self::new(capacity, artifact, memory)
            .expect("production artifact limits fit aggregate limits")
    }
}

/// Exact runtime identity plus the selected budget posture for one VM.
///
/// This value owns no store, compiler, map, publication hook, or callable
/// entry. It is the checked input retained by one opaque text-store owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNativeTextPlan {
    runtime: RuntimeIdentity,
    limits: VmNativeTextLimits,
}

impl VmNativeTextPlan {
    /// Exact finalized runtime identity for this VM.
    pub const fn runtime(&self) -> &RuntimeIdentity {
        &self.runtime
    }

    /// Deliberately selected production limits.
    pub const fn limits(&self) -> VmNativeTextLimits {
        self.limits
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
            expected: Some(self.expected.clone()),
        }
    }
}

/// Bundle-bound input awaiting actual scheduler-owned runtime facts.
/// Generated applications additionally retain their exact expected identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNativeTextPlanInput {
    partial: PartialRuntimeIdentity,
    expected: Option<RuntimeIdentity>,
}

impl VmNativeTextPlanInput {
    /// Retain actual runtime facts for a directly assembled VM.
    ///
    /// The final identity still joins the original VM's capabilities and ABI
    /// inventories. This constructor supplies no generated-artifact expectation
    /// and grants no compilation, binding, or invocation authority.
    pub const fn from_runtime(partial: PartialRuntimeIdentity) -> Self {
        Self {
            partial,
            expected: None,
        }
    }

    /// Complete and verify the identity after the actual BIF table exists.
    ///
    /// The returned plan carries the selected production envelope. A
    /// mismatch fails closed, leaving the caller without a native-text plan.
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
        if let Some(expected) = &self.expected
            && let Some(dimension) = runtime.first_mismatch(expected)
        {
            return Err(VmNativeTextPlanError::RuntimeMismatch { dimension });
        }
        Ok(VmNativeTextPlan {
            runtime,
            limits: VmNativeTextLimits::production(),
        })
    }
}

/// Native-text capacity or byte dimension used by checked reservations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmNativeTextBudgetDimension {
    /// Retained or reserved artifact entry slots.
    Entries,
    /// Retained terminal outcome slots.
    TerminalOutcomes,
    /// Concurrent build slots.
    InflightBuilds,
    /// Waiters across all builds.
    TotalJoiners,
    /// Waiters attached to one in-flight build.
    JoinersPerBuild,
    /// Serialized object bytes.
    ObjectBytes,
    /// Executable-text mapping bytes.
    TextMappedBytes,
    /// Read-only material mapping bytes.
    MaterialMappedBytes,
    /// Sealed metadata bytes.
    MetadataBytes,
    /// Complete retained requested bytes.
    RetainedRequestedBytes,
    /// Complete transient requested bytes.
    TransientBuildBytes,
}

/// Checked aggregate reservations for one VM-local owner.
///
/// This is an arithmetic witness only. It has no allocator, map, store entry,
/// waiter, compiler, or runtime hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextReservation {
    entries: usize,
    terminal_outcomes: usize,
    inflight_builds: usize,
    total_joiners: usize,
    text_mapped_bytes: u64,
    material_mapped_bytes: u64,
    metadata_bytes: u64,
    retained_requested_bytes: u64,
    transient_build_bytes: u64,
}

/// Exact retained physical dimensions after one admitted build seals.
///
/// The text store uses this value to replace conservative pre-build map and
/// metadata reservations with the artifact ledger's actual retained extents. It
/// contains no artifact, map, address, or publication authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmNativeTextRetainedActual {
    text_mapped_bytes: u64,
    material_mapped_bytes: u64,
    metadata_bytes: u64,
    retained_requested_bytes: u64,
}

impl VmNativeTextRetainedActual {
    /// Join exact retained components with checked arithmetic.
    ///
    /// # Errors
    ///
    /// Returns a typed arithmetic error when the retained sum overflows.
    pub fn new(
        text_mapped_bytes: u64,
        material_mapped_bytes: u64,
        metadata_bytes: u64,
    ) -> Result<Self, VmNativeTextReservationError> {
        let retained_requested_bytes = text_mapped_bytes
            .checked_add(material_mapped_bytes)
            .and_then(|value| value.checked_add(metadata_bytes))
            .ok_or(VmNativeTextReservationError::ArithmeticOverflow {
                dimension: VmNativeTextBudgetDimension::RetainedRequestedBytes,
            })?;
        Ok(Self {
            text_mapped_bytes,
            material_mapped_bytes,
            metadata_bytes,
            retained_requested_bytes,
        })
    }

    /// Exact executable-text mapped bytes.
    pub const fn text_mapped_bytes(self) -> u64 {
        self.text_mapped_bytes
    }

    /// Exact read-only material mapped bytes.
    pub const fn material_mapped_bytes(self) -> u64 {
        self.material_mapped_bytes
    }

    /// Exact retained metadata bytes.
    pub const fn metadata_bytes(self) -> u64 {
        self.metadata_bytes
    }

    /// Exact complete retained requested bytes.
    pub const fn retained_requested_bytes(self) -> u64 {
        self.retained_requested_bytes
    }
}

impl VmNativeTextReservation {
    /// Empty reservation state with zero upfront allocation.
    pub const fn empty() -> Self {
        Self {
            entries: 0,
            terminal_outcomes: 0,
            inflight_builds: 0,
            total_joiners: 0,
            text_mapped_bytes: 0,
            material_mapped_bytes: 0,
            metadata_bytes: 0,
            retained_requested_bytes: 0,
            transient_build_bytes: 0,
        }
    }

    /// Reserve one entry slot, build slot, joiner population, and declaration.
    ///
    /// # Errors
    ///
    /// Returns a typed error on arithmetic overflow, a declaration outside the
    /// per-artifact envelope, or any aggregate count or byte ceiling.
    pub fn reserve_prebuild(
        self,
        limits: VmNativeTextLimits,
        declaration: VmNativeTextPrebuildDeclaration,
        joiners: usize,
    ) -> Result<Self, VmNativeTextReservationError> {
        check_declaration(limits.artifact, declaration)?;
        if joiners > limits.capacity.max_joiners_per_build.get() {
            return Err(VmNativeTextReservationError::AggregateLimitExceeded {
                dimension: VmNativeTextBudgetDimension::JoinersPerBuild,
                requested: usize_as_u64(joiners, VmNativeTextBudgetDimension::JoinersPerBuild)?,
                limit: usize_as_u64(
                    limits.capacity.max_joiners_per_build.get(),
                    VmNativeTextBudgetDimension::JoinersPerBuild,
                )?,
            });
        }
        let mut next = self;
        next.entries = checked_add_usize(self.entries, 1, VmNativeTextBudgetDimension::Entries)?;
        next.inflight_builds = checked_add_usize(
            self.inflight_builds,
            1,
            VmNativeTextBudgetDimension::InflightBuilds,
        )?;
        next.total_joiners = checked_add_usize(
            self.total_joiners,
            joiners,
            VmNativeTextBudgetDimension::TotalJoiners,
        )?;
        next.text_mapped_bytes = checked_add_u64(
            self.text_mapped_bytes,
            declaration.text_mapped_bytes.get(),
            VmNativeTextBudgetDimension::TextMappedBytes,
        )?;
        next.material_mapped_bytes = checked_add_u64(
            self.material_mapped_bytes,
            declaration.material_mapped_bytes.get(),
            VmNativeTextBudgetDimension::MaterialMappedBytes,
        )?;
        next.metadata_bytes = checked_add_u64(
            self.metadata_bytes,
            declaration.metadata_bytes.get(),
            VmNativeTextBudgetDimension::MetadataBytes,
        )?;
        next.retained_requested_bytes = checked_add_u64(
            self.retained_requested_bytes,
            declaration.retained_requested_bytes.get(),
            VmNativeTextBudgetDimension::RetainedRequestedBytes,
        )?;
        next.transient_build_bytes = checked_add_u64(
            self.transient_build_bytes,
            declaration.transient_build_bytes.get(),
            VmNativeTextBudgetDimension::TransientBuildBytes,
        )?;
        check_aggregate(limits, next)?;
        Ok(next)
    }

    /// Reserve one terminal-outcome slot without allocating it.
    ///
    /// # Errors
    ///
    /// Returns a typed error on arithmetic overflow or when the selected
    /// terminal-outcome ceiling is exhausted.
    pub fn reserve_terminal_outcome(
        self,
        limits: VmNativeTextLimits,
    ) -> Result<Self, VmNativeTextReservationError> {
        let mut next = self;
        next.terminal_outcomes = checked_add_usize(
            self.terminal_outcomes,
            1,
            VmNativeTextBudgetDimension::TerminalOutcomes,
        )?;
        check_aggregate(limits, next)?;
        Ok(next)
    }

    /// Reserve one additional waiter on an already admitted build.
    ///
    /// `resulting_build_joiners` is the store-owned population after this
    /// waiter joins. This arithmetic witness does not own build identity or
    /// waiter state.
    ///
    /// # Errors
    ///
    /// Returns a typed error on arithmetic overflow or when the VM-wide or
    /// per-build joiner ceiling is exhausted.
    pub fn reserve_joiner(
        self,
        limits: VmNativeTextLimits,
        resulting_build_joiners: NonZeroUsize,
    ) -> Result<Self, VmNativeTextReservationError> {
        let next_total = checked_add_usize(
            self.total_joiners,
            1,
            VmNativeTextBudgetDimension::TotalJoiners,
        )?;
        if next_total > limits.capacity.max_total_joiners.get() {
            return Err(VmNativeTextReservationError::AggregateLimitExceeded {
                dimension: VmNativeTextBudgetDimension::TotalJoiners,
                requested: usize_as_u64(next_total, VmNativeTextBudgetDimension::TotalJoiners)?,
                limit: usize_as_u64(
                    limits.capacity.max_total_joiners.get(),
                    VmNativeTextBudgetDimension::TotalJoiners,
                )?,
            });
        }
        if resulting_build_joiners > limits.capacity.max_joiners_per_build {
            return Err(VmNativeTextReservationError::AggregateLimitExceeded {
                dimension: VmNativeTextBudgetDimension::JoinersPerBuild,
                requested: usize_as_u64(
                    resulting_build_joiners.get(),
                    VmNativeTextBudgetDimension::JoinersPerBuild,
                )?,
                limit: usize_as_u64(
                    limits.capacity.max_joiners_per_build.get(),
                    VmNativeTextBudgetDimension::JoinersPerBuild,
                )?,
            });
        }
        Ok(Self {
            total_joiners: next_total,
            ..self
        })
    }

    /// Replace one conservative in-flight reservation with exact retained
    /// physical extents after the artifact has sealed.
    ///
    /// Entry, terminal-outcome, and waiter reservations remain live. The
    /// build slot and complete transient reservation are released.
    ///
    /// # Errors
    ///
    /// Returns a typed error when an actual exceeds its declaration or the
    /// transition would underflow internal reservation state.
    pub fn retain_completed_prebuild(
        self,
        declaration: VmNativeTextPrebuildDeclaration,
        actual: VmNativeTextRetainedActual,
    ) -> Result<Self, VmNativeTextReservationError> {
        check_actual_against_declaration(declaration, actual)?;
        Ok(Self {
            inflight_builds: checked_sub_usize(
                self.inflight_builds,
                1,
                VmNativeTextBudgetDimension::InflightBuilds,
            )?,
            text_mapped_bytes: replace_declared_with_actual(
                self.text_mapped_bytes,
                declaration.text_mapped_bytes.get(),
                actual.text_mapped_bytes,
                VmNativeTextBudgetDimension::TextMappedBytes,
            )?,
            material_mapped_bytes: replace_declared_with_actual(
                self.material_mapped_bytes,
                declaration.material_mapped_bytes.get(),
                actual.material_mapped_bytes,
                VmNativeTextBudgetDimension::MaterialMappedBytes,
            )?,
            metadata_bytes: replace_declared_with_actual(
                self.metadata_bytes,
                declaration.metadata_bytes.get(),
                actual.metadata_bytes,
                VmNativeTextBudgetDimension::MetadataBytes,
            )?,
            retained_requested_bytes: replace_declared_with_actual(
                self.retained_requested_bytes,
                declaration.retained_requested_bytes.get(),
                actual.retained_requested_bytes,
                VmNativeTextBudgetDimension::RetainedRequestedBytes,
            )?,
            transient_build_bytes: checked_sub_u64(
                self.transient_build_bytes,
                declaration.transient_build_bytes.get(),
                VmNativeTextBudgetDimension::TransientBuildBytes,
            )?,
            ..self
        })
    }

    /// Release one failed or cancelled pre-build reservation.
    ///
    /// Waiter and terminal-outcome reservations remain until their fixed
    /// outcome slot has been observed or abandoned.
    ///
    /// # Errors
    ///
    /// Returns a typed underflow error if the caller does not own the declared
    /// in-flight reservation.
    pub fn terminalize_prebuild(
        self,
        declaration: VmNativeTextPrebuildDeclaration,
    ) -> Result<Self, VmNativeTextReservationError> {
        Ok(Self {
            entries: checked_sub_usize(self.entries, 1, VmNativeTextBudgetDimension::Entries)?,
            inflight_builds: checked_sub_usize(
                self.inflight_builds,
                1,
                VmNativeTextBudgetDimension::InflightBuilds,
            )?,
            text_mapped_bytes: checked_sub_u64(
                self.text_mapped_bytes,
                declaration.text_mapped_bytes.get(),
                VmNativeTextBudgetDimension::TextMappedBytes,
            )?,
            material_mapped_bytes: checked_sub_u64(
                self.material_mapped_bytes,
                declaration.material_mapped_bytes.get(),
                VmNativeTextBudgetDimension::MaterialMappedBytes,
            )?,
            metadata_bytes: checked_sub_u64(
                self.metadata_bytes,
                declaration.metadata_bytes.get(),
                VmNativeTextBudgetDimension::MetadataBytes,
            )?,
            retained_requested_bytes: checked_sub_u64(
                self.retained_requested_bytes,
                declaration.retained_requested_bytes.get(),
                VmNativeTextBudgetDimension::RetainedRequestedBytes,
            )?,
            transient_build_bytes: checked_sub_u64(
                self.transient_build_bytes,
                declaration.transient_build_bytes.get(),
                VmNativeTextBudgetDimension::TransientBuildBytes,
            )?,
            ..self
        })
    }

    /// Reserve actual retained control payload for a binding owner or its fixed directory.
    /// This reserves no text map, artifact entry, build permit or execution authority.
    ///
    /// # Errors
    /// Returns the existing typed metadata/retained limit or arithmetic refusal.
    pub fn reserve_binding_metadata(
        self,
        limits: VmNativeTextLimits,
        bytes: u64,
    ) -> Result<Self, VmNativeTextReservationError> {
        if bytes > limits.artifact.max_metadata_bytes.get() {
            return Err(VmNativeTextReservationError::ArtifactLimitExceeded {
                dimension: VmNativeTextBudgetDimension::MetadataBytes,
                requested: bytes,
                limit: limits.artifact.max_metadata_bytes.get(),
            });
        }
        let next = Self {
            metadata_bytes: checked_add_u64(
                self.metadata_bytes,
                bytes,
                VmNativeTextBudgetDimension::MetadataBytes,
            )?,
            retained_requested_bytes: checked_add_u64(
                self.retained_requested_bytes,
                bytes,
                VmNativeTextBudgetDimension::RetainedRequestedBytes,
            )?,
            ..self
        };
        check_aggregate(limits, next)?;
        Ok(next)
    }
    /// Release exactly the requested payload owned by a binding control reservation.
    ///
    /// # Errors
    /// Returns the existing typed arithmetic underflow refusal.
    pub fn release_binding_metadata(
        self,
        bytes: u64,
    ) -> Result<Self, VmNativeTextReservationError> {
        Ok(Self {
            metadata_bytes: checked_sub_u64(
                self.metadata_bytes,
                bytes,
                VmNativeTextBudgetDimension::MetadataBytes,
            )?,
            retained_requested_bytes: checked_sub_u64(
                self.retained_requested_bytes,
                bytes,
                VmNativeTextBudgetDimension::RetainedRequestedBytes,
            )?,
            ..self
        })
    }

    /// Release one retained artifact entry and its exact physical extents.
    ///
    /// # Errors
    ///
    /// Returns a typed underflow error if the retained entry is not reserved.
    pub fn release_retained(
        self,
        actual: VmNativeTextRetainedActual,
    ) -> Result<Self, VmNativeTextReservationError> {
        Ok(Self {
            entries: checked_sub_usize(self.entries, 1, VmNativeTextBudgetDimension::Entries)?,
            text_mapped_bytes: checked_sub_u64(
                self.text_mapped_bytes,
                actual.text_mapped_bytes,
                VmNativeTextBudgetDimension::TextMappedBytes,
            )?,
            material_mapped_bytes: checked_sub_u64(
                self.material_mapped_bytes,
                actual.material_mapped_bytes,
                VmNativeTextBudgetDimension::MaterialMappedBytes,
            )?,
            metadata_bytes: checked_sub_u64(
                self.metadata_bytes,
                actual.metadata_bytes,
                VmNativeTextBudgetDimension::MetadataBytes,
            )?,
            retained_requested_bytes: checked_sub_u64(
                self.retained_requested_bytes,
                actual.retained_requested_bytes,
                VmNativeTextBudgetDimension::RetainedRequestedBytes,
            )?,
            ..self
        })
    }

    /// Release one waiter reservation.
    ///
    /// # Errors
    ///
    /// Returns a typed underflow error when no waiter is reserved.
    pub fn release_joiner(self) -> Result<Self, VmNativeTextReservationError> {
        self.release_joiners(1)
    }

    /// Release a known set of waiter reservations during service close.
    ///
    /// # Errors
    ///
    /// Returns a typed underflow error when the service does not own every
    /// waiter reservation being detached into inert terminal receipts.
    pub fn release_joiners(self, count: usize) -> Result<Self, VmNativeTextReservationError> {
        Ok(Self {
            total_joiners: checked_sub_usize(
                self.total_joiners,
                count,
                VmNativeTextBudgetDimension::TotalJoiners,
            )?,
            ..self
        })
    }

    /// Release one terminal-outcome slot.
    ///
    /// # Errors
    ///
    /// Returns a typed underflow error when no outcome slot is reserved.
    pub fn release_terminal_outcome(self) -> Result<Self, VmNativeTextReservationError> {
        Ok(Self {
            terminal_outcomes: checked_sub_usize(
                self.terminal_outcomes,
                1,
                VmNativeTextBudgetDimension::TerminalOutcomes,
            )?,
            ..self
        })
    }

    /// Reserved entry slots.
    pub const fn entries(self) -> usize {
        self.entries
    }

    /// Reserved terminal-outcome slots.
    pub const fn terminal_outcomes(self) -> usize {
        self.terminal_outcomes
    }

    /// Reserved in-flight build slots.
    pub const fn inflight_builds(self) -> usize {
        self.inflight_builds
    }

    /// Reserved waiters across all in-flight builds.
    pub const fn total_joiners(self) -> usize {
        self.total_joiners
    }

    /// Reserved executable-text mapping bytes.
    pub const fn text_mapped_bytes(self) -> u64 {
        self.text_mapped_bytes
    }

    /// Reserved read-only material mapping bytes.
    pub const fn material_mapped_bytes(self) -> u64 {
        self.material_mapped_bytes
    }

    /// Reserved sealed metadata bytes.
    pub const fn metadata_bytes(self) -> u64 {
        self.metadata_bytes
    }

    /// Reserved retained requested bytes.
    pub const fn retained_requested_bytes(self) -> u64 {
        self.retained_requested_bytes
    }

    /// Reserved transient requested bytes.
    pub const fn transient_build_bytes(self) -> u64 {
        self.transient_build_bytes
    }
}

/// Invalid relationship between native-text capacity limits.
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
    /// The global joiner limit cannot be reached through admitted builds.
    #[error(
        "native-text total joiner capacity {max_total_joiners} exceeds reachable capacity {max_reachable_joiners}"
    )]
    TotalJoinersExceedReachable {
        /// Configured VM-wide joiner capacity.
        max_total_joiners: NonZeroUsize,
        /// Checked product of in-flight builds and joiners per build.
        max_reachable_joiners: usize,
    },
    /// Limit arithmetic overflowed before a relationship could be checked.
    #[error("native-text limit arithmetic overflows at {dimension:?}")]
    LimitArithmeticOverflow {
        /// Dimension whose limit arithmetic overflowed.
        dimension: VmNativeTextBudgetDimension,
    },
    /// Retained total differs from its physical component sum.
    #[error(
        "native-text retained limit {retained_requested_bytes} differs from component sum {component_sum}"
    )]
    RetainedComponentsMismatch {
        /// Configured retained requested-byte limit.
        retained_requested_bytes: NonZeroU64,
        /// Checked text, material, and metadata sum.
        component_sum: u64,
    },
    /// Transient bytes cannot contain the serialized object reservation.
    #[error(
        "native-text transient limit {transient_build_bytes} is below object limit {object_bytes}"
    )]
    TransientBelowObject {
        /// Configured transient requested-byte limit.
        transient_build_bytes: NonZeroU64,
        /// Configured serialized object-byte limit.
        object_bytes: NonZeroU64,
    },
    /// A per-artifact limit cannot fit the aggregate VM-local ceiling.
    #[error(
        "native-text artifact limit {artifact_limit} exceeds {dimension:?} aggregate limit {aggregate_limit}"
    )]
    ArtifactExceedsAggregate {
        /// Dimension whose nested limit relationship is invalid.
        dimension: VmNativeTextBudgetDimension,
        /// Per-artifact limit.
        artifact_limit: u64,
        /// Aggregate VM-local limit.
        aggregate_limit: u64,
    },
}

/// Why an aggregate reservation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VmNativeTextReservationError {
    /// Checked reservation arithmetic overflowed.
    #[error("native-text reservation arithmetic overflows at {dimension:?}")]
    ArithmeticOverflow {
        /// Dimension whose addition overflowed.
        dimension: VmNativeTextBudgetDimension,
    },
    /// A store transition tried to release capacity it did not own.
    #[error("native-text reservation arithmetic underflows at {dimension:?}")]
    ArithmeticUnderflow {
        /// Dimension whose subtraction underflowed.
        dimension: VmNativeTextBudgetDimension,
    },
    /// One declaration exceeded its per-artifact limit.
    #[error("native-text declaration {requested} exceeds {dimension:?} artifact limit {limit}")]
    ArtifactLimitExceeded {
        /// Refused dimension.
        dimension: VmNativeTextBudgetDimension,
        /// Requested bytes.
        requested: u64,
        /// Selected per-artifact limit.
        limit: u64,
    },
    /// Aggregate reserved work exceeded the selected VM-local limit.
    #[error("native-text aggregate reservation {requested} exceeds {dimension:?} limit {limit}")]
    AggregateLimitExceeded {
        /// Refused dimension.
        dimension: VmNativeTextBudgetDimension,
        /// Requested count or bytes.
        requested: u64,
        /// Selected aggregate count or byte limit.
        limit: u64,
    },
}

fn checked_add_usize(
    left: usize,
    right: usize,
    dimension: VmNativeTextBudgetDimension,
) -> Result<usize, VmNativeTextReservationError> {
    left.checked_add(right)
        .ok_or(VmNativeTextReservationError::ArithmeticOverflow { dimension })
}

fn checked_add_u64(
    left: u64,
    right: u64,
    dimension: VmNativeTextBudgetDimension,
) -> Result<u64, VmNativeTextReservationError> {
    left.checked_add(right)
        .ok_or(VmNativeTextReservationError::ArithmeticOverflow { dimension })
}

fn checked_sub_usize(
    left: usize,
    right: usize,
    dimension: VmNativeTextBudgetDimension,
) -> Result<usize, VmNativeTextReservationError> {
    left.checked_sub(right)
        .ok_or(VmNativeTextReservationError::ArithmeticUnderflow { dimension })
}

fn checked_sub_u64(
    left: u64,
    right: u64,
    dimension: VmNativeTextBudgetDimension,
) -> Result<u64, VmNativeTextReservationError> {
    left.checked_sub(right)
        .ok_or(VmNativeTextReservationError::ArithmeticUnderflow { dimension })
}

fn replace_declared_with_actual(
    total: u64,
    declared: u64,
    actual: u64,
    dimension: VmNativeTextBudgetDimension,
) -> Result<u64, VmNativeTextReservationError> {
    checked_sub_u64(total, declared, dimension)?
        .checked_add(actual)
        .ok_or(VmNativeTextReservationError::ArithmeticOverflow { dimension })
}

fn check_actual_against_declaration(
    declaration: VmNativeTextPrebuildDeclaration,
    actual: VmNativeTextRetainedActual,
) -> Result<(), VmNativeTextReservationError> {
    let dimensions = [
        (
            VmNativeTextBudgetDimension::TextMappedBytes,
            actual.text_mapped_bytes,
            declaration.text_mapped_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::MaterialMappedBytes,
            actual.material_mapped_bytes,
            declaration.material_mapped_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::MetadataBytes,
            actual.metadata_bytes,
            declaration.metadata_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::RetainedRequestedBytes,
            actual.retained_requested_bytes,
            declaration.retained_requested_bytes.get(),
        ),
    ];
    for (dimension, requested, limit) in dimensions {
        if requested > limit {
            return Err(VmNativeTextReservationError::ArtifactLimitExceeded {
                dimension,
                requested,
                limit,
            });
        }
    }
    Ok(())
}

fn usize_as_u64(
    value: usize,
    dimension: VmNativeTextBudgetDimension,
) -> Result<u64, VmNativeTextReservationError> {
    u64::try_from(value).map_err(|_| VmNativeTextReservationError::ArithmeticOverflow { dimension })
}

fn check_declaration(
    limits: VmNativeTextArtifactLimits,
    declaration: VmNativeTextPrebuildDeclaration,
) -> Result<(), VmNativeTextReservationError> {
    let dimensions = [
        (
            VmNativeTextBudgetDimension::ObjectBytes,
            declaration.object_bytes.get(),
            limits.max_object_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::TextMappedBytes,
            declaration.text_mapped_bytes.get(),
            limits.max_text_mapped_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::MaterialMappedBytes,
            declaration.material_mapped_bytes.get(),
            limits.max_material_mapped_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::MetadataBytes,
            declaration.metadata_bytes.get(),
            limits.max_metadata_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::RetainedRequestedBytes,
            declaration.retained_requested_bytes.get(),
            limits.max_retained_requested_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::TransientBuildBytes,
            declaration.transient_build_bytes.get(),
            limits.max_transient_build_bytes.get(),
        ),
    ];
    for (dimension, requested, limit) in dimensions {
        if requested > limit {
            return Err(VmNativeTextReservationError::ArtifactLimitExceeded {
                dimension,
                requested,
                limit,
            });
        }
    }
    Ok(())
}

fn check_aggregate(
    limits: VmNativeTextLimits,
    reservation: VmNativeTextReservation,
) -> Result<(), VmNativeTextReservationError> {
    let capacity = limits.capacity;
    let memory = limits.memory;
    let dimensions = [
        (
            VmNativeTextBudgetDimension::Entries,
            usize_as_u64(reservation.entries, VmNativeTextBudgetDimension::Entries)?,
            usize_as_u64(
                capacity.max_entries.get(),
                VmNativeTextBudgetDimension::Entries,
            )?,
        ),
        (
            VmNativeTextBudgetDimension::TerminalOutcomes,
            usize_as_u64(
                reservation.terminal_outcomes,
                VmNativeTextBudgetDimension::TerminalOutcomes,
            )?,
            usize_as_u64(
                capacity.max_terminal_outcomes.get(),
                VmNativeTextBudgetDimension::TerminalOutcomes,
            )?,
        ),
        (
            VmNativeTextBudgetDimension::InflightBuilds,
            usize_as_u64(
                reservation.inflight_builds,
                VmNativeTextBudgetDimension::InflightBuilds,
            )?,
            usize_as_u64(
                capacity.max_inflight_builds.get(),
                VmNativeTextBudgetDimension::InflightBuilds,
            )?,
        ),
        (
            VmNativeTextBudgetDimension::TotalJoiners,
            usize_as_u64(
                reservation.total_joiners,
                VmNativeTextBudgetDimension::TotalJoiners,
            )?,
            usize_as_u64(
                capacity.max_total_joiners.get(),
                VmNativeTextBudgetDimension::TotalJoiners,
            )?,
        ),
        (
            VmNativeTextBudgetDimension::TextMappedBytes,
            reservation.text_mapped_bytes,
            memory.max_text_mapped_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::MaterialMappedBytes,
            reservation.material_mapped_bytes,
            memory.max_material_mapped_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::MetadataBytes,
            reservation.metadata_bytes,
            memory.max_metadata_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::RetainedRequestedBytes,
            reservation.retained_requested_bytes,
            memory.max_retained_requested_bytes.get(),
        ),
        (
            VmNativeTextBudgetDimension::TransientBuildBytes,
            reservation.transient_build_bytes,
            memory.max_transient_build_bytes.get(),
        ),
    ];
    for (dimension, requested, limit) in dimensions {
        if requested > limit {
            return Err(VmNativeTextReservationError::AggregateLimitExceeded {
                dimension,
                requested,
                limit,
            });
        }
    }
    Ok(())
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

/// Require the retained ceiling to equal the sum of its three components.
fn check_retained_component_sum(
    max_text_mapped_bytes: NonZeroU64,
    max_material_mapped_bytes: NonZeroU64,
    max_metadata_bytes: NonZeroU64,
    max_retained_requested_bytes: NonZeroU64,
) -> Result<(), VmNativeTextLimitError> {
    let retained = max_text_mapped_bytes
        .get()
        .checked_add(max_material_mapped_bytes.get())
        .and_then(|value| value.checked_add(max_metadata_bytes.get()))
        .ok_or(VmNativeTextLimitError::LimitArithmeticOverflow {
            dimension: VmNativeTextBudgetDimension::RetainedRequestedBytes,
        })?;
    if retained != max_retained_requested_bytes.get() {
        return Err(VmNativeTextLimitError::RetainedComponentsMismatch {
            retained_requested_bytes: max_retained_requested_bytes,
            component_sum: retained,
        });
    }
    Ok(())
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
    fn binding_metadata_is_bounded_and_released_without_an_artifact_entry() {
        let limits = VmNativeTextLimits::production();
        let empty = VmNativeTextReservation::empty();
        let reserved = empty
            .reserve_binding_metadata(limits, 96)
            .expect("exact control payload fits");
        assert_eq!(reserved.entries(), 0);
        assert_eq!(reserved.metadata_bytes(), 96);
        assert_eq!(reserved.retained_requested_bytes(), 96);
        assert_eq!(
            reserved
                .release_binding_metadata(96)
                .expect("exact release"),
            empty
        );
        assert!(
            empty
                .reserve_binding_metadata(limits, limits.artifact().max_metadata_bytes().get() + 1)
                .is_err()
        );
        assert!(empty.release_binding_metadata(1).is_err());
    }

    #[test]
    fn finalization_joins_actual_scheduler_facts_and_selected_limits() {
        let input = input("29", "otp", archives(1), live_features("unsafe-jit"));
        let plan = input
            .finalize(
                BTreeSet::from(["clock".to_owned()]),
                Fingerprint::new([2; 32]),
                Fingerprint::new([3; 32]),
            )
            .expect("exact facts finalize");

        assert_eq!(plan.runtime(), &expected());
        assert_eq!(plan.limits(), VmNativeTextLimits::production());
    }

    #[test]
    fn live_runtime_plan_joins_actual_facts_without_a_generated_expectation() {
        let partial = PartialRuntimeIdentity::new(
            "29",
            "otp",
            archives(1),
            live_features("execution-word-jit"),
        );
        let plan = VmNativeTextPlanInput::from_runtime(partial.clone())
            .finalize(
                BTreeSet::from(["clock".to_owned()]),
                Fingerprint::new([2; 32]),
                Fingerprint::new([3; 32]),
            )
            .expect("actual assembled facts finalize");
        assert_eq!(
            plan.runtime(),
            &partial.finalize(
                BTreeSet::from(["clock".to_owned()]),
                Fingerprint::new([2; 32]),
                Fingerprint::new([3; 32])
            )
        );
        assert_eq!(plan.limits(), VmNativeTextLimits::production());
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
        let three = NonZeroUsize::new(3).expect("nonzero");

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
        assert_eq!(
            VmNativeTextCapacityLimits::new(two, one, two, three, one),
            Err(VmNativeTextLimitError::TotalJoinersExceedReachable {
                max_total_joiners: three,
                max_reachable_joiners: 2,
            })
        );

        let max = NonZeroUsize::new(usize::MAX).expect("nonzero");
        assert_eq!(
            VmNativeTextCapacityLimits::new(max, one, max, max, max),
            Err(VmNativeTextLimitError::LimitArithmeticOverflow {
                dimension: VmNativeTextBudgetDimension::TotalJoiners,
            })
        );
    }

    #[test]
    fn production_envelope_matches_the_evidence_backed_policy() {
        let limits = VmNativeTextLimits::production();
        let capacity = limits.capacity();
        let artifact = limits.artifact();
        let memory = limits.memory();

        assert_eq!(capacity.max_entries().get(), 2_048);
        assert_eq!(capacity.max_terminal_outcomes().get(), 2_048);
        assert_eq!(capacity.max_inflight_builds().get(), 8);
        assert_eq!(capacity.max_total_joiners().get(), 1_024);
        assert_eq!(capacity.max_joiners_per_build().get(), 128);
        assert_eq!(
            capacity.max_total_joiners().get(),
            capacity.max_inflight_builds().get() * capacity.max_joiners_per_build().get()
        );
        assert_eq!(artifact.max_object_bytes().get(), 4 * MIB);
        assert_eq!(artifact.max_text_mapped_bytes().get(), 2 * MIB);
        assert_eq!(artifact.max_material_mapped_bytes().get(), MIB);
        assert_eq!(artifact.max_metadata_bytes().get(), MIB);
        assert_eq!(artifact.max_retained_requested_bytes().get(), 4 * MIB);
        assert_eq!(artifact.max_transient_build_bytes().get(), 8 * MIB);
        assert_eq!(memory.max_retained_requested_bytes().get(), 32 * MIB);
        assert_eq!(memory.max_text_mapped_bytes().get(), 16 * MIB);
        assert_eq!(memory.max_material_mapped_bytes().get(), 8 * MIB);
        assert_eq!(memory.max_metadata_bytes().get(), 8 * MIB);
        assert_eq!(memory.max_transient_build_bytes().get(), 64 * MIB);
    }

    #[test]
    fn eight_maximum_prebuilds_fill_reachable_aggregate_caps_without_allocating() {
        let limits = VmNativeTextLimits::production();
        let declaration = limits.artifact().prebuild_declaration();
        let mut reservation = VmNativeTextReservation::empty();
        for _ in 0..8 {
            reservation = reservation
                .reserve_prebuild(limits, declaration, 128)
                .expect("selected concurrent declaration fits");
        }

        assert_eq!(reservation.entries(), 8);
        assert_eq!(reservation.terminal_outcomes(), 0);
        assert_eq!(reservation.inflight_builds(), 8);
        assert_eq!(reservation.total_joiners(), 1_024);
        assert_eq!(reservation.text_mapped_bytes(), 16 * MIB);
        assert_eq!(reservation.material_mapped_bytes(), 8 * MIB);
        assert_eq!(reservation.metadata_bytes(), 8 * MIB);
        assert_eq!(reservation.retained_requested_bytes(), 32 * MIB);
        assert_eq!(reservation.transient_build_bytes(), 64 * MIB);
        assert_eq!(
            reservation.reserve_joiner(
                limits,
                NonZeroUsize::new(129).expect("nonzero joiner population"),
            ),
            Err(VmNativeTextReservationError::AggregateLimitExceeded {
                dimension: VmNativeTextBudgetDimension::TotalJoiners,
                requested: 1_025,
                limit: 1_024,
            })
        );
        assert_eq!(
            reservation.reserve_prebuild(limits, declaration, 128),
            Err(VmNativeTextReservationError::AggregateLimitExceeded {
                dimension: VmNativeTextBudgetDimension::InflightBuilds,
                requested: 9,
                limit: 8,
            })
        );
    }

    #[test]
    fn reservation_arithmetic_overflow_fails_before_limit_comparison() {
        let limits = VmNativeTextLimits::production();
        let declaration = limits.artifact().prebuild_declaration();
        let reservation = VmNativeTextReservation {
            transient_build_bytes: u64::MAX,
            ..VmNativeTextReservation::empty()
        };

        assert_eq!(
            reservation.reserve_prebuild(limits, declaration, 0),
            Err(VmNativeTextReservationError::ArithmeticOverflow {
                dimension: VmNativeTextBudgetDimension::TransientBuildBytes,
            })
        );
    }

    #[test]
    fn invalid_nested_byte_relationships_are_rejected() {
        let mib = NonZeroU64::new(MIB).expect("nonzero");
        let two_mib = NonZeroU64::new(2 * MIB).expect("nonzero");
        let three_mib = NonZeroU64::new(3 * MIB).expect("nonzero");

        assert_eq!(
            VmNativeTextArtifactLimits::new(two_mib, mib, mib, mib, two_mib, two_mib),
            Err(VmNativeTextLimitError::RetainedComponentsMismatch {
                retained_requested_bytes: two_mib,
                component_sum: 3 * MIB,
            })
        );
        assert_eq!(
            VmNativeTextArtifactLimits::new(three_mib, mib, mib, mib, three_mib, two_mib),
            Err(VmNativeTextLimitError::TransientBelowObject {
                transient_build_bytes: two_mib,
                object_bytes: three_mib,
            })
        );

        let limits = VmNativeTextLimits::production();
        let too_small_memory = VmNativeTextMemoryLimits::new(
            three_mib,
            mib,
            mib,
            mib,
            NonZeroU64::new(8 * MIB).expect("nonzero"),
        )
        .expect("component sum is exact");
        assert_eq!(
            VmNativeTextLimits::new(limits.capacity(), limits.artifact(), too_small_memory),
            Err(VmNativeTextLimitError::ArtifactExceedsAggregate {
                dimension: VmNativeTextBudgetDimension::TextMappedBytes,
                artifact_limit: 2 * MIB,
                aggregate_limit: MIB,
            })
        );
    }

    #[test]
    fn terminal_and_declaration_refusals_are_typed() {
        let limits = VmNativeTextLimits::production();
        let mut reservation = VmNativeTextReservation::empty();
        for _ in 0..limits.capacity().max_terminal_outcomes().get() {
            reservation = reservation
                .reserve_terminal_outcome(limits)
                .expect("terminal slot fits");
        }
        assert_eq!(reservation.terminal_outcomes(), 2_048);
        assert_eq!(
            reservation.reserve_terminal_outcome(limits),
            Err(VmNativeTextReservationError::AggregateLimitExceeded {
                dimension: VmNativeTextBudgetDimension::TerminalOutcomes,
                requested: 2_049,
                limit: 2_048,
            })
        );

        let artifact = limits.artifact();
        let declaration = VmNativeTextPrebuildDeclaration {
            object_bytes: NonZeroU64::new(artifact.max_object_bytes().get() + 1).expect("nonzero"),
            ..artifact.prebuild_declaration()
        };
        assert_eq!(
            VmNativeTextReservation::empty().reserve_prebuild(limits, declaration, 0),
            Err(VmNativeTextReservationError::ArtifactLimitExceeded {
                dimension: VmNativeTextBudgetDimension::ObjectBytes,
                requested: 4 * MIB + 1,
                limit: 4 * MIB,
            })
        );
        assert_eq!(
            VmNativeTextReservation::empty().reserve_joiner(
                limits,
                NonZeroUsize::new(129).expect("nonzero joiner population"),
            ),
            Err(VmNativeTextReservationError::AggregateLimitExceeded {
                dimension: VmNativeTextBudgetDimension::JoinersPerBuild,
                requested: 129,
                limit: 128,
            })
        );
    }
}
