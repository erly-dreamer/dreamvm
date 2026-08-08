//! Safe, shadow-only RA-7 code-lifetime protocol tournament.
//!
//! This module has no production call site. It compares explicit immutable
//! text and VM-generation binding authorities without compiling, publishing,
//! or executing native code. Its one-VM mutex and `Arc` layout is deliberately
//! unselected shadow machinery, not a proposed production synchronization
//! design.

#![forbid(unsafe_code)]
#![allow(missing_docs)]
// The public surface is feature-gated experiment vocabulary rather than a
// supported crate API. Method-level errors and move-only invariants are
// documented together in the experiment contract.
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

use core::fmt;
use core::mem::size_of;
use std::num::NonZeroU64;

use dreamvm_native_code::{
    Fingerprint, NativeEmissionRecipe, NativeFunctionIdentity, NativeFunctionRole,
    PersistentArtifactKey,
};
use thiserror::Error;

#[cfg(feature = "code-lifetime-tournament-loom")]
use loom::sync::{Arc, Mutex, MutexGuard};
#[cfg(not(feature = "code-lifetime-tournament-loom"))]
use std::sync::{Arc, Mutex, MutexGuard};

mod compact_density;
mod compact_publication;

pub use compact_density::{
    CompactAuthorityAccountedRetainedStateBounds, CompactAuthorityAccountedRetainedStateCandidate,
    CompactAuthorityAccountedRetainedStateCandidatePacket,
    CompactAuthorityAccountedRetainedStateCounts, CompactAuthorityAccountedRetainedStateError,
    CompactAuthorityAccountedRetainedStateExcluded,
    CompactAuthorityAccountedRetainedStateHolderBytes, CompactAuthorityAccountedRetainedStatePhase,
    CompactAuthorityAccountedRetainedStatePhaseEvidence,
    CompactAuthorityAccountedRetainedStatePopulation, CompactAuthorityAccountedRetainedStateRow,
    CompactAuthorityAccountedRetainedStateSharedBytes,
    CompactAuthorityAccountedRetainedStateTournamentPacket,
    CompactAuthorityAccountedRetainedStateTrace,
    MAX_COMPACT_AUTHORITY_ACCOUNTED_RETAINED_STATE_POPULATIONS,
    capture_compact_authority_accounted_retained_state_tournament,
};

pub use compact_publication::{
    Compact16ActiveLease, Compact16BindingRef, Compact16CodeBindingTable,
    Compact16ExactGenerationLease, Compact16ExitLease, Compact16PublicationToken,
    Compact16StatepointLease, Compact16SuspendedLease, Compact16TokenPolicy, CompactActiveLease,
    CompactAuthorityMemoryLayout, CompactAuthorityMemorySnapshot,
    CompactAuthorityMemoryUnavailable, CompactBindingRef, CompactCodeBindingTable,
    CompactExactGenerationLease, CompactExitLease, CompactHolderLedger, CompactPublicationToken,
    CompactRetainedAuthorityMemorySnapshot, CompactRouteEpochState, CompactSharedMemorySnapshot,
    CompactStateLedger, CompactStatepointLease, CompactSuspendedLease, CompactTableLimits,
    CompactTableSnapshot, CompactTokenError, CompactTokenPolicy, Heap8ActiveLease, Heap8BindingRef,
    Heap8CodeBindingTable, Heap8ExactGenerationLease, Heap8ExitLease, Heap8PublicationToken,
    Heap8StatepointLease, Heap8SuspendedLease, Heap8TokenPolicy, Wide24ActiveLease,
    Wide24BindingRef, Wide24CodeBindingTable, Wide24ExactGenerationLease, Wide24ExitLease,
    Wide24PublicationToken, Wide24StatepointLease, Wide24SuspendedLease, Wide24TokenPolicy,
};

pub const CURRENT_JIT_COMPILER_ARENA_VIRTUAL_RESERVE_BYTES: u64 = 1 << 30;
pub const MAX_SHAREABLE_ARTIFACT_KEY_BYTES: usize = 256 * 1024;
pub const MAX_SHAREABLE_DEFINITIONS: usize = 16 * 1024;
pub const MAX_DIRECT_DEPENDENCIES_PER_DEFINITION: usize = 16 * 1024;
pub const MAX_RECIPE_MEMBERS_PER_DEFINITION: usize = 16 * 1024;
pub const MAX_STABLE_TRAMPOLINE_SYMBOL_BYTES: usize = 4 * 1024;
pub const MAX_REJECTED_DIRECT_TARGET_BYTES: usize = 4 * 1024;

macro_rules! counter_add {
    ($counters:expr, $field:ident, $amount:expr) => {{
        let counters = &mut $counters;
        let amount: u64 = $amount;
        if let Some(next) = counters.$field.checked_add(amount) {
            counters.$field = next;
        } else {
            counters.$field = u64::MAX;
            counters.saturated = true;
        }
    }};
}

macro_rules! counter_inc {
    ($counters:expr, $field:ident) => {
        counter_add!($counters, $field, 1_u64)
    };
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("code-lifetime shadow mutex poisoned")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextStoreId(NonZeroU64);

impl TextStoreId {
    pub const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VmDomainId(NonZeroU64);

impl VmDomainId {
    pub const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(NonZeroU64);

impl ModuleId {
    pub const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleGeneration(NonZeroU64);

impl ModuleGeneration {
    pub const fn new(value: NonZeroU64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BindingTableId {
    pub vm: VmDomainId,
    pub instance: NonZeroU64,
}

impl BindingTableId {
    pub const fn new(vm: VmDomainId, instance: NonZeroU64) -> Self {
        Self { vm, instance }
    }
}

struct BindingTableOwner {
    public_id: BindingTableId,
}

#[derive(Clone)]
struct BindingTableProvenance(Arc<BindingTableOwner>);

impl BindingTableProvenance {
    fn mint(public_id: BindingTableId) -> Self {
        Self(Arc::new(BindingTableOwner { public_id }))
    }

    fn public_id(&self) -> BindingTableId {
        self.0.public_id
    }
}

impl fmt::Debug for BindingTableProvenance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BindingTableProvenance")
            .field("public_id", &self.public_id())
            .finish_non_exhaustive()
    }
}

impl PartialEq for BindingTableProvenance {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for BindingTableProvenance {}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StableRuntimeTrampoline {
    symbol: Box<str>,
    abi: Fingerprint,
}

impl StableRuntimeTrampoline {
    pub fn new(
        symbol: impl Into<String>,
        abi: Fingerprint,
    ) -> Result<Self, ShareableTextIdentityError> {
        let symbol = symbol.into();
        if symbol.is_empty() {
            return Err(ShareableTextIdentityError::EmptyStableTrampoline);
        }
        if symbol.len() > MAX_STABLE_TRAMPOLINE_SYMBOL_BYTES {
            return Err(ShareableTextIdentityError::StableTrampolineTooLong {
                actual: symbol.len(),
                maximum: MAX_STABLE_TRAMPOLINE_SYMBOL_BYTES,
            });
        }
        Ok(Self {
            symbol: symbol.into_boxed_str(),
            abi,
        })
    }

    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    pub const fn abi(&self) -> Fingerprint {
        self.abi
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DirectTextDependency {
    LocalDefinition(NativeFunctionIdentity),
    StableRuntimeTrampoline(StableRuntimeTrampoline),
    VmLocalDirectTarget(String),
    UnknownDirectTarget(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalDefinitionClosure {
    definition: NativeFunctionIdentity,
    recipe: NativeEmissionRecipe,
    dependencies: Box<[DirectTextDependency]>,
}

impl CanonicalDefinitionClosure {
    pub fn try_new(
        definition: NativeFunctionIdentity,
        mut recipe: NativeEmissionRecipe,
        dependencies: Vec<DirectTextDependency>,
    ) -> Result<Self, ShareableTextIdentityError> {
        if dependencies.len() > MAX_DIRECT_DEPENDENCIES_PER_DEFINITION {
            return Err(ShareableTextIdentityError::TooManyDirectDependencies {
                definition,
                actual: dependencies.len(),
                maximum: MAX_DIRECT_DEPENDENCIES_PER_DEFINITION,
            });
        }
        if let Some(actual) = dependencies.iter().find_map(|dependency| match dependency {
            DirectTextDependency::VmLocalDirectTarget(target)
            | DirectTextDependency::UnknownDirectTarget(target)
                if target.len() > MAX_REJECTED_DIRECT_TARGET_BYTES =>
            {
                Some(target.len())
            }
            DirectTextDependency::LocalDefinition(_)
            | DirectTextDependency::StableRuntimeTrampoline(_)
            | DirectTextDependency::VmLocalDirectTarget(_)
            | DirectTextDependency::UnknownDirectTarget(_) => None,
        }) {
            return Err(ShareableTextIdentityError::DirectTargetTooLong {
                definition,
                actual,
                maximum: MAX_REJECTED_DIRECT_TARGET_BYTES,
            });
        }
        normalize_recipe_storage(definition, &mut recipe)?;
        validate_recipe(definition, &recipe)?;
        if dependencies.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(ShareableTextIdentityError::NonCanonicalDependencies { definition });
        }
        for dependency in &dependencies {
            match dependency {
                DirectTextDependency::VmLocalDirectTarget(target) => {
                    return Err(ShareableTextIdentityError::VmLocalDirectTarget {
                        definition,
                        target: target.clone(),
                    });
                }
                DirectTextDependency::UnknownDirectTarget(target) => {
                    return Err(ShareableTextIdentityError::UnknownDirectTarget {
                        definition,
                        target: target.clone(),
                    });
                }
                DirectTextDependency::LocalDefinition(_)
                | DirectTextDependency::StableRuntimeTrampoline(_) => {}
            }
        }
        if let Some(target) = recipe_visible_local_target(&recipe)
            && dependencies
                .binary_search(&DirectTextDependency::LocalDefinition(target))
                .is_err()
        {
            return Err(ShareableTextIdentityError::MissingRecipeDependency { definition, target });
        }
        Ok(Self {
            definition,
            recipe,
            dependencies: dependencies.into_boxed_slice(),
        })
    }

    pub const fn definition(&self) -> NativeFunctionIdentity {
        self.definition
    }

    pub const fn recipe(&self) -> &NativeEmissionRecipe {
        &self.recipe
    }

    pub fn dependencies(&self) -> &[DirectTextDependency] {
        &self.dependencies
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareableTextIdentity {
    canonical_artifact_key: Box<[u8]>,
    definitions: Box<[CanonicalDefinitionClosure]>,
}

impl ShareableTextIdentity {
    pub fn try_new(
        artifact: PersistentArtifactKey,
        definitions: Vec<CanonicalDefinitionClosure>,
    ) -> Result<Self, ShareableTextIdentityError> {
        if definitions.is_empty() {
            return Err(ShareableTextIdentityError::EmptyDefinitionClosure);
        }
        if definitions.len() > MAX_SHAREABLE_DEFINITIONS {
            return Err(ShareableTextIdentityError::TooManyDefinitions {
                actual: definitions.len(),
                maximum: MAX_SHAREABLE_DEFINITIONS,
            });
        }
        if definitions
            .windows(2)
            .any(|pair| pair[0].definition >= pair[1].definition)
        {
            return Err(ShareableTextIdentityError::NonCanonicalDefinitions);
        }
        for closure in &definitions {
            for dependency in &closure.dependencies {
                if let DirectTextDependency::LocalDefinition(target) = dependency
                    && definitions
                        .binary_search_by_key(target, |candidate| candidate.definition)
                        .is_err()
                {
                    return Err(ShareableTextIdentityError::OpenLocalDefinition {
                        definition: closure.definition,
                        target: *target,
                    });
                }
            }
        }
        let canonical_artifact_key = artifact.canonical_bytes();
        if canonical_artifact_key.len() > MAX_SHAREABLE_ARTIFACT_KEY_BYTES {
            return Err(ShareableTextIdentityError::ArtifactKeyTooLarge {
                actual: canonical_artifact_key.len(),
                maximum: MAX_SHAREABLE_ARTIFACT_KEY_BYTES,
            });
        }
        Ok(Self {
            canonical_artifact_key: canonical_artifact_key.into_boxed_slice(),
            definitions: definitions.into_boxed_slice(),
        })
    }

    pub fn artifact_key_bytes(&self) -> &[u8] {
        &self.canonical_artifact_key
    }

    pub fn definitions(&self) -> &[CanonicalDefinitionClosure] {
        &self.definitions
    }

    fn owned_heap_bytes(&self) -> u64 {
        let artifact_storage = self.canonical_artifact_key.len();
        let definition_storage = self
            .definitions
            .len()
            .saturating_mul(size_of::<CanonicalDefinitionClosure>());
        let dependency_storage = self
            .definitions
            .iter()
            .map(|definition| {
                definition
                    .dependencies
                    .len()
                    .saturating_mul(size_of::<DirectTextDependency>())
            })
            .sum::<usize>();
        let recipe_storage = self
            .definitions
            .iter()
            .map(|definition| match &definition.recipe {
                NativeEmissionRecipe::RecursionBody { members, .. }
                | NativeEmissionRecipe::FusedCall { members, .. }
                | NativeEmissionRecipe::FusedSharedBody { members }
                | NativeEmissionRecipe::FusedTail { members, .. } => {
                    members.capacity().saturating_mul(size_of::<u32>())
                }
                NativeEmissionRecipe::Ordinary { .. }
                | NativeEmissionRecipe::ListFilterRemNeZero { .. }
                | NativeEmissionRecipe::TailEntryWrapper { .. }
                | NativeEmissionRecipe::FusedEntryWrapper { .. } => 0,
            })
            .sum::<usize>();
        let trampoline_storage = self
            .definitions
            .iter()
            .flat_map(|definition| &definition.dependencies)
            .map(|dependency| match dependency {
                DirectTextDependency::StableRuntimeTrampoline(trampoline) => {
                    trampoline.symbol.len()
                }
                DirectTextDependency::LocalDefinition(_) => 0,
                DirectTextDependency::VmLocalDirectTarget(target)
                | DirectTextDependency::UnknownDirectTarget(target) => target.capacity(),
            })
            .sum::<usize>();
        u64::try_from(
            artifact_storage
                .saturating_add(definition_storage)
                .saturating_add(dependency_storage)
                .saturating_add(recipe_storage)
                .saturating_add(trampoline_storage),
        )
        .unwrap_or(u64::MAX)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ShareableTextIdentityError {
    #[error("shareable text must contain at least one definition")]
    EmptyDefinitionClosure,
    #[error("definition closure must be strictly ordered and unique")]
    NonCanonicalDefinitions,
    #[error("definition {definition:?} has a noncanonical dependency order")]
    NonCanonicalDependencies { definition: NativeFunctionIdentity },
    #[error("definition {definition:?} has noncanonical recipe identity")]
    NonCanonicalRecipe { definition: NativeFunctionIdentity },
    #[error("shareable artifact key uses {actual} bytes, maximum is {maximum}")]
    ArtifactKeyTooLarge { actual: usize, maximum: usize },
    #[error("shareable closure has {actual} definitions, maximum is {maximum}")]
    TooManyDefinitions { actual: usize, maximum: usize },
    #[error("definition {definition:?} has {actual} direct dependencies, maximum is {maximum}")]
    TooManyDirectDependencies {
        definition: NativeFunctionIdentity,
        actual: usize,
        maximum: usize,
    },
    #[error("definition {definition:?} has {actual} recipe members, maximum is {maximum}")]
    TooManyRecipeMembers {
        definition: NativeFunctionIdentity,
        actual: usize,
        maximum: usize,
    },
    #[error(
        "definition {definition:?} direct-target text uses {actual} bytes, maximum is {maximum}"
    )]
    DirectTargetTooLong {
        definition: NativeFunctionIdentity,
        actual: usize,
        maximum: usize,
    },
    #[error("definition {definition:?} recipe target {target:?} is absent from dependencies")]
    MissingRecipeDependency {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("definition {definition:?} names local target {target:?} outside the closure")]
    OpenLocalDefinition {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error("definition {definition:?} embeds VM-local target `{target}`")]
    VmLocalDirectTarget {
        definition: NativeFunctionIdentity,
        target: String,
    },
    #[error("definition {definition:?} has unproven direct target `{target}`")]
    UnknownDirectTarget {
        definition: NativeFunctionIdentity,
        target: String,
    },
    #[error("stable runtime trampoline symbol cannot be empty")]
    EmptyStableTrampoline,
    #[error("stable runtime trampoline symbol uses {actual} bytes, maximum is {maximum}")]
    StableTrampolineTooLong { actual: usize, maximum: usize },
}

fn normalize_recipe_storage(
    definition: NativeFunctionIdentity,
    recipe: &mut NativeEmissionRecipe,
) -> Result<(), ShareableTextIdentityError> {
    let members = match recipe {
        NativeEmissionRecipe::RecursionBody { members, .. }
        | NativeEmissionRecipe::FusedCall { members, .. }
        | NativeEmissionRecipe::FusedSharedBody { members }
        | NativeEmissionRecipe::FusedTail { members, .. } => Some(members),
        NativeEmissionRecipe::Ordinary { .. }
        | NativeEmissionRecipe::ListFilterRemNeZero { .. }
        | NativeEmissionRecipe::TailEntryWrapper { .. }
        | NativeEmissionRecipe::FusedEntryWrapper { .. } => None,
    };
    if let Some(members) = members {
        if members.len() > MAX_RECIPE_MEMBERS_PER_DEFINITION {
            return Err(ShareableTextIdentityError::TooManyRecipeMembers {
                definition,
                actual: members.len(),
                maximum: MAX_RECIPE_MEMBERS_PER_DEFINITION,
            });
        }
        members.shrink_to_fit();
    }
    Ok(())
}

fn recipe_visible_local_target(recipe: &NativeEmissionRecipe) -> Option<NativeFunctionIdentity> {
    match recipe {
        NativeEmissionRecipe::TailEntryWrapper { body }
        | NativeEmissionRecipe::FusedEntryWrapper { body, .. } => Some(*body),
        NativeEmissionRecipe::Ordinary { .. }
        | NativeEmissionRecipe::ListFilterRemNeZero { .. }
        | NativeEmissionRecipe::RecursionBody { .. }
        | NativeEmissionRecipe::FusedCall { .. }
        | NativeEmissionRecipe::FusedSharedBody { .. }
        | NativeEmissionRecipe::FusedTail { .. } => None,
    }
}

fn validate_recipe(
    definition: NativeFunctionIdentity,
    recipe: &NativeEmissionRecipe,
) -> Result<(), ShareableTextIdentityError> {
    let members_are_canonical = |members: &[u32], selected: Option<u32>| {
        !members.is_empty()
            && !members.windows(2).any(|pair| pair[0] >= pair[1])
            && selected.is_none_or(|selected| members.binary_search(&selected).is_ok())
    };
    let valid = match recipe {
        NativeEmissionRecipe::Ordinary { entry_label }
        | NativeEmissionRecipe::ListFilterRemNeZero { entry_label, .. } => {
            *entry_label == definition.entry_label()
                && definition.role() == NativeFunctionRole::Entry
        }
        NativeEmissionRecipe::RecursionBody {
            members,
            selected_entry,
            ..
        } => {
            members_are_canonical(members, Some(*selected_entry))
                && *selected_entry == definition.entry_label()
                && matches!(
                    definition.role(),
                    NativeFunctionRole::Entry | NativeFunctionRole::TailBody
                )
        }
        NativeEmissionRecipe::TailEntryWrapper { body } => {
            definition.role() == NativeFunctionRole::TailEntry
                && body.role() == NativeFunctionRole::TailBody
        }
        NativeEmissionRecipe::FusedCall {
            members,
            selected_entry,
        } => {
            members_are_canonical(members, Some(*selected_entry))
                && *selected_entry == definition.entry_label()
                && definition.role() == NativeFunctionRole::FusedCall
        }
        NativeEmissionRecipe::FusedSharedBody { members } => {
            members_are_canonical(members, None)
                && definition.role() == NativeFunctionRole::FusedBody
                && members.first().copied() == Some(definition.entry_label())
        }
        NativeEmissionRecipe::FusedEntryWrapper { entry_label, body } => {
            *entry_label == definition.entry_label()
                && definition.role() == NativeFunctionRole::FusedEntry
                && body.role() == NativeFunctionRole::FusedBody
        }
        NativeEmissionRecipe::FusedTail {
            members,
            selected_entry,
        } => {
            members_are_canonical(members, Some(*selected_entry))
                && *selected_entry == definition.entry_label()
                && definition.role() == NativeFunctionRole::FusedTail
        }
    };
    if valid {
        Ok(())
    } else {
        Err(ShareableTextIdentityError::NonCanonicalRecipe { definition })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextStoreLimits {
    pub max_entries: u64,
    pub max_bytes: u64,
    pub max_metadata_bytes: u64,
    pub max_outcomes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum TextStoreConfigError {
    #[error("text-store entry capacity does not fit this host")]
    EntryCapacityOutOfRange,
    #[error("text-store outcome capacity does not fit this host")]
    OutcomeCapacityOutOfRange,
    #[error("text-store fixed-capacity allocation failed")]
    AllocationFailed,
    #[error("text-store metadata cap is {configured} bytes, fixed storage needs {required}")]
    MetadataCapTooSmall { configured: u64, required: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextBacking {
    JitArenaShadow,
    LinkedExecutable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeTextMemory {
    pub backing: TextBacking,
    pub text_bytes: u64,
    pub descriptor_bytes: u64,
    pub source_map_bytes: u64,
    pub relocation_bytes: u64,
}

impl NativeTextMemory {
    pub fn total_bytes(self) -> Option<u64> {
        self.text_bytes
            .checked_add(self.descriptor_bytes)?
            .checked_add(self.source_map_bytes)?
            .checked_add(self.relocation_bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextArtifactId {
    pub store: TextStoreId,
    pub generation: NonZeroU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextStoreLifecycle {
    Open,
    Closing,
    Closed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextStoreCounters {
    pub saturated: bool,
    pub compile_requests: u64,
    pub published_hits: u64,
    pub builders_admitted: u64,
    pub build_joiners: u64,
    pub duplicate_builds_avoided: u64,
    pub entry_cap_bypasses: u64,
    pub byte_cap_bypasses: u64,
    pub metadata_cap_bypasses: u64,
    pub outcome_cap_bypasses: u64,
    pub zero_budget_rejections: u64,
    pub closed_store_rejections: u64,
    pub generation_exhaustions: u64,
    pub build_successes: u64,
    pub backend_rejections: u64,
    pub validation_rejections: u64,
    pub oversized_rejections: u64,
    pub builder_cancellations: u64,
    pub close_cancellations: u64,
    pub building_transitions: u64,
    pub validated_transitions: u64,
    pub published_transitions: u64,
    pub rejected_transitions: u64,
    pub retiring_transitions: u64,
    pub reclaimed_transitions: u64,
    pub binding_lease_acquires: u64,
    pub binding_lease_releases: u64,
    pub active_text_lease_acquires: u64,
    pub active_text_lease_releases: u64,
    pub build_join_releases: u64,
    pub outcome_slots_acquired: u64,
    pub outcome_slots_released: u64,
    pub payload_bytes_reserved: u64,
    pub payload_bytes_released: u64,
    pub identity_metadata_bytes_admitted: u64,
    pub identity_metadata_bytes_released: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionFailure {
    EntryCap,
    ByteCap,
    MetadataCap,
    OutcomeCap,
    ZeroDeclaredBudget,
    StoreClosing,
    GenerationExhausted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildRejectReason {
    Backend,
    Validation(&'static str),
    Oversized { declared: u64, actual: u64 },
    Cancelled,
    StoreClosed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildResolution {
    Pending,
    Published(TextArtifactRef),
    Rejected(BuildRejectReason),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BuildFinishError {
    #[error("build has already been resolved")]
    AlreadyResolved,
    #[error("text memory byte arithmetic overflowed")]
    MemoryOverflow,
    #[error("validated text must contain machine-code bytes")]
    EmptyText,
    #[error("build produced {actual} bytes after reserving {declared}")]
    Oversized { declared: u64, actual: u64 },
}

pub enum BuildRequest {
    Published(TextArtifactRef),
    Admitted(BuildPermit),
    Join(BuildJoin),
    Bypass(AdmissionFailure),
}

#[derive(Clone)]
pub struct TextArtifactRef {
    store: Arc<Mutex<TextStoreInner>>,
    id: TextArtifactId,
}

impl core::fmt::Debug for TextArtifactRef {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_tuple("TextArtifactRef")
            .field(&self.id)
            .finish()
    }
}

impl PartialEq for TextArtifactRef {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && Arc::ptr_eq(&self.store, &other.store)
    }
}

impl Eq for TextArtifactRef {}

impl TextArtifactRef {
    pub const fn id(&self) -> TextArtifactId {
        self.id
    }

    pub fn memory(&self) -> Option<NativeTextMemory> {
        let store = lock(&self.store);
        let entry = store.entries.iter().find(|entry| entry.id == self.id)?;
        match &entry.state {
            TextEntryState::Published { memory } | TextEntryState::Retiring { memory } => {
                Some(*memory)
            }
            TextEntryState::Building { .. } => None,
        }
    }

    fn acquire_binding_lease(&self) -> Result<TextBindingLease, BindingPublicationError> {
        let mut store = lock(&self.store);
        let entry = store
            .entries
            .iter_mut()
            .find(|entry| entry.id == self.id)
            .ok_or(BindingPublicationError::TextUnavailable)?;
        if !matches!(entry.state, TextEntryState::Published { .. }) {
            return Err(BindingPublicationError::TextUnavailable);
        }
        entry.binding_leases = entry
            .binding_leases
            .checked_add(1)
            .ok_or(BindingPublicationError::CounterOverflow)?;
        counter_inc!(store.counters, binding_lease_acquires);
        Ok(TextBindingLease {
            store: Arc::clone(&self.store),
            id: self.id,
        })
    }

    fn acquire_active_lease(&self) -> Result<TextActiveLease, BindingPublicationError> {
        let mut store = lock(&self.store);
        let entry = store
            .entries
            .iter_mut()
            .find(|entry| entry.id == self.id)
            .ok_or(BindingPublicationError::TextUnavailable)?;
        if !matches!(entry.state, TextEntryState::Published { .. }) {
            return Err(BindingPublicationError::TextUnavailable);
        }
        entry.active_leases = entry
            .active_leases
            .checked_add(1)
            .ok_or(BindingPublicationError::CounterOverflow)?;
        counter_inc!(store.counters, active_text_lease_acquires);
        Ok(TextActiveLease {
            store: Arc::clone(&self.store),
            id: self.id,
        })
    }
}

pub struct BuildJoin {
    store: Arc<Mutex<TextStoreInner>>,
    outcome_id: TextArtifactId,
}

impl BuildJoin {
    pub fn resolution(&self) -> BuildResolution {
        let store = lock(&self.store);
        let outcome = store
            .outcomes
            .iter()
            .flatten()
            .find(|outcome| outcome.id == self.outcome_id)
            .expect("a live join retains its bounded outcome slot");
        match outcome.resolution.clone() {
            None => BuildResolution::Pending,
            Some(Ok(id)) => BuildResolution::Published(TextArtifactRef {
                store: Arc::clone(&self.store),
                id,
            }),
            Some(Err(reason)) => BuildResolution::Rejected(reason),
        }
    }
}

impl Drop for BuildJoin {
    fn drop(&mut self) {
        let mut store = lock(&self.store);
        let slot = store
            .outcomes
            .iter()
            .position(|outcome| {
                outcome
                    .as_ref()
                    .is_some_and(|outcome| outcome.id == self.outcome_id)
            })
            .expect("a live join retains its bounded outcome slot");
        let clear = {
            let outcome = store.outcomes[slot]
                .as_mut()
                .expect("located outcome slot is populated");
            debug_assert!(outcome.joiners > 0);
            outcome.joiners -= 1;
            outcome.joiners == 0 && outcome.resolution.is_some()
        };
        counter_inc!(store.counters, build_join_releases);
        if clear {
            store.outcomes[slot] = None;
            counter_inc!(store.counters, outcome_slots_released);
        }
    }
}

pub struct BuildPermit {
    store: Arc<Mutex<TextStoreInner>>,
    id: TextArtifactId,
    resolved: bool,
}

impl BuildPermit {
    pub const fn id(&self) -> TextArtifactId {
        self.id
    }

    pub fn publish(
        mut self,
        memory: NativeTextMemory,
    ) -> Result<TextArtifactRef, BuildFinishError> {
        let result = finish_build(&self.store, self.id, memory);
        self.resolved = true;
        result.map(|()| TextArtifactRef {
            store: Arc::clone(&self.store),
            id: self.id,
        })
    }

    pub fn reject_backend(mut self) -> Result<(), BuildFinishError> {
        let result = reject_build(&self.store, self.id, BuildRejectReason::Backend);
        self.resolved = true;
        result
    }
}

impl Drop for BuildPermit {
    fn drop(&mut self) {
        if !self.resolved {
            let _ = reject_build(&self.store, self.id, BuildRejectReason::Cancelled);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextStoreSnapshot {
    pub id: TextStoreId,
    pub lifecycle: TextStoreLifecycle,
    pub limits: TextStoreLimits,
    pub counters: TextStoreCounters,
    pub building_entries: u64,
    pub published_entries: u64,
    pub retiring_entries: u64,
    pub reserved_build_bytes: u64,
    pub published_jit_bytes: u64,
    pub published_linked_bytes: u64,
    pub retiring_bytes: u64,
    pub store_base_metadata_bytes: u64,
    pub store_handle_owner_bytes: u64,
    pub text_reference_owner_bytes: u64,
    pub build_permit_owner_bytes: u64,
    pub build_join_owner_bytes: u64,
    pub store_mutex_payload_bytes: u64,
    pub entry_slot_capacity_bytes: u64,
    pub outcome_slot_capacity_bytes: u64,
    pub identity_metadata_bytes: u64,
    pub accounted_metadata_bytes: u64,
    pub canonical_key_bytes: u64,
    pub entry_slots_len: u64,
    pub entry_slots_capacity: u64,
    pub outcome_slots_len: u64,
    pub outcome_slots_capacity: u64,
    pub live_outcome_slots: u64,
    pub live_outcome_joiners: u64,
    pub live_binding_leases: u64,
    pub live_active_text_leases: u64,
    pub peak_entries: u64,
    pub peak_accounted_bytes: u64,
    pub peak_accounted_metadata_bytes: u64,
    pub current_jit_compiler_owners: u64,
    pub current_jit_virtual_reserve_bytes: u64,
}

pub struct TextArtifactStore {
    inner: Arc<Mutex<TextStoreInner>>,
}

impl TextArtifactStore {
    pub fn new(
        id: TextStoreId,
        limits: TextStoreLimits,
        current_jit_compiler_owners: u64,
    ) -> Result<Self, TextStoreConfigError> {
        Self::with_generation_seed(id, limits, current_jit_compiler_owners, 1)
    }

    pub fn with_generation_seed(
        id: TextStoreId,
        limits: TextStoreLimits,
        current_jit_compiler_owners: u64,
        next_generation: u64,
    ) -> Result<Self, TextStoreConfigError> {
        let entry_capacity = usize::try_from(limits.max_entries)
            .map_err(|_| TextStoreConfigError::EntryCapacityOutOfRange)?;
        let outcome_capacity = usize::try_from(limits.max_outcomes)
            .map_err(|_| TextStoreConfigError::OutcomeCapacityOutOfRange)?;
        let requested_metadata_bytes = fixed_store_metadata_bytes(entry_capacity, outcome_capacity);
        if requested_metadata_bytes > limits.max_metadata_bytes {
            return Err(TextStoreConfigError::MetadataCapTooSmall {
                configured: limits.max_metadata_bytes,
                required: requested_metadata_bytes,
            });
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(entry_capacity)
            .map_err(|_| TextStoreConfigError::AllocationFailed)?;
        let mut outcomes = Vec::new();
        outcomes
            .try_reserve_exact(outcome_capacity)
            .map_err(|_| TextStoreConfigError::AllocationFailed)?;
        outcomes.resize_with(outcome_capacity, || None);
        let store_base_metadata_bytes =
            fixed_store_metadata_bytes(entries.capacity(), outcomes.capacity());
        if store_base_metadata_bytes > limits.max_metadata_bytes {
            return Err(TextStoreConfigError::MetadataCapTooSmall {
                configured: limits.max_metadata_bytes,
                required: store_base_metadata_bytes,
            });
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(TextStoreInner {
                id,
                limits,
                lifecycle: TextStoreLifecycle::Open,
                next_generation,
                entries,
                outcomes,
                counters: TextStoreCounters::default(),
                store_base_metadata_bytes,
                live_identity_metadata_bytes: 0,
                peak_entries: 0,
                peak_accounted_bytes: 0,
                peak_accounted_metadata_bytes: store_base_metadata_bytes,
                current_jit_compiler_owners,
            })),
        })
    }

    pub fn request_build(
        &self,
        identity: ShareableTextIdentity,
        declared_bytes: u64,
    ) -> BuildRequest {
        let mut store = lock(&self.inner);
        counter_inc!(store.counters, compile_requests);
        if let Some(entry_index) = store
            .entries
            .iter()
            .position(|entry| entry.identity == identity)
        {
            match store.entries[entry_index].state {
                TextEntryState::Published { .. } => {
                    let id = store.entries[entry_index].id;
                    counter_inc!(store.counters, published_hits);
                    return BuildRequest::Published(TextArtifactRef {
                        store: Arc::clone(&self.inner),
                        id,
                    });
                }
                TextEntryState::Building { outcome_slot, .. } => {
                    let outcome = store.outcomes[outcome_slot]
                        .as_mut()
                        .expect("building entry owns a bounded outcome slot");
                    let Some(joiners) = outcome.joiners.checked_add(1) else {
                        counter_inc!(store.counters, outcome_cap_bypasses);
                        return BuildRequest::Bypass(AdmissionFailure::OutcomeCap);
                    };
                    outcome.joiners = joiners;
                    let outcome_id = outcome.id;
                    counter_inc!(store.counters, build_joiners);
                    counter_inc!(store.counters, duplicate_builds_avoided);
                    return BuildRequest::Join(BuildJoin {
                        store: Arc::clone(&self.inner),
                        outcome_id,
                    });
                }
                TextEntryState::Retiring { .. } => {
                    counter_inc!(store.counters, closed_store_rejections);
                    return BuildRequest::Bypass(AdmissionFailure::StoreClosing);
                }
            }
        }
        if store.lifecycle != TextStoreLifecycle::Open {
            counter_inc!(store.counters, closed_store_rejections);
            return BuildRequest::Bypass(AdmissionFailure::StoreClosing);
        }
        if declared_bytes == 0 {
            counter_inc!(store.counters, zero_budget_rejections);
            return BuildRequest::Bypass(AdmissionFailure::ZeroDeclaredBudget);
        }
        if u64::try_from(store.entries.len()).unwrap_or(u64::MAX) >= store.limits.max_entries {
            counter_inc!(store.counters, entry_cap_bypasses);
            return BuildRequest::Bypass(AdmissionFailure::EntryCap);
        }
        let accounted = store.accounted_bytes();
        if accounted
            .checked_add(declared_bytes)
            .is_none_or(|bytes| bytes > store.limits.max_bytes)
        {
            counter_inc!(store.counters, byte_cap_bypasses);
            return BuildRequest::Bypass(AdmissionFailure::ByteCap);
        }
        let identity_metadata_bytes = identity.owned_heap_bytes();
        if store
            .accounted_metadata_bytes()
            .checked_add(identity_metadata_bytes)
            .is_none_or(|bytes| bytes > store.limits.max_metadata_bytes)
        {
            counter_inc!(store.counters, metadata_cap_bypasses);
            return BuildRequest::Bypass(AdmissionFailure::MetadataCap);
        }
        let Some(outcome_slot) = store.outcomes.iter().position(Option::is_none) else {
            counter_inc!(store.counters, outcome_cap_bypasses);
            return BuildRequest::Bypass(AdmissionFailure::OutcomeCap);
        };
        let Some(generation) = NonZeroU64::new(store.next_generation) else {
            counter_inc!(store.counters, generation_exhaustions);
            return BuildRequest::Bypass(AdmissionFailure::GenerationExhausted);
        };
        let Some(next_generation) = store.next_generation.checked_add(1) else {
            store.next_generation = 0;
            counter_inc!(store.counters, generation_exhaustions);
            return BuildRequest::Bypass(AdmissionFailure::GenerationExhausted);
        };
        store.next_generation = next_generation;
        let id = TextArtifactId {
            store: store.id,
            generation,
        };
        store.outcomes[outcome_slot] = Some(BuildOutcomeEntry {
            id,
            joiners: 0,
            resolution: None,
        });
        store.entries.push(TextEntry {
            id,
            identity,
            state: TextEntryState::Building {
                declared_bytes,
                outcome_slot,
            },
            binding_leases: 0,
            active_leases: 0,
        });
        store.live_identity_metadata_bytes = store
            .live_identity_metadata_bytes
            .checked_add(identity_metadata_bytes)
            .expect("metadata admission prevents accounting overflow");
        counter_inc!(store.counters, outcome_slots_acquired);
        counter_add!(store.counters, payload_bytes_reserved, declared_bytes);
        counter_add!(
            store.counters,
            identity_metadata_bytes_admitted,
            identity_metadata_bytes
        );
        counter_inc!(store.counters, builders_admitted);
        counter_inc!(store.counters, building_transitions);
        store.update_peaks();
        BuildRequest::Admitted(BuildPermit {
            store: Arc::clone(&self.inner),
            id,
            resolved: false,
        })
    }

    pub fn close(&self) {
        let mut store = lock(&self.inner);
        if store.lifecycle != TextStoreLifecycle::Open {
            return;
        }
        store.lifecycle = TextStoreLifecycle::Closing;
        let mut index = 0;
        while index < store.entries.len() {
            if let TextEntryState::Building { outcome_slot, .. } = store.entries[index].state {
                let entry = store.remove_entry(index);
                counter_inc!(store.counters, rejected_transitions);
                counter_inc!(store.counters, close_cancellations);
                store.resolve_build_outcome(
                    outcome_slot,
                    entry.id,
                    Err(BuildRejectReason::StoreClosed),
                );
                continue;
            }
            if let TextEntryState::Published { memory } = store.entries[index].state {
                store.entries[index].state = TextEntryState::Retiring { memory };
                counter_inc!(store.counters, retiring_transitions);
            }
            if store.entries[index].binding_leases == 0
                && store.entries[index].active_leases == 0
                && matches!(store.entries[index].state, TextEntryState::Retiring { .. })
            {
                store.remove_entry(index);
                counter_inc!(store.counters, reclaimed_transitions);
                continue;
            }
            index += 1;
        }
        store.finish_close_if_empty();
    }

    pub fn snapshot(&self) -> TextStoreSnapshot {
        let store = lock(&self.inner);
        store.snapshot()
    }
}

impl Drop for TextArtifactStore {
    fn drop(&mut self) {
        self.close();
    }
}

struct TextStoreInner {
    id: TextStoreId,
    limits: TextStoreLimits,
    lifecycle: TextStoreLifecycle,
    next_generation: u64,
    entries: Vec<TextEntry>,
    outcomes: Vec<Option<BuildOutcomeEntry>>,
    counters: TextStoreCounters,
    store_base_metadata_bytes: u64,
    live_identity_metadata_bytes: u64,
    peak_entries: u64,
    peak_accounted_bytes: u64,
    peak_accounted_metadata_bytes: u64,
    current_jit_compiler_owners: u64,
}

struct TextEntry {
    id: TextArtifactId,
    identity: ShareableTextIdentity,
    state: TextEntryState,
    binding_leases: u64,
    active_leases: u64,
}

#[derive(Clone, Copy)]
enum TextEntryState {
    Building {
        declared_bytes: u64,
        outcome_slot: usize,
    },
    Published {
        memory: NativeTextMemory,
    },
    Retiring {
        memory: NativeTextMemory,
    },
}

struct BuildOutcomeEntry {
    id: TextArtifactId,
    joiners: u64,
    resolution: Option<Result<TextArtifactId, BuildRejectReason>>,
}

fn fixed_store_metadata_bytes(entry_capacity: usize, outcome_capacity: usize) -> u64 {
    let bytes = size_of::<Mutex<TextStoreInner>>()
        .saturating_add(entry_capacity.saturating_mul(size_of::<TextEntry>()))
        .saturating_add(outcome_capacity.saturating_mul(size_of::<Option<BuildOutcomeEntry>>()));
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

impl TextStoreInner {
    fn accounted_bytes(&self) -> u64 {
        self.entries
            .iter()
            .map(|entry| match entry.state {
                TextEntryState::Building { declared_bytes, .. } => declared_bytes,
                TextEntryState::Published { memory } | TextEntryState::Retiring { memory } => {
                    memory.total_bytes().unwrap_or(u64::MAX)
                }
            })
            .fold(0_u64, u64::saturating_add)
    }

    fn accounted_metadata_bytes(&self) -> u64 {
        self.store_base_metadata_bytes
            .checked_add(self.live_identity_metadata_bytes)
            .expect("metadata admission prevents accounting overflow")
    }

    fn update_peaks(&mut self) {
        self.peak_entries = self
            .peak_entries
            .max(u64::try_from(self.entries.len()).unwrap_or(u64::MAX));
        self.peak_accounted_bytes = self.peak_accounted_bytes.max(self.accounted_bytes());
        self.peak_accounted_metadata_bytes = self
            .peak_accounted_metadata_bytes
            .max(self.accounted_metadata_bytes());
    }

    fn finish_close_if_empty(&mut self) {
        if self.lifecycle == TextStoreLifecycle::Closing && self.entries.is_empty() {
            self.lifecycle = TextStoreLifecycle::Closed;
        }
    }
    fn remove_entry(&mut self, index: usize) -> TextEntry {
        let entry = self.entries.remove(index);
        let identity_bytes = entry.identity.owned_heap_bytes();
        debug_assert!(self.live_identity_metadata_bytes >= identity_bytes);
        self.live_identity_metadata_bytes -= identity_bytes;
        counter_add!(
            self.counters,
            identity_metadata_bytes_released,
            identity_bytes
        );
        let payload_bytes = match entry.state {
            TextEntryState::Building { declared_bytes, .. } => declared_bytes,
            TextEntryState::Published { memory } | TextEntryState::Retiring { memory } => memory
                .total_bytes()
                .expect("published memory passed checked validation"),
        };
        counter_add!(self.counters, payload_bytes_released, payload_bytes);
        entry
    }

    fn resolve_build_outcome(
        &mut self,
        slot: usize,
        id: TextArtifactId,
        resolution: Result<TextArtifactId, BuildRejectReason>,
    ) {
        let outcome = self.outcomes[slot]
            .as_mut()
            .expect("building entry owns a bounded outcome slot");
        debug_assert_eq!(outcome.id, id);
        debug_assert!(outcome.resolution.is_none());
        outcome.resolution = Some(resolution);
        if outcome.joiners == 0 {
            self.outcomes[slot] = None;
            counter_inc!(self.counters, outcome_slots_released);
        }
    }

    fn snapshot(&self) -> TextStoreSnapshot {
        let mut building_entries = 0;
        let mut published_entries = 0;
        let mut retiring_entries = 0;
        let mut reserved_build_bytes = 0_u64;
        let mut published_jit_bytes = 0_u64;
        let mut published_linked_bytes = 0_u64;
        let mut retiring_bytes = 0_u64;
        let mut canonical_key_bytes = 0_u64;
        let mut live_binding_leases = 0_u64;
        let mut live_active_text_leases = 0_u64;
        for entry in &self.entries {
            canonical_key_bytes = canonical_key_bytes.saturating_add(
                u64::try_from(entry.identity.canonical_artifact_key.len()).unwrap_or(u64::MAX),
            );
            live_binding_leases = live_binding_leases.saturating_add(entry.binding_leases);
            live_active_text_leases = live_active_text_leases.saturating_add(entry.active_leases);
            match entry.state {
                TextEntryState::Building { declared_bytes, .. } => {
                    building_entries += 1;
                    reserved_build_bytes = reserved_build_bytes.saturating_add(declared_bytes);
                }
                TextEntryState::Published { memory } => {
                    published_entries += 1;
                    let bytes = memory.total_bytes().unwrap_or(u64::MAX);
                    match memory.backing {
                        TextBacking::JitArenaShadow => {
                            published_jit_bytes = published_jit_bytes.saturating_add(bytes);
                        }
                        TextBacking::LinkedExecutable => {
                            published_linked_bytes = published_linked_bytes.saturating_add(bytes);
                        }
                    }
                }
                TextEntryState::Retiring { memory } => {
                    retiring_entries += 1;
                    retiring_bytes =
                        retiring_bytes.saturating_add(memory.total_bytes().unwrap_or(u64::MAX));
                }
            }
        }
        let live_outcome_slots = self.outcomes.iter().flatten().count();
        let live_outcome_joiners = self
            .outcomes
            .iter()
            .flatten()
            .map(|outcome| outcome.joiners)
            .fold(0_u64, u64::saturating_add);
        TextStoreSnapshot {
            id: self.id,
            lifecycle: self.lifecycle,
            limits: self.limits,
            counters: self.counters.clone(),
            building_entries,
            published_entries,
            retiring_entries,
            reserved_build_bytes,
            published_jit_bytes,
            published_linked_bytes,
            retiring_bytes,
            store_base_metadata_bytes: self.store_base_metadata_bytes,
            store_handle_owner_bytes: size_of::<TextArtifactStore>() as u64,
            text_reference_owner_bytes: size_of::<TextArtifactRef>() as u64,
            build_permit_owner_bytes: size_of::<BuildPermit>() as u64,
            build_join_owner_bytes: size_of::<BuildJoin>() as u64,
            store_mutex_payload_bytes: size_of::<Mutex<TextStoreInner>>() as u64,
            entry_slot_capacity_bytes: u64::try_from(
                self.entries
                    .capacity()
                    .saturating_mul(size_of::<TextEntry>()),
            )
            .unwrap_or(u64::MAX),
            outcome_slot_capacity_bytes: u64::try_from(
                self.outcomes
                    .capacity()
                    .saturating_mul(size_of::<Option<BuildOutcomeEntry>>()),
            )
            .unwrap_or(u64::MAX),
            identity_metadata_bytes: self.live_identity_metadata_bytes,
            accounted_metadata_bytes: self.accounted_metadata_bytes(),
            canonical_key_bytes,
            entry_slots_len: u64::try_from(self.entries.len()).unwrap_or(u64::MAX),
            entry_slots_capacity: u64::try_from(self.entries.capacity()).unwrap_or(u64::MAX),
            outcome_slots_len: u64::try_from(self.outcomes.len()).unwrap_or(u64::MAX),
            outcome_slots_capacity: u64::try_from(self.outcomes.capacity()).unwrap_or(u64::MAX),
            live_outcome_slots: u64::try_from(live_outcome_slots).unwrap_or(u64::MAX),
            live_outcome_joiners,
            live_binding_leases,
            live_active_text_leases,
            peak_entries: self.peak_entries,
            peak_accounted_bytes: self.peak_accounted_bytes,
            peak_accounted_metadata_bytes: self.peak_accounted_metadata_bytes,
            current_jit_compiler_owners: self.current_jit_compiler_owners,
            current_jit_virtual_reserve_bytes: self
                .current_jit_compiler_owners
                .saturating_mul(CURRENT_JIT_COMPILER_ARENA_VIRTUAL_RESERVE_BYTES),
        }
    }
}

fn finish_build(
    store: &Arc<Mutex<TextStoreInner>>,
    id: TextArtifactId,
    memory: NativeTextMemory,
) -> Result<(), BuildFinishError> {
    let Some(actual) = memory.total_bytes() else {
        reject_build(
            store,
            id,
            BuildRejectReason::Validation("memory byte arithmetic overflow"),
        )?;
        return Err(BuildFinishError::MemoryOverflow);
    };
    if memory.text_bytes == 0 {
        reject_build(
            store,
            id,
            BuildRejectReason::Validation("empty machine text"),
        )?;
        return Err(BuildFinishError::EmptyText);
    }
    let mut inner = lock(store);
    let Some(index) = inner.entries.iter().position(|entry| entry.id == id) else {
        return Err(BuildFinishError::AlreadyResolved);
    };
    let (declared, outcome_slot) = match inner.entries[index].state {
        TextEntryState::Building {
            declared_bytes,
            outcome_slot,
        } => (declared_bytes, outcome_slot),
        TextEntryState::Published { .. } | TextEntryState::Retiring { .. } => {
            return Err(BuildFinishError::AlreadyResolved);
        }
    };
    if actual > declared {
        let entry = inner.remove_entry(index);
        counter_inc!(inner.counters, oversized_rejections);
        counter_inc!(inner.counters, rejected_transitions);
        inner.resolve_build_outcome(
            outcome_slot,
            entry.id,
            Err(BuildRejectReason::Oversized { declared, actual }),
        );
        inner.finish_close_if_empty();
        return Err(BuildFinishError::Oversized { declared, actual });
    }
    counter_inc!(inner.counters, validated_transitions);
    counter_add!(inner.counters, payload_bytes_released, declared - actual);
    inner.entries[index].state = TextEntryState::Published { memory };
    counter_inc!(inner.counters, published_transitions);
    counter_inc!(inner.counters, build_successes);
    inner.update_peaks();
    inner.resolve_build_outcome(outcome_slot, id, Ok(id));
    Ok(())
}

fn reject_build(
    store: &Arc<Mutex<TextStoreInner>>,
    id: TextArtifactId,
    reason: BuildRejectReason,
) -> Result<(), BuildFinishError> {
    let mut inner = lock(store);
    let Some(index) = inner.entries.iter().position(|entry| entry.id == id) else {
        return Err(BuildFinishError::AlreadyResolved);
    };
    let outcome_slot = match inner.entries[index].state {
        TextEntryState::Building { outcome_slot, .. } => outcome_slot,
        TextEntryState::Published { .. } | TextEntryState::Retiring { .. } => {
            return Err(BuildFinishError::AlreadyResolved);
        }
    };
    let entry = inner.remove_entry(index);
    counter_inc!(inner.counters, rejected_transitions);
    match reason {
        BuildRejectReason::Backend => counter_inc!(inner.counters, backend_rejections),
        BuildRejectReason::Cancelled => counter_inc!(inner.counters, builder_cancellations),
        BuildRejectReason::Oversized { .. } | BuildRejectReason::StoreClosed => {}
        BuildRejectReason::Validation(_) => counter_inc!(inner.counters, validation_rejections),
    }
    inner.resolve_build_outcome(outcome_slot, entry.id, Err(reason));
    inner.finish_close_if_empty();
    Ok(())
}

struct TextBindingLease {
    store: Arc<Mutex<TextStoreInner>>,
    id: TextArtifactId,
}

impl Drop for TextBindingLease {
    fn drop(&mut self) {
        release_text_lease(&self.store, self.id, false);
    }
}

struct TextActiveLease {
    store: Arc<Mutex<TextStoreInner>>,
    id: TextArtifactId,
}

impl Drop for TextActiveLease {
    fn drop(&mut self) {
        release_text_lease(&self.store, self.id, true);
    }
}

fn release_text_lease(store: &Arc<Mutex<TextStoreInner>>, id: TextArtifactId, active: bool) {
    let mut inner = lock(store);
    let Some(index) = inner.entries.iter().position(|entry| entry.id == id) else {
        return;
    };
    if active {
        debug_assert!(inner.entries[index].active_leases > 0);
        inner.entries[index].active_leases -= 1;
        counter_inc!(inner.counters, active_text_lease_releases);
    } else {
        debug_assert!(inner.entries[index].binding_leases > 0);
        inner.entries[index].binding_leases -= 1;
        counter_inc!(inner.counters, binding_lease_releases);
    }
    if inner.entries[index].binding_leases == 0
        && inner.entries[index].active_leases == 0
        && matches!(inner.entries[index].state, TextEntryState::Retiring { .. })
    {
        inner.remove_entry(index);
        counter_inc!(inner.counters, reclaimed_transitions);
        inner.finish_close_if_empty();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingId {
    owner: BindingTableProvenance,
    module: ModuleId,
    module_generation: ModuleGeneration,
    binding_generation: NonZeroU64,
}

impl BindingId {
    pub fn table(&self) -> BindingTableId {
        self.owner.public_id()
    }

    pub const fn module(&self) -> ModuleId {
        self.module
    }

    pub const fn module_generation(&self) -> ModuleGeneration {
        self.module_generation
    }

    pub const fn binding_generation(&self) -> NonZeroU64 {
        self.binding_generation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingState {
    Current,
    Old,
    SoftPurgeChecking,
    Purging,
    Retired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftPurgeOutcome {
    Aborted,
    Committed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmLifecycle {
    Open,
    Closing,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingAdmissionGate {
    ObservabilityBlocked,
    PurgeBlocked,
    VmClosing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingExitKind {
    Deopt,
    Yield,
    Error,
    ProcessExit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BindingMemory {
    pub semantic_material_bytes: u64,
    pub owner_extent_bytes: u64,
}

#[derive(Debug)]
pub struct BindingPublicationToken {
    owner: BindingTableProvenance,
    module: ModuleId,
    module_generation: ModuleGeneration,
    route_generation: u64,
}

impl BindingPublicationToken {
    pub fn table(&self) -> BindingTableId {
        self.owner.public_id()
    }

    pub const fn module(&self) -> ModuleId {
        self.module
    }

    pub const fn module_generation(&self) -> ModuleGeneration {
        self.module_generation
    }

    pub const fn route_generation(&self) -> u64 {
        self.route_generation
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationOutcome {
    pub current: BindingId,
    pub replaced: Option<BindingId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum BindingPublicationError {
    #[error("publication token belongs to another binding table")]
    ForeignPublicationToken,
    #[error("publication token is stale")]
    StalePublicationToken,
    #[error("VM binding table is closing")]
    VmClosing,
    #[error("module already retains an old generation")]
    OldGenerationOccupied,
    #[error("module generation is already current or old")]
    DuplicateModuleGeneration,
    #[error("binding generation is exhausted")]
    GenerationExhausted,
    #[error("binding does not exist")]
    BindingUnavailable,
    #[error("binding ID belongs to another binding table authority")]
    ForeignBindingId,
    #[error("binding state does not permit this transition")]
    IllegalTransition,
    #[error("immutable text is unavailable or retiring")]
    TextUnavailable,
    #[error("lifetime counter overflow")]
    CounterOverflow,
    #[error("native entry is blocked by {0:?}")]
    EntryBlocked(BindingAdmissionGate),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BindingCounters {
    pub saturated: bool,
    pub publication_tokens: u64,
    pub staged_transitions: u64,
    pub current_transitions: u64,
    pub old_transitions: u64,
    pub purging_transitions: u64,
    pub retired_transitions: u64,
    pub reclaimed_transitions: u64,
    pub soft_purge_checks: u64,
    pub soft_purge_aborts: u64,
    pub soft_purge_commits: u64,
    pub hard_purge_commits: u64,
    pub reloads: u64,
    pub publication_clears: u64,
    pub stale_publication_rejections: u64,
    pub late_artifacts_retained: u64,
    pub foreign_publication_rejections: u64,
    pub old_generation_rejections: u64,
    pub generation_exhaustions: u64,
    pub external_current_entries: u64,
    pub dynamic_current_entries: u64,
    pub exact_current_entries: u64,
    pub exact_old_entries: u64,
    pub inherited_local_calls: u64,
    pub observability_blocked_entries: u64,
    pub purge_blocked_entries: u64,
    pub closing_blocked_entries: u64,
    pub activation_lease_acquires: u64,
    pub activation_lease_releases: u64,
    pub active_to_suspended: u64,
    pub suspended_to_active: u64,
    pub active_to_exit_record: u64,
    pub deopt_exit_records: u64,
    pub yield_exit_records: u64,
    pub error_exit_records: u64,
    pub process_exit_records: u64,
    pub exit_record_consumes: u64,
    pub suspended_materializations: u64,
    pub statepoint_lease_acquires: u64,
    pub statepoint_lease_releases: u64,
    pub exact_generation_lease_acquires: u64,
    pub exact_generation_lease_releases: u64,
    pub quiescence_blocked_checks: u64,
    pub quiescence_successes: u64,
    pub vm_close_begins: u64,
    pub vm_close_completions: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BindingQuiescence {
    pub active: u64,
    pub suspended: u64,
    pub exit_records: u64,
    pub statepoints: u64,
    pub exact_generation_references: u64,
}

impl BindingQuiescence {
    pub const fn is_empty(self) -> bool {
        self.active == 0
            && self.suspended == 0
            && self.exit_records == 0
            && self.statepoints == 0
            && self.exact_generation_references == 0
    }

    fn activation_leases(self) -> u64 {
        self.active
            .saturating_add(self.suspended)
            .saturating_add(self.exit_records)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingTableSnapshot {
    pub id: BindingTableId,
    pub lifecycle: VmLifecycle,
    pub observability_blocked: bool,
    pub counters: BindingCounters,
    pub memory_accounting_saturated: bool,
    pub current_bindings: u64,
    pub old_bindings: u64,
    pub soft_purge_checking_bindings: u64,
    pub purging_bindings: u64,
    pub retired_bindings: u64,
    pub quiescence: BindingQuiescence,
    pub semantic_material_bytes: u64,
    pub binding_owner_extent_bytes: u64,
    pub route_len: u64,
    pub route_capacity: u64,
    pub entry_len: u64,
    pub entry_capacity: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingMemorySnapshot {
    pub table_owner_bytes: u64,
    pub table_provenance_payload_bytes: u64,
    pub table_mutex_payload_bytes: u64,
    pub route_vec_owner_bytes: u64,
    pub route_initialized_bytes: u64,
    pub route_capacity_bytes: u64,
    pub entry_vec_owner_bytes: u64,
    pub entry_initialized_bytes: u64,
    pub entry_capacity_bytes: u64,
    pub publication_token_owner_bytes: u64,
    pub binding_id_bytes: u64,
    pub binding_entry_inline_owner_bytes: u64,
    pub active_frame_lease_owner_bytes: u64,
    pub stopped_process_suspended_lease_bytes: u64,
    pub stopped_table_arc_pointer_bytes: u64,
    pub stopped_binding_id_bytes: u64,
    pub stopped_activation_kind_bytes: u64,
    pub stopped_exit_kind_owner_bytes: u64,
    pub stopped_active_text_lease_owner_bytes: u64,
    pub stopped_layout_padding_bytes: u64,
    pub exit_record_lease_owner_bytes: u64,
    pub statepoint_lease_owner_bytes: u64,
    pub exact_generation_lease_owner_bytes: u64,
    pub semantic_material_payload_bytes: u64,
    pub binding_owner_extent_bytes: u64,
    pub current_copy_native_handle_payload_bytes: u64,
    pub production_process_added_bytes: u64,
}

struct ModuleRoute {
    module: ModuleId,
    route_generation: u64,
    current: Option<BindingId>,
    old: Option<BindingId>,
}

struct BindingEntry {
    id: BindingId,
    state: BindingState,
    text: TextArtifactRef,
    _text_binding_lease: TextBindingLease,
    memory: BindingMemory,
    quiescence: BindingQuiescence,
}

struct BindingTableInner {
    id: BindingTableId,
    owner: BindingTableProvenance,
    lifecycle: VmLifecycle,
    observability_blocked: bool,
    next_binding_generation: u64,
    routes: Vec<ModuleRoute>,
    entries: Vec<BindingEntry>,
    counters: BindingCounters,
}

pub struct CodeBindingTable {
    inner: Arc<Mutex<BindingTableInner>>,
}

impl CodeBindingTable {
    pub fn new(id: BindingTableId) -> Self {
        Self::with_generation_seed(id, 1)
    }

    pub fn with_generation_seed(id: BindingTableId, next_binding_generation: u64) -> Self {
        let owner = BindingTableProvenance::mint(id);
        Self {
            inner: Arc::new(Mutex::new(BindingTableInner {
                id,
                owner,
                lifecycle: VmLifecycle::Open,
                observability_blocked: false,
                next_binding_generation,
                routes: Vec::new(),
                entries: Vec::new(),
                counters: BindingCounters::default(),
            })),
        }
    }

    pub fn prepare_publication(
        &self,
        module: ModuleId,
        module_generation: ModuleGeneration,
    ) -> Result<BindingPublicationToken, BindingPublicationError> {
        let mut table = lock(&self.inner);
        if table.lifecycle != VmLifecycle::Open {
            return Err(BindingPublicationError::VmClosing);
        }
        let route_index = table.route_index_or_insert(module);
        let route_generation = table.routes[route_index].route_generation;
        counter_inc!(table.counters, publication_tokens);
        Ok(BindingPublicationToken {
            owner: table.owner.clone(),
            module,
            module_generation,
            route_generation,
        })
    }

    pub fn publish_current(
        &self,
        token: BindingPublicationToken,
        text: TextArtifactRef,
        memory: BindingMemory,
    ) -> Result<PublicationOutcome, BindingPublicationError> {
        let mut table = lock(&self.inner);
        if token.owner != table.owner {
            counter_inc!(table.counters, foreign_publication_rejections);
            return Err(BindingPublicationError::ForeignPublicationToken);
        }
        if table.lifecycle != VmLifecycle::Open {
            return Err(BindingPublicationError::VmClosing);
        }
        let route_index = table
            .routes
            .iter()
            .position(|route| route.module == token.module)
            .ok_or(BindingPublicationError::StalePublicationToken)?;
        let route = &table.routes[route_index];
        if route.route_generation != token.route_generation {
            counter_inc!(table.counters, stale_publication_rejections);
            counter_add!(
                table.counters,
                late_artifacts_retained,
                u64::from(text.memory().is_some())
            );
            return Err(BindingPublicationError::StalePublicationToken);
        }
        if route.old.is_some() {
            counter_inc!(table.counters, old_generation_rejections);
            return Err(BindingPublicationError::OldGenerationOccupied);
        }
        for id in [route.current.as_ref(), route.old.as_ref()]
            .into_iter()
            .flatten()
        {
            if id.module_generation == token.module_generation {
                return Err(BindingPublicationError::DuplicateModuleGeneration);
            }
        }
        let Some(next_route_generation) = route.route_generation.checked_add(1) else {
            counter_inc!(table.counters, generation_exhaustions);
            return Err(BindingPublicationError::GenerationExhausted);
        };
        let Some(binding_generation) = NonZeroU64::new(table.next_binding_generation) else {
            counter_inc!(table.counters, generation_exhaustions);
            return Err(BindingPublicationError::GenerationExhausted);
        };
        let Some(next_binding_generation) = table.next_binding_generation.checked_add(1) else {
            table.next_binding_generation = 0;
            counter_inc!(table.counters, generation_exhaustions);
            return Err(BindingPublicationError::GenerationExhausted);
        };
        let text_binding_lease = text.acquire_binding_lease()?;
        table.next_binding_generation = next_binding_generation;
        let id = BindingId {
            owner: table.owner.clone(),
            module: token.module,
            module_generation: token.module_generation,
            binding_generation,
        };
        let replaced = table.routes[route_index].current.clone();
        table.entries.push(BindingEntry {
            id: id.clone(),
            state: BindingState::Current,
            text,
            _text_binding_lease: text_binding_lease,
            memory,
            quiescence: BindingQuiescence::default(),
        });
        counter_inc!(table.counters, staged_transitions);
        if let Some(replaced) = &replaced {
            let old = table
                .entries
                .iter_mut()
                .find(|entry| entry.id == *replaced)
                .expect("current route must name a binding");
            debug_assert_eq!(old.state, BindingState::Current);
            old.state = BindingState::Old;
            counter_inc!(table.counters, old_transitions);
            counter_inc!(table.counters, reloads);
        }
        counter_inc!(table.counters, current_transitions);
        table.routes[route_index].old = replaced.clone();
        table.routes[route_index].current = Some(id.clone());
        table.routes[route_index].route_generation = next_route_generation;
        Ok(PublicationOutcome {
            current: id,
            replaced,
        })
    }

    pub fn set_observability_blocked(&self, blocked: bool) {
        lock(&self.inner).observability_blocked = blocked;
    }

    pub fn enter_external(
        &self,
        module: ModuleId,
    ) -> Result<ActiveFrameLease, BindingPublicationError> {
        self.enter_current(module, EntryRoute::External)
    }

    pub fn enter_dynamic(
        &self,
        module: ModuleId,
    ) -> Result<ActiveFrameLease, BindingPublicationError> {
        self.enter_current(module, EntryRoute::Dynamic)
    }

    pub fn enter_exact(
        &self,
        module: ModuleId,
        module_generation: ModuleGeneration,
    ) -> Result<ActiveFrameLease, BindingPublicationError> {
        let mut table = lock(&self.inner);
        table.check_entry_gate()?;
        let id = table
            .entries
            .iter()
            .find(|entry| {
                entry.id.module == module
                    && entry.id.module_generation == module_generation
                    && matches!(entry.state, BindingState::Current | BindingState::Old)
            })
            .map(|entry| entry.id.clone())
            .ok_or_else(|| {
                if table.entries.iter().any(|entry| {
                    entry.id.module == module
                        && entry.id.module_generation == module_generation
                        && matches!(
                            entry.state,
                            BindingState::SoftPurgeChecking | BindingState::Purging
                        )
                }) {
                    counter_inc!(table.counters, purge_blocked_entries);
                    BindingPublicationError::EntryBlocked(BindingAdmissionGate::PurgeBlocked)
                } else {
                    BindingPublicationError::BindingUnavailable
                }
            })?;
        let state = table
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.state)
            .expect("selected exact binding exists");
        match state {
            BindingState::Current => counter_inc!(table.counters, exact_current_entries),
            BindingState::Old => counter_inc!(table.counters, exact_old_entries),
            _ => unreachable!("entry selection filtered binding state"),
        }
        acquire_activation(&mut table, &self.inner, id)
    }

    fn enter_current(
        &self,
        module: ModuleId,
        route_kind: EntryRoute,
    ) -> Result<ActiveFrameLease, BindingPublicationError> {
        let mut table = lock(&self.inner);
        table.check_entry_gate()?;
        let id = table
            .routes
            .iter()
            .find(|route| route.module == module)
            .and_then(|route| route.current.clone())
            .ok_or_else(|| {
                if table.entries.iter().any(|entry| {
                    entry.id.module == module
                        && matches!(
                            entry.state,
                            BindingState::SoftPurgeChecking | BindingState::Purging
                        )
                }) {
                    counter_inc!(table.counters, purge_blocked_entries);
                    BindingPublicationError::EntryBlocked(BindingAdmissionGate::PurgeBlocked)
                } else {
                    BindingPublicationError::BindingUnavailable
                }
            })?;
        let entry = table
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .ok_or(BindingPublicationError::BindingUnavailable)?;
        if entry.state != BindingState::Current {
            counter_inc!(table.counters, purge_blocked_entries);
            return Err(BindingPublicationError::EntryBlocked(
                BindingAdmissionGate::PurgeBlocked,
            ));
        }
        match route_kind {
            EntryRoute::External => counter_inc!(table.counters, external_current_entries),
            EntryRoute::Dynamic => counter_inc!(table.counters, dynamic_current_entries),
        }
        acquire_activation(&mut table, &self.inner, id)
    }

    pub fn acquire_exact_generation_reference(
        &self,
        id: &BindingId,
    ) -> Result<ExactGenerationLease, BindingPublicationError> {
        let mut table = lock(&self.inner);
        let entry = table.entry_mut(id)?;
        if !matches!(entry.state, BindingState::Current | BindingState::Old) {
            return Err(BindingPublicationError::IllegalTransition);
        }
        entry.quiescence.exact_generation_references = entry
            .quiescence
            .exact_generation_references
            .checked_add(1)
            .ok_or(BindingPublicationError::CounterOverflow)?;
        counter_inc!(table.counters, exact_generation_lease_acquires);
        Ok(ExactGenerationLease {
            core: Some(OpaqueLeaseCore {
                table: Arc::clone(&self.inner),
                binding: id.clone(),
                kind: OpaqueLeaseKind::ExactGeneration,
            }),
        })
    }

    pub fn begin_soft_purge(
        &self,
        module: ModuleId,
        module_generation: ModuleGeneration,
    ) -> Result<BindingId, BindingPublicationError> {
        let mut table = lock(&self.inner);
        let entry_index = table
            .entries
            .iter()
            .position(|entry| {
                entry.id.module == module
                    && entry.id.module_generation == module_generation
                    && entry.state == BindingState::Old
            })
            .ok_or(BindingPublicationError::BindingUnavailable)?;
        let id = table.entries[entry_index].id.clone();
        table.entries[entry_index].state = BindingState::SoftPurgeChecking;
        counter_inc!(table.counters, soft_purge_checks);
        Ok(id)
    }

    pub fn finish_soft_purge(
        &self,
        id: &BindingId,
    ) -> Result<SoftPurgeOutcome, BindingPublicationError> {
        let mut table = lock(&self.inner);
        let quiescence = table.entry(id)?.quiescence;
        if table.entry(id)?.state != BindingState::SoftPurgeChecking {
            return Err(BindingPublicationError::IllegalTransition);
        }
        if !quiescence.is_empty() {
            counter_inc!(table.counters, quiescence_blocked_checks);
            table.entry_mut(id)?.state = BindingState::Old;
            counter_inc!(table.counters, soft_purge_aborts);
            return Ok(SoftPurgeOutcome::Aborted);
        }
        table.entry_mut(id)?.state = BindingState::Purging;
        counter_inc!(table.counters, purging_transitions);
        counter_inc!(table.counters, soft_purge_commits);
        counter_inc!(table.counters, quiescence_successes);
        Ok(SoftPurgeOutcome::Committed)
    }

    pub fn begin_hard_purge(
        &self,
        module: ModuleId,
        module_generation: ModuleGeneration,
    ) -> Result<BindingId, BindingPublicationError> {
        let mut table = lock(&self.inner);
        let entry_index = table
            .entries
            .iter()
            .position(|entry| {
                entry.id.module == module
                    && entry.id.module_generation == module_generation
                    && entry.state == BindingState::Old
            })
            .ok_or(BindingPublicationError::BindingUnavailable)?;
        let id = table.entries[entry_index].id.clone();
        table.entries[entry_index].state = BindingState::Purging;
        counter_inc!(table.counters, purging_transitions);
        counter_inc!(table.counters, hard_purge_commits);
        Ok(id)
    }

    pub fn retire_if_quiescent(&self, id: &BindingId) -> Result<bool, BindingPublicationError> {
        let mut table = lock(&self.inner);
        let quiescence = table.entry(id)?.quiescence;
        if table.entry(id)?.state != BindingState::Purging {
            return Err(BindingPublicationError::IllegalTransition);
        }
        if !quiescence.is_empty() {
            counter_inc!(table.counters, quiescence_blocked_checks);
            return Ok(false);
        }
        let route_index = table
            .routes
            .iter()
            .position(|route| route.current.as_ref() == Some(id) || route.old.as_ref() == Some(id));
        let next_route_generation = match route_index {
            Some(route_index) => {
                let Some(next) = table.routes[route_index].route_generation.checked_add(1) else {
                    counter_inc!(table.counters, generation_exhaustions);
                    return Err(BindingPublicationError::GenerationExhausted);
                };
                Some((route_index, next))
            }
            None => None,
        };
        if let Some((route_index, next)) = next_route_generation {
            if table.routes[route_index].current.as_ref() == Some(id) {
                table.routes[route_index].current = None;
                counter_inc!(table.counters, publication_clears);
            }
            if table.routes[route_index].old.as_ref() == Some(id) {
                table.routes[route_index].old = None;
            }
            table.routes[route_index].route_generation = next;
        }
        table.entry_mut(id)?.state = BindingState::Retired;
        counter_inc!(table.counters, retired_transitions);
        counter_inc!(table.counters, quiescence_successes);
        Ok(true)
    }

    pub fn reclaim(&self, id: &BindingId) -> Result<(), BindingPublicationError> {
        let mut table = lock(&self.inner);
        table.authenticate(id)?;
        let index = table
            .entries
            .iter()
            .position(|entry| entry.id == *id)
            .ok_or(BindingPublicationError::BindingUnavailable)?;
        if table.entries[index].state != BindingState::Retired {
            return Err(BindingPublicationError::IllegalTransition);
        }
        counter_inc!(table.counters, reclaimed_transitions);
        let entry = table.entries.remove(index);
        table.finish_close_if_empty();
        drop(table);
        drop(entry);
        Ok(())
    }

    pub fn close_vm(&self) -> Result<(), BindingPublicationError> {
        let mut table = lock(&self.inner);
        if table.lifecycle != VmLifecycle::Open {
            return Ok(());
        }
        if table
            .routes
            .iter()
            .any(|route| route.route_generation == u64::MAX)
        {
            counter_inc!(table.counters, generation_exhaustions);
            return Err(BindingPublicationError::GenerationExhausted);
        }
        table.lifecycle = VmLifecycle::Closing;
        counter_inc!(table.counters, vm_close_begins);
        let mut cleared = 0_u64;
        for route in &mut table.routes {
            cleared += u64::from(route.current.take().is_some());
            route.old = None;
            route.route_generation = route
                .route_generation
                .checked_add(1)
                .ok_or(BindingPublicationError::GenerationExhausted)?;
        }
        counter_add!(table.counters, publication_clears, cleared);
        let mut transitions = 0_u64;
        for entry in &mut table.entries {
            if matches!(
                entry.state,
                BindingState::Current | BindingState::Old | BindingState::SoftPurgeChecking
            ) {
                entry.state = BindingState::Purging;
                transitions += 1;
            }
        }
        counter_add!(table.counters, purging_transitions, transitions);
        table.finish_close_if_empty();
        Ok(())
    }

    pub fn binding_state(&self, id: &BindingId) -> Option<BindingState> {
        lock(&self.inner)
            .entries
            .iter()
            .find(|entry| entry.id == *id)
            .map(|entry| entry.state)
    }

    pub fn binding_quiescence(&self, id: &BindingId) -> Option<BindingQuiescence> {
        lock(&self.inner)
            .entries
            .iter()
            .find(|entry| entry.id == *id)
            .map(|entry| entry.quiescence)
    }

    pub fn snapshot(&self) -> BindingTableSnapshot {
        lock(&self.inner).snapshot()
    }

    pub fn memory_snapshot(&self) -> BindingMemorySnapshot {
        self.snapshot_and_memory().1
    }

    fn snapshot_and_memory(&self) -> (BindingTableSnapshot, BindingMemorySnapshot) {
        let table = lock(&self.inner);
        let snapshot = table.snapshot();
        let stopped_process_suspended_lease_bytes = size_of::<SuspendedBindingLease>() as u64;
        let stopped_table_arc_pointer_bytes = size_of::<Arc<Mutex<BindingTableInner>>>() as u64;
        let stopped_binding_id_bytes = size_of::<BindingId>() as u64;
        let stopped_activation_kind_bytes = size_of::<ActivationLeaseKind>() as u64;
        let stopped_exit_kind_owner_bytes = size_of::<Option<BindingExitKind>>() as u64;
        let stopped_active_text_lease_owner_bytes = size_of::<TextActiveLease>() as u64;
        let stopped_field_bytes = stopped_table_arc_pointer_bytes
            .checked_add(stopped_binding_id_bytes)
            .and_then(|bytes| bytes.checked_add(stopped_activation_kind_bytes))
            .and_then(|bytes| bytes.checked_add(stopped_exit_kind_owner_bytes))
            .and_then(|bytes| bytes.checked_add(stopped_active_text_lease_owner_bytes))
            .expect("fixed stopped-owner field sizes fit in u64");
        let memory = BindingMemorySnapshot {
            table_owner_bytes: size_of::<Self>() as u64,
            table_provenance_payload_bytes: size_of::<BindingTableOwner>() as u64,
            table_mutex_payload_bytes: size_of::<Mutex<BindingTableInner>>() as u64,
            route_vec_owner_bytes: size_of::<Vec<ModuleRoute>>() as u64,
            route_initialized_bytes: u64::try_from(
                table.routes.len().saturating_mul(size_of::<ModuleRoute>()),
            )
            .unwrap_or(u64::MAX),
            route_capacity_bytes: u64::try_from(
                table
                    .routes
                    .capacity()
                    .saturating_mul(size_of::<ModuleRoute>()),
            )
            .unwrap_or(u64::MAX),
            entry_vec_owner_bytes: size_of::<Vec<BindingEntry>>() as u64,
            entry_initialized_bytes: u64::try_from(
                table
                    .entries
                    .len()
                    .saturating_mul(size_of::<BindingEntry>()),
            )
            .unwrap_or(u64::MAX),
            entry_capacity_bytes: u64::try_from(
                table
                    .entries
                    .capacity()
                    .saturating_mul(size_of::<BindingEntry>()),
            )
            .unwrap_or(u64::MAX),
            publication_token_owner_bytes: size_of::<BindingPublicationToken>() as u64,
            binding_id_bytes: size_of::<BindingId>() as u64,
            binding_entry_inline_owner_bytes: size_of::<BindingEntry>() as u64,
            active_frame_lease_owner_bytes: size_of::<ActiveFrameLease>() as u64,
            stopped_process_suspended_lease_bytes,
            stopped_table_arc_pointer_bytes,
            stopped_binding_id_bytes,
            stopped_activation_kind_bytes,
            stopped_exit_kind_owner_bytes,
            stopped_active_text_lease_owner_bytes,
            stopped_layout_padding_bytes: stopped_process_suspended_lease_bytes
                .checked_sub(stopped_field_bytes)
                .expect("stopped-owner fields fit within their owner"),
            exit_record_lease_owner_bytes: size_of::<ExitRecordLease>() as u64,
            statepoint_lease_owner_bytes: size_of::<StatepointLease>() as u64,
            exact_generation_lease_owner_bytes: size_of::<ExactGenerationLease>() as u64,
            semantic_material_payload_bytes: snapshot.semantic_material_bytes,
            binding_owner_extent_bytes: snapshot.binding_owner_extent_bytes,
            current_copy_native_handle_payload_bytes: (2 * size_of::<usize>()) as u64,
            production_process_added_bytes: 0,
        };
        (snapshot, memory)
    }
}

#[derive(Clone, Copy)]
enum EntryRoute {
    External,
    Dynamic,
}

impl BindingTableInner {
    fn route_index_or_insert(&mut self, module: ModuleId) -> usize {
        if let Some(index) = self.routes.iter().position(|route| route.module == module) {
            index
        } else {
            self.routes.push(ModuleRoute {
                module,
                route_generation: 1,
                current: None,
                old: None,
            });
            self.routes.len() - 1
        }
    }

    fn authenticate(&self, id: &BindingId) -> Result<(), BindingPublicationError> {
        if id.owner != self.owner {
            return Err(BindingPublicationError::ForeignBindingId);
        }
        Ok(())
    }

    fn entry(&self, id: &BindingId) -> Result<&BindingEntry, BindingPublicationError> {
        self.authenticate(id)?;
        self.entries
            .iter()
            .find(|entry| entry.id == *id)
            .ok_or(BindingPublicationError::BindingUnavailable)
    }

    fn entry_mut(&mut self, id: &BindingId) -> Result<&mut BindingEntry, BindingPublicationError> {
        self.authenticate(id)?;
        self.entries
            .iter_mut()
            .find(|entry| entry.id == *id)
            .ok_or(BindingPublicationError::BindingUnavailable)
    }

    fn check_entry_gate(&mut self) -> Result<(), BindingPublicationError> {
        if self.lifecycle != VmLifecycle::Open {
            counter_inc!(self.counters, closing_blocked_entries);
            return Err(BindingPublicationError::EntryBlocked(
                BindingAdmissionGate::VmClosing,
            ));
        }
        if self.observability_blocked {
            counter_inc!(self.counters, observability_blocked_entries);
            return Err(BindingPublicationError::EntryBlocked(
                BindingAdmissionGate::ObservabilityBlocked,
            ));
        }
        Ok(())
    }

    fn finish_close_if_empty(&mut self) {
        if self.lifecycle == VmLifecycle::Closing && self.entries.is_empty() {
            self.lifecycle = VmLifecycle::Closed;
            counter_inc!(self.counters, vm_close_completions);
        }
    }

    fn snapshot(&self) -> BindingTableSnapshot {
        let mut current_bindings = 0;
        let mut old_bindings = 0;
        let mut soft_purge_checking_bindings = 0;
        let mut purging_bindings = 0;
        let mut retired_bindings = 0;
        let mut quiescence = BindingQuiescence::default();
        let mut semantic_material_bytes = 0_u64;
        let mut binding_owner_extent_bytes = 0_u64;
        let mut memory_accounting_saturated = false;
        for entry in &self.entries {
            match entry.state {
                BindingState::Current => current_bindings += 1,
                BindingState::Old => old_bindings += 1,
                BindingState::SoftPurgeChecking => soft_purge_checking_bindings += 1,
                BindingState::Purging => purging_bindings += 1,
                BindingState::Retired => retired_bindings += 1,
            }
            quiescence.active = quiescence.active.saturating_add(entry.quiescence.active);
            quiescence.suspended = quiescence
                .suspended
                .saturating_add(entry.quiescence.suspended);
            quiescence.exit_records = quiescence
                .exit_records
                .saturating_add(entry.quiescence.exit_records);
            quiescence.statepoints = quiescence
                .statepoints
                .saturating_add(entry.quiescence.statepoints);
            quiescence.exact_generation_references = quiescence
                .exact_generation_references
                .saturating_add(entry.quiescence.exact_generation_references);
            if let Some(next) =
                semantic_material_bytes.checked_add(entry.memory.semantic_material_bytes)
            {
                semantic_material_bytes = next;
            } else {
                semantic_material_bytes = u64::MAX;
                memory_accounting_saturated = true;
            }
            if let Some(next) =
                binding_owner_extent_bytes.checked_add(entry.memory.owner_extent_bytes)
            {
                binding_owner_extent_bytes = next;
            } else {
                binding_owner_extent_bytes = u64::MAX;
                memory_accounting_saturated = true;
            }
        }
        BindingTableSnapshot {
            id: self.id,
            lifecycle: self.lifecycle,
            observability_blocked: self.observability_blocked,
            counters: self.counters.clone(),
            memory_accounting_saturated,
            current_bindings,
            old_bindings,
            soft_purge_checking_bindings,
            purging_bindings,
            retired_bindings,
            quiescence,
            semantic_material_bytes,
            binding_owner_extent_bytes,
            route_len: u64::try_from(self.routes.len()).unwrap_or(u64::MAX),
            route_capacity: u64::try_from(self.routes.capacity()).unwrap_or(u64::MAX),
            entry_len: u64::try_from(self.entries.len()).unwrap_or(u64::MAX),
            entry_capacity: u64::try_from(self.entries.capacity()).unwrap_or(u64::MAX),
        }
    }
}

fn acquire_activation(
    table: &mut BindingTableInner,
    table_arc: &Arc<Mutex<BindingTableInner>>,
    id: BindingId,
) -> Result<ActiveFrameLease, BindingPublicationError> {
    let text = table.entry(&id)?.text.clone();
    let text_lease = text.acquire_active_lease()?;
    let entry = table.entry_mut(&id)?;
    entry.quiescence.active = entry
        .quiescence
        .active
        .checked_add(1)
        .ok_or(BindingPublicationError::CounterOverflow)?;
    counter_inc!(table.counters, activation_lease_acquires);
    Ok(ActiveFrameLease {
        core: Some(ActivationLeaseCore {
            table: Arc::clone(table_arc),
            binding: id,
            kind: ActivationLeaseKind::Active,
            exit_kind: None,
            _text_lease: text_lease,
        }),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivationLeaseKind {
    Active,
    Suspended,
    ExitRecord,
}

struct ActivationLeaseCore {
    table: Arc<Mutex<BindingTableInner>>,
    binding: BindingId,
    kind: ActivationLeaseKind,
    exit_kind: Option<BindingExitKind>,
    _text_lease: TextActiveLease,
}

impl ActivationLeaseCore {
    fn transition(&mut self, next: ActivationLeaseKind) -> Result<(), BindingPublicationError> {
        let mut table = lock(&self.table);
        let entry = table.entry_mut(&self.binding)?;
        match (self.kind, next) {
            (ActivationLeaseKind::Active, ActivationLeaseKind::Suspended) => {
                let next = entry
                    .quiescence
                    .suspended
                    .checked_add(1)
                    .ok_or(BindingPublicationError::CounterOverflow)?;
                debug_assert!(entry.quiescence.active > 0);
                entry.quiescence.active -= 1;
                entry.quiescence.suspended = next;
                counter_inc!(table.counters, active_to_suspended);
            }
            (ActivationLeaseKind::Suspended, ActivationLeaseKind::Active) => {
                let next = entry
                    .quiescence
                    .active
                    .checked_add(1)
                    .ok_or(BindingPublicationError::CounterOverflow)?;
                debug_assert!(entry.quiescence.suspended > 0);
                entry.quiescence.suspended -= 1;
                entry.quiescence.active = next;
                counter_inc!(table.counters, suspended_to_active);
            }
            (ActivationLeaseKind::Active, ActivationLeaseKind::ExitRecord) => {
                let next = entry
                    .quiescence
                    .exit_records
                    .checked_add(1)
                    .ok_or(BindingPublicationError::CounterOverflow)?;
                debug_assert!(entry.quiescence.active > 0);
                entry.quiescence.active -= 1;
                entry.quiescence.exit_records = next;
                counter_inc!(table.counters, active_to_exit_record);
            }
            _ => return Err(BindingPublicationError::IllegalTransition),
        }
        self.kind = next;
        Ok(())
    }
}

impl Drop for ActivationLeaseCore {
    fn drop(&mut self) {
        let mut table = lock(&self.table);
        let Ok(entry) = table.entry_mut(&self.binding) else {
            return;
        };
        match self.kind {
            ActivationLeaseKind::Active => {
                debug_assert!(entry.quiescence.active > 0);
                entry.quiescence.active -= 1;
            }
            ActivationLeaseKind::Suspended => {
                debug_assert!(entry.quiescence.suspended > 0);
                entry.quiescence.suspended -= 1;
                counter_inc!(table.counters, suspended_materializations);
            }
            ActivationLeaseKind::ExitRecord => {
                debug_assert!(entry.quiescence.exit_records > 0);
                entry.quiescence.exit_records -= 1;
                counter_inc!(table.counters, exit_record_consumes);
            }
        }
        counter_inc!(table.counters, activation_lease_releases);
    }
}

pub struct ActiveFrameLease {
    core: Option<ActivationLeaseCore>,
}

impl ActiveFrameLease {
    pub fn binding(&self) -> BindingId {
        self.core
            .as_ref()
            .expect("active lease retains its core")
            .binding
            .clone()
    }

    pub fn inherited_local_call(&self) {
        let core = self.core.as_ref().expect("active lease retains its core");
        counter_inc!(lock(&core.table).counters, inherited_local_calls);
    }

    pub fn suspend(mut self) -> Result<SuspendedBindingLease, BindingPublicationError> {
        let mut core = self.core.take().expect("active lease retains its core");
        core.transition(ActivationLeaseKind::Suspended)?;
        Ok(SuspendedBindingLease { core: Some(core) })
    }

    pub fn into_exit_record(
        mut self,
        kind: BindingExitKind,
    ) -> Result<ExitRecordLease, BindingPublicationError> {
        let mut core = self.core.take().expect("active lease retains its core");
        core.transition(ActivationLeaseKind::ExitRecord)?;
        core.exit_kind = Some(kind);
        let mut table = lock(&core.table);
        match kind {
            BindingExitKind::Deopt => counter_inc!(table.counters, deopt_exit_records),
            BindingExitKind::Yield => counter_inc!(table.counters, yield_exit_records),
            BindingExitKind::Error => counter_inc!(table.counters, error_exit_records),
            BindingExitKind::ProcessExit => counter_inc!(table.counters, process_exit_records),
        }
        drop(table);
        Ok(ExitRecordLease { core: Some(core) })
    }

    pub fn acquire_statepoint(&self) -> Result<StatepointLease, BindingPublicationError> {
        let core = self.core.as_ref().expect("active lease retains its core");
        let mut table = lock(&core.table);
        let entry = table.entry_mut(&core.binding)?;
        entry.quiescence.statepoints = entry
            .quiescence
            .statepoints
            .checked_add(1)
            .ok_or(BindingPublicationError::CounterOverflow)?;
        counter_inc!(table.counters, statepoint_lease_acquires);
        Ok(StatepointLease {
            core: Some(OpaqueLeaseCore {
                table: Arc::clone(&core.table),
                binding: core.binding.clone(),
                kind: OpaqueLeaseKind::Statepoint,
            }),
        })
    }
}

pub struct SuspendedBindingLease {
    core: Option<ActivationLeaseCore>,
}

impl SuspendedBindingLease {
    pub fn binding(&self) -> BindingId {
        self.core
            .as_ref()
            .expect("suspended lease retains its core")
            .binding
            .clone()
    }

    pub fn resume(mut self) -> Result<ActiveFrameLease, BindingPublicationError> {
        let mut core = self.core.take().expect("suspended lease retains its core");
        core.transition(ActivationLeaseKind::Active)?;
        Ok(ActiveFrameLease { core: Some(core) })
    }

    pub fn materialize(mut self) {
        drop(self.core.take());
    }
}

pub struct ExitRecordLease {
    core: Option<ActivationLeaseCore>,
}

impl ExitRecordLease {
    pub fn binding(&self) -> BindingId {
        self.core
            .as_ref()
            .expect("exit-record lease retains its core")
            .binding
            .clone()
    }

    pub fn kind(&self) -> BindingExitKind {
        self.core
            .as_ref()
            .and_then(|core| core.exit_kind)
            .expect("exit-record lease retains its kind")
    }

    pub fn consume(mut self) {
        drop(self.core.take());
    }
}

#[derive(Clone, Copy)]
enum OpaqueLeaseKind {
    Statepoint,
    ExactGeneration,
}

struct OpaqueLeaseCore {
    table: Arc<Mutex<BindingTableInner>>,
    binding: BindingId,
    kind: OpaqueLeaseKind,
}

impl Drop for OpaqueLeaseCore {
    fn drop(&mut self) {
        let mut table = lock(&self.table);
        let Ok(entry) = table.entry_mut(&self.binding) else {
            return;
        };
        match self.kind {
            OpaqueLeaseKind::Statepoint => {
                debug_assert!(entry.quiescence.statepoints > 0);
                entry.quiescence.statepoints -= 1;
                counter_inc!(table.counters, statepoint_lease_releases);
            }
            OpaqueLeaseKind::ExactGeneration => {
                debug_assert!(entry.quiescence.exact_generation_references > 0);
                entry.quiescence.exact_generation_references -= 1;
                counter_inc!(table.counters, exact_generation_lease_releases);
            }
        }
    }
}

pub struct StatepointLease {
    core: Option<OpaqueLeaseCore>,
}

impl StatepointLease {
    pub fn release(mut self) {
        drop(self.core.take());
    }
}

pub struct ExactGenerationLease {
    core: Option<OpaqueLeaseCore>,
}

impl ExactGenerationLease {
    pub fn release(mut self) {
        drop(self.core.take());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeLifetimeMemoryUnavailable {
    ShadowAllocationHeadersAndAlignment,
    ShadowArcControlBlocks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeLifetimeProductionBlocker {
    CopyRawNativeCodeHandleHasImplicitContextLifetime,
    VmNeutralDirectTargetClosureForEveryDefinition,
    BackendOwnsIndependentlyReclaimableText,
    EveryEntryResumeAndDispatchPathCarriesLease,
    Ra6StatepointAndExactGenerationQuiescence,
    CompactStoppedTokenRepresentationAndDensity,
    ShadowMutexArcProtocolIsNotSelectedProductionDesign,
}

pub const STOPPED_TOKEN_DENSITY_PROCESS_COUNTS: [u64; 3] = [10_000, 100_000, 1_000_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoppedTokenDensityProjection {
    pub suspended_processes: u64,
    pub shadow_owner_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeLifetimeTournamentPacket {
    pub protocol: &'static str,
    pub scope: &'static str,
    pub selected_for_production: bool,
    pub disabled_path_cost: &'static str,
    pub text: TextStoreSnapshot,
    pub bindings: BindingTableSnapshot,
    pub binding_memory: BindingMemorySnapshot,
    pub stopped_token_density_gate: &'static str,
    pub stopped_token_density: [StoppedTokenDensityProjection; 3],
    pub unavailable: [CodeLifetimeMemoryUnavailable; 2],
    pub production_blockers: [CodeLifetimeProductionBlocker; 7],
}

impl CodeLifetimeTournamentPacket {
    pub fn conserves(&self) -> bool {
        let text = &self.text;
        let compile_classified = text
            .counters
            .published_hits
            .saturating_add(text.counters.builders_admitted)
            .saturating_add(text.counters.build_joiners)
            .saturating_add(text.counters.entry_cap_bypasses)
            .saturating_add(text.counters.byte_cap_bypasses)
            .saturating_add(text.counters.metadata_cap_bypasses)
            .saturating_add(text.counters.outcome_cap_bypasses)
            .saturating_add(text.counters.zero_budget_rejections)
            .saturating_add(text.counters.closed_store_rejections)
            .saturating_add(text.counters.generation_exhaustions);
        let builds_classified = text
            .counters
            .build_successes
            .saturating_add(text.counters.backend_rejections)
            .saturating_add(text.counters.validation_rejections)
            .saturating_add(text.counters.oversized_rejections)
            .saturating_add(text.counters.builder_cancellations)
            .saturating_add(text.counters.close_cancellations)
            .saturating_add(text.building_entries);
        let live_entries = text
            .building_entries
            .saturating_add(text.published_entries)
            .saturating_add(text.retiring_entries);
        let text_bytes = text
            .reserved_build_bytes
            .saturating_add(text.published_jit_bytes)
            .saturating_add(text.published_linked_bytes)
            .saturating_add(text.retiring_bytes);
        let payload_bytes_conserve = text.counters.payload_bytes_reserved
            == text
                .counters
                .payload_bytes_released
                .saturating_add(text_bytes);
        let identity_metadata_conserves = text.counters.identity_metadata_bytes_admitted
            == text
                .counters
                .identity_metadata_bytes_released
                .saturating_add(text.identity_metadata_bytes);
        let outcome_slots_conserve = text.counters.outcome_slots_acquired
            == text
                .counters
                .outcome_slots_released
                .saturating_add(text.live_outcome_slots);
        let outcome_joiners_conserve = text.counters.build_joiners
            == text
                .counters
                .build_join_releases
                .saturating_add(text.live_outcome_joiners);
        let fixed_store_metadata_conserves = text.store_base_metadata_bytes
            == text
                .store_mutex_payload_bytes
                .saturating_add(text.entry_slot_capacity_bytes)
                .saturating_add(text.outcome_slot_capacity_bytes);
        let binding_leases_conserve = text.counters.binding_lease_acquires
            == text
                .counters
                .binding_lease_releases
                .saturating_add(text.live_binding_leases);
        let text_activation_leases_conserve = text.counters.active_text_lease_acquires
            == text
                .counters
                .active_text_lease_releases
                .saturating_add(text.live_active_text_leases);
        let bindings = &self.bindings;
        let activation_leases_conserve = bindings.counters.activation_lease_acquires
            == bindings
                .counters
                .activation_lease_releases
                .saturating_add(bindings.quiescence.activation_leases());
        let statepoint_leases_conserve = bindings.counters.statepoint_lease_acquires
            == bindings
                .counters
                .statepoint_lease_releases
                .saturating_add(bindings.quiescence.statepoints);
        let exact_generation_leases_conserve = bindings.counters.exact_generation_lease_acquires
            == bindings
                .counters
                .exact_generation_lease_releases
                .saturating_add(bindings.quiescence.exact_generation_references);
        let stopped_density_conserves = self
            .stopped_token_density
            .iter()
            .zip(STOPPED_TOKEN_DENSITY_PROCESS_COUNTS)
            .all(|(projection, suspended_processes)| {
                projection.suspended_processes == suspended_processes
                    && suspended_processes
                        .checked_mul(self.binding_memory.stopped_process_suspended_lease_bytes)
                        .is_some_and(|bytes| bytes == projection.shadow_owner_bytes)
            });
        let exit_records_classified = bindings
            .counters
            .deopt_exit_records
            .saturating_add(bindings.counters.yield_exit_records)
            .saturating_add(bindings.counters.error_exit_records)
            .saturating_add(bindings.counters.process_exit_records);

        !text.counters.saturated
            && !bindings.counters.saturated
            && !bindings.memory_accounting_saturated
            && text.counters.compile_requests == compile_classified
            && text.counters.builders_admitted == builds_classified
            && text.counters.building_transitions == text.counters.builders_admitted
            && text.counters.validated_transitions == text.counters.build_successes
            && text.counters.published_transitions == text.counters.build_successes
            && text.counters.rejected_transitions
                == text
                    .counters
                    .backend_rejections
                    .saturating_add(text.counters.validation_rejections)
                    .saturating_add(text.counters.oversized_rejections)
                    .saturating_add(text.counters.builder_cancellations)
                    .saturating_add(text.counters.close_cancellations)
            && live_entries <= text.limits.max_entries
            && text_bytes <= text.limits.max_bytes
            && text.peak_entries <= text.limits.max_entries
            && text.peak_accounted_bytes <= text.limits.max_bytes
            && text.accounted_metadata_bytes <= text.limits.max_metadata_bytes
            && text.peak_accounted_metadata_bytes <= text.limits.max_metadata_bytes
            && text.live_outcome_slots <= text.limits.max_outcomes
            && text.entry_slots_len == live_entries
            && text.entry_slots_capacity >= text.entry_slots_len
            && text.outcome_slots_len == text.limits.max_outcomes
            && text.outcome_slots_capacity >= text.outcome_slots_len
            && payload_bytes_conserve
            && identity_metadata_conserves
            && outcome_slots_conserve
            && outcome_joiners_conserve
            && fixed_store_metadata_conserves
            && binding_leases_conserve
            && text_activation_leases_conserve
            && bindings.counters.staged_transitions == bindings.counters.current_transitions
            && activation_leases_conserve
            && bindings.counters.active_to_exit_record == exit_records_classified
            && statepoint_leases_conserve
            && exact_generation_leases_conserve
            && stopped_density_conserves
            && self.binding_memory.route_initialized_bytes
                <= self.binding_memory.route_capacity_bytes
            && self.binding_memory.entry_initialized_bytes
                <= self.binding_memory.entry_capacity_bytes
            && self.binding_memory.production_process_added_bytes == 0
    }
}

pub fn capture_code_lifetime_tournament(
    text: &TextArtifactStore,
    bindings: &CodeBindingTable,
) -> CodeLifetimeTournamentPacket {
    let (binding_snapshot, binding_memory) = bindings.snapshot_and_memory();
    let stopped_lease_bytes = binding_memory.stopped_process_suspended_lease_bytes;
    CodeLifetimeTournamentPacket {
        protocol: "explicit_host_text_and_vm_generation_binding_shadow_v3",
        scope: "protocol_candidate_only_no_native_publication_or_reclaim",
        selected_for_production: false,
        disabled_path_cost: "feature_off_has_no_field_branch_counter_store_lock_arc_or_process_seam",
        text: text.snapshot(),
        bindings: binding_snapshot,
        binding_memory,
        stopped_token_density_gate: "compare compact stopped-only tokens at 10k_100k_1m_suspended_processes_with_zero_universal_process_bytes_before_selection",
        stopped_token_density: STOPPED_TOKEN_DENSITY_PROCESS_COUNTS.map(|suspended_processes| {
            StoppedTokenDensityProjection {
                suspended_processes,
                shadow_owner_bytes: suspended_processes
                    .checked_mul(stopped_lease_bytes)
                    .expect("fixed stopped-owner density projections fit in u64"),
            }
        }),
        unavailable: [
            CodeLifetimeMemoryUnavailable::ShadowAllocationHeadersAndAlignment,
            CodeLifetimeMemoryUnavailable::ShadowArcControlBlocks,
        ],
        production_blockers: [
            CodeLifetimeProductionBlocker::CopyRawNativeCodeHandleHasImplicitContextLifetime,
            CodeLifetimeProductionBlocker::VmNeutralDirectTargetClosureForEveryDefinition,
            CodeLifetimeProductionBlocker::BackendOwnsIndependentlyReclaimableText,
            CodeLifetimeProductionBlocker::EveryEntryResumeAndDispatchPathCarriesLease,
            CodeLifetimeProductionBlocker::Ra6StatepointAndExactGenerationQuiescence,
            CodeLifetimeProductionBlocker::CompactStoppedTokenRepresentationAndDensity,
            CodeLifetimeProductionBlocker::ShadowMutexArcProtocolIsNotSelectedProductionDesign,
        ],
    }
}

#[cfg(test)]
mod counter_tests {
    use super::{BindingCounters, TextStoreCounters};

    #[test]
    fn diagnostic_counters_saturate_and_report_lost_precision() {
        let mut text = TextStoreCounters {
            compile_requests: u64::MAX,
            ..TextStoreCounters::default()
        };
        counter_inc!(text, compile_requests);
        assert_eq!(text.compile_requests, u64::MAX);
        assert!(text.saturated);

        let mut bindings = BindingCounters {
            publication_clears: u64::MAX - 1,
            ..BindingCounters::default()
        };
        counter_add!(bindings, publication_clears, 2);
        assert_eq!(bindings.publication_clears, u64::MAX);
        assert!(bindings.saturated);
    }
}
