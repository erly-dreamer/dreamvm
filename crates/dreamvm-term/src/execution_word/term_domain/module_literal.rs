//! Destination-owned activation of one portable module term image.

#[cfg(test)]
thread_local! {
    static RESERVATION_FAILURE_AFTER: core::cell::Cell<Option<usize>> = const {
        core::cell::Cell::new(None)
    };
}

use core::fmt;
use std::collections::HashMap;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use erly_etf::{BigInt as EtfBigInt, NativeRecord, NewFun, Sign as EtfSign, Term as EtfTerm};
use erly_symbols::Atom;
use num_bigint::{BigInt as NumBigInt, Sign as NumBigIntSign};

use crate::binary_storage::BinaryStorage;
use crate::vm_identity::IdentityClassificationError;
use crate::{
    AtomIndex, OtpUtfSizingRole, OwnedBitstringBytes, Pid, Port, Ref, RegionSetNumber,
    VmIdentityDomain, atom_registry,
};
use crate::{BinaryBuilder, BuildError, BuildFlags};

use super::super::AtomResolver;
use super::super::fragment_lifecycle::{
    ModuleLiteralImportPreparationRejection, ModuleLiteralManifestEntry,
    ModuleLiteralSourceQualification, PreparedSharedModuleLiteralImport, ResidentLiteralArea,
};
use super::super::hamt_layout::{HamtRouteLayout, HamtRouteNode};
use super::super::otp_internal_hash::{OtpHashEntryRole, OtpMapHashPath};
use super::super::persistent_map::{PersistentRoot, PortableImmediate};
use super::super::persistent_map_store::{
    CanonicalFragmentMapSchedule, CanonicalSmall, ExactMapKeySemanticSource,
    ModuleLiteralFragmentMapBuildPlan, ModuleLiteralMapRepresentation, PERSISTENT_FLAT_MAP_LIMIT,
    PersistentMapRejection, PersistentMapStore, PersistentNestedStoreEdge,
    PersistentSemanticForest, PersistentSemanticForestRoot, PreparedSemanticFlatMapView,
    PreparedSemanticObject, SemanticObjectHeader, SemanticScalar, SemanticValue,
    copy_semantic_binary, lexical_binary_bit_len, lexical_callable_arity, lexical_exact_f64,
    lexical_fconv_f64, lexical_function_arity_argument, lexical_is_tagged_tuple,
    lexical_otp_utf_sizing_role, lexical_term_class, prepare_module_literal_fragment_map_schedule,
};
use super::super::persistent_map_store::{
    lexical_push_binary, lexical_push_float, lexical_push_integer,
};
use super::super::{
    BINARY_WINDOW_INLINE, BINARY_WINDOW_LEASED, ExecutionWordError, FragmentBigIntSign,
    FragmentBuildRejection, FragmentLeaseIdRejection, FragmentNumericPayloadRejection,
    FragmentObjectShape, FragmentReferenceKind, FragmentRootShape, FragmentShareRejection,
    FragmentStorageWord, FragmentStorageWordError, LexicalFconvF64, LexicalFunctionArityArgument,
    LexicalTermClass, ObjectKind, RegionSetExactImmediate, RegionSetExactProbe,
    RegionSetTermProjectionRejection, SegmentId, SharedFragmentRoot,
    StructuralFragmentSealRejection, UniqueFragmentIdentity, WordCount, WordOffset,
    execution_word_proof, prepare_activated_module_literal_hamt_cohort,
};
use super::{SchedulerTermLease, ScopedModuleActivationLease};

#[cfg(test)]
use super::super::persistent_map::PersistentMapPairRoot;
#[cfg(test)]
use super::super::persistent_map_store::{
    exact_semantic_compare_for_test, exact_semantic_equal, semantic_hash_with,
};

const FRAGMENT_SEGMENT: u32 = 1;
const FUN_METADATA_WORDS: usize = 14;

/// Portable zero-environment local-fun metadata from one validated module row.
#[doc(hidden)]
pub struct ModuleLiteralLocalFun {
    module: Atom,
    function: Atom,
    arity: u32,
    fun_label: u32,
    index: u32,
    old_index: i32,
    old_uniq: u32,
    new_uniq: Option<[u8; 16]>,
}

impl ModuleLiteralLocalFun {
    /// Retain one exact portable FunT row without a VM owner.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        module: Atom,
        function: Atom,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: Option<[u8; 16]>,
    ) -> Self {
        Self {
            module,
            function,
            arity,
            fun_label,
            index,
            old_index,
            old_uniq,
            new_uniq,
        }
    }
}

enum ModuleLiteralInputStorage<'image> {
    Etf(&'image EtfTerm),
    LocalFun(&'image ModuleLiteralLocalFun),
}

/// One borrowed entry in a portable module term image.
#[doc(hidden)]
pub struct ModuleLiteralInput<'image> {
    storage: ModuleLiteralInputStorage<'image>,
}

/// Exact code-server reservation that owns one literal activation.
///
/// The pair is minted before activation starts and remains unique across code
/// servers and generations. Keeping it explicit avoids a process-global
/// counter and makes role qualification part of the same reserved authority
/// that publishes the executable module.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleLiteralActivationIdentity {
    code_server: NonZeroU64,
    generation: NonZeroU64,
}

impl ModuleLiteralActivationIdentity {
    /// Bind one already reserved code-server generation.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(code_server: NonZeroU64, generation: NonZeroU64) -> Self {
        Self {
            code_server,
            generation,
        }
    }
}

impl<'image> ModuleLiteralInput<'image> {
    /// Borrow one canonical ETF graph.
    #[must_use]
    pub const fn etf(term: &'image EtfTerm) -> Self {
        Self {
            storage: ModuleLiteralInputStorage::Etf(term),
        }
    }

    /// Borrow one validated zero-environment local-fun row.
    #[must_use]
    pub const fn local_fun(fun: &'image ModuleLiteralLocalFun) -> Self {
        Self {
            storage: ModuleLiteralInputStorage::LocalFun(fun),
        }
    }
}

/// Immutable, VM-qualified roots for one complete activated module image.
#[doc(hidden)]
#[must_use = "an activated module literal cohort must remain with its module generation"]
pub struct ActivatedModuleLiteralCohort {
    state: Arc<ActivatedModuleLiteralState>,
}

/// Validated public root coordinate inside an activated `ResidentLiteralArea`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicLiteralAreaRoot {
    kind: super::super::ExternalKind,
    word_offset: u32,
}

impl PublicLiteralAreaRoot {
    /// Mint the owner-relative execution word for `one_based_binding_slot`.
    #[inline]
    #[must_use]
    pub fn external_word(self, one_based_binding_slot: u32) -> Option<super::super::ExecutionWord> {
        super::super::ExecutionWord::external(
            self.kind,
            one_based_binding_slot,
            u64::from(self.word_offset),
        )
        .ok()
    }
}

impl ActivatedModuleLiteralCohort {
    /// Borrow the immutable source area retained for runtime literal sharing.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_literal_area(&self) -> Option<&ResidentLiteralArea> {
        self.state.area.as_ref()
    }

    /// Resolve one role to a borrowable public root in [`Self::resident_literal_area`],
    /// rejecting inline roles, private map allocations, and copy-only descriptors.
    #[doc(hidden)]
    #[must_use]
    pub fn public_literal_area_root(
        &self,
        role: &ActivatedModuleLiteralRole,
    ) -> Option<PublicLiteralAreaRoot> {
        let area = self.state.area.as_ref()?;
        let selection = self.select_role(role)?;
        let mut out = None;
        let ok = selection
            .qualify_reused_roots_in_vm(
                true,
                |qualification, selection_vm, fragment, root| {
                    if let Some(candidate) = qualification.resident_area()
                        && candidate.same_source(area)
                        && candidate.belongs_to_vm(selection_vm)
                        && candidate.fragment_identity() == fragment
                        && candidate.contains_public_root(root)
                        && let Ok(word_offset) = u32::try_from(root.word_offset())
                    {
                        let kind = match root.root_shape() {
                            super::super::FragmentRootShape::Boxed => {
                                super::super::ExternalKind::Boxed
                            }
                            super::super::FragmentRootShape::Cons => {
                                super::super::ExternalKind::Cons
                            }
                        };
                        out = Some(PublicLiteralAreaRoot { kind, word_offset });
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                },
                |_| {},
            )
            .ok()?;
        ok.then_some(out).flatten()
    }

    /// Borrow the nonforgable semantic authority of this exact activation.
    ///
    /// The capability contains no owning `Arc` and cannot outlive this cohort.
    /// Its fields remain private so a caller cannot substitute census numbers
    /// or generation scalars for the exact activation state.
    #[doc(hidden)]
    #[must_use]
    pub fn lexical_semantic_capability(&self) -> ActivatedModuleLiteralSemanticCapability<'_> {
        ActivatedModuleLiteralSemanticCapability { state: &self.state }
    }
}

/// One borrowed, nonforgable authority for an activated literal cohort.
///
/// This type intentionally exposes no semantic topology, root, Store,
/// backing, portable ordinal, or identity scalar. The Task-cold operand
/// workspace accepts it only for one bounded lexical operation and
/// revalidates the same exact state on every fresh scheduler lease.
#[doc(hidden)]
pub struct ActivatedModuleLiteralSemanticCapability<'activation> {
    state: &'activation ActivatedModuleLiteralState,
}

impl ActivatedModuleLiteralSemanticCapability<'_> {
    pub(in crate::execution_word) fn qualification(
        &self,
    ) -> &Arc<ModuleLiteralSourceQualification> {
        &self.state.qualification
    }

    pub(in crate::execution_word) fn vm(&self) -> &VmIdentityDomain {
        &self.state.vm
    }
}

struct ActivatedModuleLiteralState {
    identity: ModuleLiteralActivationIdentity,
    qualification: Arc<ModuleLiteralSourceQualification>,
    vm: VmIdentityDomain,
    roles: Box<[ActivatedModuleLiteralRole]>,
    image_role_count: usize,
    roots: Box<[SharedFragmentRoot]>,
    area: Option<ResidentLiteralArea>,
    hamts: Option<Arc<ActivatedModuleLiteralHamtCohort>>,
    semantic: Arc<PersistentSemanticForest>,
}

/// One opaque dense role in an activated module literal image.
#[doc(hidden)]
pub struct ActivatedModuleLiteralRole {
    activation: Arc<ModuleLiteralSourceQualification>,
    ordinal: usize,
    storage: ActivatedModuleLiteralRoleStorage,
}

enum ActivatedModuleLiteralRoleStorage {
    Inline(ActivatedModuleLiteralInline),
    Fragment { root: usize },
    Hamt { root: usize, state_index: usize },
}

/// One non-cloneable lexical selection from an activated module generation.
#[doc(hidden)]
pub struct ActivatedModuleLiteralSelection<'activation> {
    state: &'activation ActivatedModuleLiteralState,
    storage: ActivatedModuleLiteralSelectionStorage<'activation>,
}

enum ActivatedModuleLiteralSelectionStorage<'activation> {
    Inline(ActivatedModuleLiteralInline),
    Role(&'activation ActivatedModuleLiteralRole),
}

#[derive(Clone, Copy)]
enum ActivatedModuleLiteralTermCoordinate {
    Root,
    Object(PreparedSemanticObject),
    Field {
        object: PreparedSemanticObject,
        index: usize,
    },
}

enum ActivatedModuleLiteralTermSource<'activation> {
    Small(i64),
    Atom(&'activation AtomIndex),
    EmptyTuple,
    Nil,
    Forest(PersistentSemanticForestRoot<'activation>),
}

/// One non-escaping semantic read of an exact activated module operand.
///
/// This view exposes only BEAM-visible scalar classification and semantic
/// operations. It cannot recover an image ordinal, Fragment root, Store,
/// backing, execution word, or owner capability.
#[doc(hidden)]
pub struct ActivatedModuleLiteralTermRef<'activation> {
    source: ActivatedModuleLiteralTermSource<'activation>,
    coordinate: ActivatedModuleLiteralTermCoordinate,
}

/// Stores built once for every large map in one activated literal backing.
///
/// This owner is a sibling of the Fragment backing. It never enters that
/// backing, which prevents a backing to Store to backing ownership cycle.
pub(in crate::execution_word) struct ActivatedModuleLiteralHamtCohort {
    source: UniqueFragmentIdentity,
    declared_root_count: usize,
    stores: Box<[Arc<PersistentMapStore>]>,
    semantic: Arc<PersistentSemanticForest>,
    semantic_root_offset: usize,
}

pub(in crate::execution_word) struct PreparedActivatedModuleLiteralHamtCohort {
    source: UniqueFragmentIdentity,
    declared_root_count: usize,
    stores: Box<[Arc<PersistentMapStore>]>,
}

impl PreparedActivatedModuleLiteralHamtCohort {
    pub(in crate::execution_word) fn new(
        source: UniqueFragmentIdentity,
        declared_root_count: usize,
        stores: Box<[Arc<PersistentMapStore>]>,
    ) -> Self {
        Self {
            source,
            declared_root_count,
            stores,
        }
    }

    fn stores(&self) -> &[Arc<PersistentMapStore>] {
        &self.stores
    }

    fn finish(
        self,
        semantic: Arc<PersistentSemanticForest>,
        semantic_root_offset: usize,
    ) -> Result<ActivatedModuleLiteralHamtCohort, PersistentMapRejection> {
        ActivatedModuleLiteralHamtCohort::new(
            self.source,
            self.declared_root_count,
            self.stores,
            semantic,
            semantic_root_offset,
        )
    }
}

impl ActivatedModuleLiteralHamtCohort {
    pub(in crate::execution_word) fn new(
        source: UniqueFragmentIdentity,
        declared_root_count: usize,
        stores: Box<[Arc<PersistentMapStore>]>,
        semantic: Arc<PersistentSemanticForest>,
        semantic_root_offset: usize,
    ) -> Result<Self, PersistentMapRejection> {
        let semantic_root_end = semantic_root_offset
            .checked_add(stores.len())
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        for root in semantic_root_offset..semantic_root_end {
            semantic.validate_root(root)?;
        }
        Ok(Self {
            source,
            declared_root_count,
            stores,
            semantic,
            semantic_root_offset,
        })
    }

    pub(in crate::execution_word) fn matches_source(
        &self,
        source: UniqueFragmentIdentity,
        declared_root_count: usize,
        state_count: usize,
    ) -> bool {
        self.source == source
            && self.declared_root_count == declared_root_count
            && self.stores.len() == state_count
    }

    pub(in crate::execution_word) fn store(
        &self,
        state_index: usize,
    ) -> Option<&Arc<PersistentMapStore>> {
        self.stores.get(state_index)
    }

    #[cfg(test)]
    pub(in crate::execution_word) fn stores(&self) -> &[Arc<PersistentMapStore>] {
        &self.stores
    }

    pub(in crate::execution_word) fn semantic(
        &self,
        state_index: usize,
    ) -> Option<(&Arc<PersistentSemanticForest>, usize)> {
        self.store(state_index)?;
        self.semantic_root_offset
            .checked_add(state_index)
            .map(|root| (&self.semantic, root))
    }
}

pub(in crate::execution_word) enum PreparedModuleLiteralValueBatchRole {
    Inline(ActivatedModuleLiteralInline),
    SharedRoot { source: usize, root: usize },
}

/// Ordered activated values prepared for one atomic same-VM process import.
///
/// Exact activation states are grouped in first-seen order. Within one state,
/// repeated public-root identities name one selected source root while equal
/// values at distinct public loci remain distinct. No Fragment root, root
/// ordinal, packed word, Store, or backing owner is exposed.
#[doc(hidden)]
#[must_use = "a prepared module-literal batch must install or retire"]
pub struct PreparedModuleLiteralValueBatch {
    roles: Box<[PreparedModuleLiteralValueBatchRole]>,
    shared: Box<[PreparedSharedModuleLiteralImport]>,
    source_vm: Option<VmIdentityDomain>,
}

/// Why an ordered activated-literal batch could not enter destination prep.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleLiteralValueBatchPreparationRejection {
    Empty,
    SourceVmMismatch,
    InvalidRole,
    InvalidLineage,
    Storage,
}

#[derive(Clone)]
pub(crate) enum ActivatedModuleLiteralInline {
    Small(i64),
    Atom(AtomIndex),
    EmptyTuple,
    Nil,
}

impl ActivatedModuleLiteralCohort {
    #[cfg(test)]
    pub(in crate::execution_word) fn enable_literal_area_admission_for_test(&self) {
        if let Some(area) = &self.state.area {
            area.enable_admission()
                .expect("the test publisher enables an unpublished module area once");
        }
    }

    /// Number of portable image entries, including inline values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.state.image_role_count
    }

    /// Whether this module carries no term image entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.state.image_role_count == 0
    }

    /// Whether this cohort was activated in the exact VM domain.
    #[must_use]
    pub fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.state.vm.same_vm(vm)
    }

    /// Whether this cohort was minted for the exact reserved code generation.
    #[doc(hidden)]
    #[must_use]
    pub fn belongs_to_activation(&self, identity: ModuleLiteralActivationIdentity) -> bool {
        self.state.identity == identity
    }

    /// Borrow the complete opaque role image in activation order.
    #[doc(hidden)]
    #[must_use]
    pub fn roles(&self) -> &[ActivatedModuleLiteralRole] {
        &self.state.roles[..self.state.image_role_count]
    }

    /// Number of private record definitions retained beside the public image.
    #[doc(hidden)]
    #[must_use]
    pub fn record_definition_count(&self) -> usize {
        self.state.roles.len() - self.state.image_role_count
    }

    /// Select one private record definition from this exact activation.
    ///
    /// # Errors
    /// Rejects an index outside this module's retained definition suffix.
    #[doc(hidden)]
    pub fn select_record_definition(
        &self,
        index: usize,
    ) -> Result<ActivatedModuleLiteralSelection<'_>, ModuleLiteralValueBatchPreparationRejection>
    {
        let ordinal = self
            .state
            .image_role_count
            .checked_add(index)
            .ok_or(ModuleLiteralValueBatchPreparationRejection::InvalidRole)?;
        let role = self
            .state
            .roles
            .get(ordinal)
            .ok_or(ModuleLiteralValueBatchPreparationRejection::InvalidRole)?;
        self.select_role(role)
            .ok_or(ModuleLiteralValueBatchPreparationRejection::InvalidRole)
    }

    /// Bind one dense role borrowed from this exact activation.
    #[doc(hidden)]
    #[must_use]
    pub fn select_role<'activation>(
        &'activation self,
        role: &'activation ActivatedModuleLiteralRole,
    ) -> Option<ActivatedModuleLiteralSelection<'activation>> {
        let exact_role = self
            .state
            .roles
            .get(role.ordinal)
            .is_some_and(|expected| core::ptr::eq(expected, role));
        (exact_role && Arc::ptr_eq(&role.activation, &self.state.qualification)).then_some(
            ActivatedModuleLiteralSelection {
                state: &self.state,
                storage: ActivatedModuleLiteralSelectionStorage::Role(role),
            },
        )
    }

    /// Bind one already validated inline small to this exact activation.
    #[doc(hidden)]
    pub fn select_inline_small(
        &self,
        value: i64,
    ) -> Result<ActivatedModuleLiteralSelection<'_>, ExecutionWordError> {
        super::super::ExecutionWord::small(value)?;
        Ok(ActivatedModuleLiteralSelection {
            state: &self.state,
            storage: ActivatedModuleLiteralSelectionStorage::Inline(
                ActivatedModuleLiteralInline::Small(value),
            ),
        })
    }

    /// Bind one exact-owner packed atom to this exact activation.
    #[doc(hidden)]
    pub fn select_inline_atom(
        &self,
        atom: &AtomIndex,
    ) -> Result<ActivatedModuleLiteralSelection<'_>, ExecutionWordError> {
        super::super::ExecutionWord::atom(atom.index())?;
        Ok(ActivatedModuleLiteralSelection {
            state: &self.state,
            storage: ActivatedModuleLiteralSelectionStorage::Inline(
                ActivatedModuleLiteralInline::Atom(atom.clone()),
            ),
        })
    }

    /// Bind canonical nil to this exact activation.
    #[doc(hidden)]
    #[must_use]
    pub fn select_inline_nil(&self) -> ActivatedModuleLiteralSelection<'_> {
        ActivatedModuleLiteralSelection {
            state: &self.state,
            storage: ActivatedModuleLiteralSelectionStorage::Inline(
                ActivatedModuleLiteralInline::Nil,
            ),
        }
    }
}

fn map_semantic_projection_rejection(
    rejection: PersistentMapRejection,
) -> RegionSetTermProjectionRejection {
    match rejection {
        PersistentMapRejection::Storage { .. }
        | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
            RegionSetTermProjectionRejection::Allocation
        }
        _ => RegionSetTermProjectionRejection::OwnerStorageMalformed,
    }
}

impl ActivatedModuleLiteralTermRef<'_> {
    /// Runtime atom-table ordinal for a direct activated atom operand.
    ///
    /// Loader map-key ordering uses this only for its root Atom/Atom shortcut.
    /// Atoms reached through compound children continue to compare by name.
    pub(in crate::execution_word) fn loader_root_atom_registry_index(&self) -> Option<u32> {
        match (&self.source, self.coordinate) {
            (
                ActivatedModuleLiteralTermSource::Atom(atom),
                ActivatedModuleLiteralTermCoordinate::Root,
            ) => Some(atom.index()),
            _ => None,
        }
    }

    pub(in crate::execution_word) fn loader_object_field_value(
        &self,
        object: PreparedSemanticObject,
        index: usize,
    ) -> Result<SemanticValue<'_, PreparedSemanticObject>, PersistentMapRejection> {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.object_loader_field_value(object, index)
    }

    /// Project the BEAM-visible family without exposing storage identity.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn class(&self) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
        lexical_term_class(self).map_err(map_semantic_projection_rejection)
    }

    /// Project the exact OTP lexical role used by UTF construction sizing.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn otp_utf_sizing_role(
        &self,
    ) -> Result<OtpUtfSizingRole, RegionSetTermProjectionRejection> {
        lexical_otp_utf_sizing_role(self).map_err(map_semantic_projection_rejection)
    }

    /// Test one tuple's exact arity and leading canonical atom.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn is_tagged_tuple(
        &self,
        arity: usize,
        tag: &AtomIndex,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        lexical_is_tagged_tuple(self, arity, tag.atom().as_str())
            .map_err(map_semantic_projection_rejection)
    }

    /// Project only an exact finite floating-point value.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn exact_f64(&self) -> Result<Option<f64>, RegionSetTermProjectionRejection> {
        lexical_exact_f64(self).map_err(map_semantic_projection_rejection)
    }

    /// Apply OTP's numeric to floating-point conversion without allocation.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn fconv_f64(&self) -> Result<LexicalFconvF64, RegionSetTermProjectionRejection> {
        lexical_fconv_f64(self).map_err(map_semantic_projection_rejection)
    }

    /// Project the callable arity of one function value.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn callable_arity(&self) -> Result<Option<u32>, RegionSetTermProjectionRejection> {
        lexical_callable_arity(self).map_err(map_semantic_projection_rejection)
    }

    /// Classify one `is_function/2` arity operand without retaining its source.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn function_arity_argument(
        &self,
    ) -> Result<LexicalFunctionArityArgument, RegionSetTermProjectionRejection> {
        lexical_function_arity_argument(self).map_err(map_semantic_projection_rejection)
    }

    /// Project one signed small integer.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn as_small(&self) -> Result<Option<i64>, RegionSetTermProjectionRejection> {
        Ok(
            match self
                .root_value()
                .map_err(map_semantic_projection_rejection)?
            {
                SemanticValue::Scalar(SemanticScalar::Small(value)) => Some(value.value()),
                _ => None,
            },
        )
    }

    /// Project one activated numeric literal into host-owned scalar state.
    ///
    /// Binary construction performs this fallible allocation before a leading
    /// writable append becomes observable. The owned result retains no module
    /// storage coordinate or activation borrow.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn as_number(&self) -> Result<Option<RegionSetNumber>, RegionSetTermProjectionRejection> {
        let value = self
            .root_value()
            .map_err(map_semantic_projection_rejection)?;
        Ok(match value {
            SemanticValue::Scalar(SemanticScalar::Small(value)) => {
                Some(RegionSetNumber::Small(value.value()))
            }
            SemanticValue::Scalar(SemanticScalar::Float(value)) => {
                Some(RegionSetNumber::Float(f64::from_bits(value.0)))
            }
            SemanticValue::Scalar(SemanticScalar::BigInt(value)) => {
                let digit_count = value
                    .limb_count()
                    .checked_mul(2)
                    .ok_or(RegionSetTermProjectionRejection::Allocation)?;
                let mut digits = Vec::new();
                digits
                    .try_reserve_exact(digit_count)
                    .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                for index in 0..value.limb_count() {
                    let limb = value
                        .limb(index)
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    digits.push(limb as u32);
                    digits.push((limb >> 32) as u32);
                }
                while digits.last() == Some(&0) {
                    digits.pop();
                }
                let sign = if value.negative() {
                    NumBigIntSign::Minus
                } else {
                    NumBigIntSign::Plus
                };
                Some(RegionSetNumber::BigInt(NumBigInt::from_slice(
                    sign, &digits,
                )))
            }
            SemanticValue::Scalar(
                SemanticScalar::Atom(_)
                | SemanticScalar::LocalIdentity(_)
                | SemanticScalar::ExternalIdentity(_)
                | SemanticScalar::CanonicalIdentity(_)
                | SemanticScalar::Resource(_)
                | SemanticScalar::Binary(_)
                | SemanticScalar::EmptyTuple
                | SemanticScalar::Nil,
            )
            | SemanticValue::Object(_) => None,
        })
    }

    /// Copy one activated binary or bitstring for binary construction.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn owned_bitstring_bytes(
        &self,
    ) -> Result<Option<OwnedBitstringBytes>, RegionSetTermProjectionRejection> {
        let SemanticValue::Scalar(SemanticScalar::Binary(binary)) = self
            .root_value()
            .map_err(map_semantic_projection_rejection)?
        else {
            return Ok(None);
        };
        let (bytes, bit_len) =
            copy_semantic_binary(binary).map_err(map_semantic_projection_rejection)?;
        OwnedBitstringBytes::try_from_vec(bytes, bit_len)
            .map(Some)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)
    }

    /// Return the exact bit extent of one activated binary or bitstring.
    ///
    /// The immutable literal owner remains private and no payload bytes are
    /// copied during writable-construction sizing.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn bitstring_bit_len(&self) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        lexical_binary_bit_len(self).map_err(map_semantic_projection_rejection)
    }

    /// Stream one activated literal bitstring prefix into reserved tail bytes.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn push_bitstring_into(
        &self,
        builder: &mut BinaryBuilder<'_>,
        size_bits: Option<usize>,
        unit: u32,
    ) -> Result<Result<u64, BuildError>, RegionSetTermProjectionRejection> {
        lexical_push_binary(self, builder, size_bits, unit)
            .map_err(map_semantic_projection_rejection)
    }

    /// Stream one activated literal integer into reserved tail bytes.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn push_integer_into(
        &self,
        builder: &mut BinaryBuilder<'_>,
        bits: usize,
        flags: BuildFlags,
    ) -> Result<Result<(), BuildError>, RegionSetTermProjectionRejection> {
        lexical_push_integer(self, builder, bits, flags).map_err(map_semantic_projection_rejection)
    }

    /// Stream one activated literal number as a float into reserved tail bytes.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn push_float_into(
        &self,
        builder: &mut BinaryBuilder<'_>,
        bits: usize,
        flags: BuildFlags,
    ) -> Result<Result<(), BuildError>, RegionSetTermProjectionRejection> {
        lexical_push_float(self, builder, bits, flags).map_err(map_semantic_projection_rejection)
    }

    /// Borrow the canonical identity of a direct activated atom operand.
    ///
    /// Compound literal roles and child coordinates return `None`; they retain
    /// their ordinary semantic projection path.
    #[doc(hidden)]
    #[must_use]
    pub fn direct_atom(&self) -> Option<&Atom> {
        match (&self.source, self.coordinate) {
            (
                ActivatedModuleLiteralTermSource::Atom(atom),
                ActivatedModuleLiteralTermCoordinate::Root,
            ) => Some(atom.atom()),
            _ => None,
        }
    }

    /// Compare one atom with a borrowed canonical spelling.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn atom_name_is(&self, expected: &str) -> Result<bool, RegionSetTermProjectionRejection> {
        Ok(matches!(
            self.root_value()
                .map_err(map_semantic_projection_rejection)?,
            SemanticValue::Scalar(SemanticScalar::Atom(atom)) if atom == expected
        ))
    }

    /// Project the arity of one tuple.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn tuple_arity(&self) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        Ok(match self.class()? {
            LexicalTermClass::Tuple { arity } => Some(arity),
            _ => None,
        })
    }

    /// Return the exact length of a proper list when its length is at most
    /// `limit`. Improper lists, non-lists, and longer lists return `Ok(None)`.
    #[doc(hidden)]
    pub fn proper_list_len_bounded(
        &self,
        limit: usize,
    ) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
        let mut current = self
            .root_value()
            .map_err(map_semantic_projection_rejection)?;
        let mut count = 0_usize;
        loop {
            match current {
                SemanticValue::Scalar(SemanticScalar::Nil) => return Ok(Some(count)),
                SemanticValue::Object(object) => {
                    let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
                        return Ok(None);
                    };
                    if !matches!(
                        source
                            .object_header(object)
                            .map_err(map_semantic_projection_rejection)?,
                        super::super::persistent_map_store::SemanticObjectHeader::Cons
                    ) {
                        return Ok(None);
                    }
                    if count == limit {
                        return Ok(None);
                    }
                    current = source
                        .object_field_value(object, 1)
                        .map_err(map_semantic_projection_rejection)?;
                    count += 1;
                }
                _ => return Ok(None),
            }
        }
    }

    fn object(&self) -> Result<Option<PreparedSemanticObject>, RegionSetTermProjectionRejection> {
        Ok(
            match self
                .root_value()
                .map_err(map_semantic_projection_rejection)?
            {
                SemanticValue::Object(object) => Some(object),
                SemanticValue::Scalar(_) => None,
            },
        )
    }

    fn child(
        &self,
        object: PreparedSemanticObject,
        index: usize,
    ) -> Result<ActivatedModuleLiteralTermRef<'_>, RegionSetTermProjectionRejection> {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        };
        let coordinate = match source
            .object_field_value(object, index)
            .map_err(map_semantic_projection_rejection)?
        {
            SemanticValue::Object(child) => ActivatedModuleLiteralTermCoordinate::Object(child),
            SemanticValue::Scalar(_) => {
                ActivatedModuleLiteralTermCoordinate::Field { object, index }
            }
        };
        Ok(ActivatedModuleLiteralTermRef {
            source: ActivatedModuleLiteralTermSource::Forest(*source),
            coordinate,
        })
    }

    /// Retain one exact value from an activated map for GetMapElements.
    ///
    /// The returned role stays inside the execution-word kernel. It carries
    /// only the immutable owner edge required by the later fused process
    /// import and exposes no semantic coordinate or activated backing.
    pub(in crate::execution_word) fn prepare_get_map_elements_value_import(
        &self,
        object: PreparedSemanticObject,
        pair: usize,
    ) -> Result<super::super::persistent_map::PersistentMapPairRoot, RegionSetTermProjectionRejection>
    {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
        };
        source
            .map_value_import(object, pair)
            .map_err(map_semantic_projection_rejection)
    }

    /// Lend one tuple element through the same activated owner borrow.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    /// An out-of-range tuple child returns `TupleIndexOutOfBounds`.
    pub fn with_tuple_element<R>(
        &self,
        index: usize,
        read: impl for<'child> FnOnce(ActivatedModuleLiteralTermRef<'child>) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        if matches!(
            self.root_value()
                .map_err(map_semantic_projection_rejection)?,
            SemanticValue::Scalar(SemanticScalar::EmptyTuple)
        ) {
            return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                index,
                arity: 0,
            });
        }
        let Some(object) = self.object()? else {
            return Ok(None);
        };
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Ok(None);
        };
        let SemanticObjectHeader::Tuple { arity } = source
            .object_header(object)
            .map_err(map_semantic_projection_rejection)?
        else {
            return Ok(None);
        };
        if index >= arity {
            return Err(RegionSetTermProjectionRejection::TupleIndexOutOfBounds { index, arity });
        }
        Ok(Some(read(self.child(object, index)?)))
    }

    /// Lend one cons head and tail through the same activated owner borrow.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn with_cons<R>(
        &self,
        read: impl for<'child> FnOnce(
            ActivatedModuleLiteralTermRef<'child>,
            ActivatedModuleLiteralTermRef<'child>,
        ) -> R,
    ) -> Result<Option<R>, RegionSetTermProjectionRejection> {
        let Some(object) = self.object()? else {
            return Ok(None);
        };
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Ok(None);
        };
        if !matches!(
            source
                .object_header(object)
                .map_err(map_semantic_projection_rejection)?,
            SemanticObjectHeader::Cons
        ) {
            return Ok(None);
        }
        Ok(Some(read(self.child(object, 0)?, self.child(object, 1)?)))
    }
}

impl ActivatedModuleLiteralSelection<'_> {
    pub(in crate::execution_word) fn belongs_to_vm(&self, vm: &crate::VmIdentityDomain) -> bool {
        self.state.vm.same_vm(vm)
    }

    pub(in crate::execution_word) fn matches_reuse_vm(&self, lease: &SchedulerTermLease) -> bool {
        lease.belongs_to_vm(&self.state.vm)
    }

    /// Qualify the selected roots of a reused literal, with the VM decision
    /// already made by the caller.
    pub(in crate::execution_word) fn qualify_reused_roots_in_vm(
        &self,
        vm_matches: bool,
        mut visit: impl FnMut(
            &Arc<ModuleLiteralSourceQualification>,
            &VmIdentityDomain,
            UniqueFragmentIdentity,
            super::super::structural_fragment::ResolvedFragmentRoot,
        ) -> Result<bool, ModuleLiteralImportPreparationRejection>,
        mut charge: impl FnMut(usize),
    ) -> Result<bool, ModuleLiteralImportPreparationRejection> {
        charge(128);
        if !vm_matches {
            return Err(ModuleLiteralImportPreparationRejection::MixedBacking);
        }
        let ActivatedModuleLiteralSelectionStorage::Role(role) = &self.storage else {
            return Ok(true);
        };
        if !self
            .state
            .roles
            .get(role.ordinal)
            .is_some_and(|expected| core::ptr::eq(expected, *role))
            || !Arc::ptr_eq(&role.activation, &self.state.qualification)
        {
            return Err(ModuleLiteralImportPreparationRejection::InvalidRoot);
        }
        let (index, expected) = match role.storage {
            ActivatedModuleLiteralRoleStorage::Inline(_) => return Ok(true),
            ActivatedModuleLiteralRoleStorage::Fragment { root } => (root, None),
            ActivatedModuleLiteralRoleStorage::Hamt { root, state_index } => {
                (root, Some(state_index))
            }
        };
        // Every selected role is checked, including duplicate selected roots.
        // This covers precisely the roots declared by the existing producer.
        let root = self
            .state
            .roots
            .get(index)
            .ok_or(ModuleLiteralImportPreparationRejection::InvalidRoot)?;
        let resolved = super::super::fragment_lifecycle::qualify_borrowed_module_literal_root(
            root,
            expected,
            self.state.hamts.as_ref(),
        )?;
        visit(
            &self.state.qualification,
            &self.state.vm,
            root.fragment_identity_for_literal_reuse(),
            resolved,
        )
    }

    pub(in crate::execution_word) fn with_reused_output<R>(
        &self,
        inline: impl FnOnce(&ActivatedModuleLiteralInline) -> R,
        shared: impl FnOnce(
            &Arc<ModuleLiteralSourceQualification>,
            &VmIdentityDomain,
            UniqueFragmentIdentity,
            super::super::structural_fragment::ResolvedFragmentRoot,
        ) -> R,
    ) -> Result<R, ModuleLiteralImportPreparationRejection> {
        match &self.storage {
            ActivatedModuleLiteralSelectionStorage::Inline(value) => Ok(inline(value)),
            ActivatedModuleLiteralSelectionStorage::Role(role) => match &role.storage {
                ActivatedModuleLiteralRoleStorage::Inline(value) => Ok(inline(value)),
                ActivatedModuleLiteralRoleStorage::Fragment { root }
                | ActivatedModuleLiteralRoleStorage::Hamt { root, .. } => {
                    let root = self
                        .state
                        .roots
                        .get(*root)
                        .ok_or(ModuleLiteralImportPreparationRejection::InvalidRoot)?;
                    let resolved = root
                        .resolve()
                        .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
                    Ok(shared(
                        &self.state.qualification,
                        &self.state.vm,
                        root.fragment_identity_for_literal_reuse(),
                        resolved,
                    ))
                }
            },
        }
    }
}

impl ActivatedModuleLiteralSelection<'_> {
    #[inline]
    fn inline_value(&self) -> Option<&ActivatedModuleLiteralInline> {
        match &self.storage {
            ActivatedModuleLiteralSelectionStorage::Inline(value) => Some(value),
            ActivatedModuleLiteralSelectionStorage::Role(role) => match &role.storage {
                ActivatedModuleLiteralRoleStorage::Inline(value) => Some(value),
                _ => None,
            },
        }
    }

    /// Project one signed small integer from this exact activated selection.
    ///
    /// Inline values use their validated scalar storage. Compound selections
    /// retain the ordinary sealed-graph projection.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the selected literal cannot be read.
    #[inline]
    pub fn as_small(&self) -> Result<Option<i64>, RegionSetTermProjectionRejection> {
        let inline = self.inline_value();
        match inline {
            Some(ActivatedModuleLiteralInline::Small(value)) => Ok(Some(
                CanonicalSmall::new(*value)
                    .map_err(map_semantic_projection_rejection)?
                    .value(),
            )),
            Some(_) => Ok(None),
            None => self.with_term_ref(|term| term.as_small())?,
        }
    }

    /// Probe exact scalar equality through the original activated selection.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the selected literal cannot be read.
    #[inline]
    pub fn exact_probe(&self) -> Result<RegionSetExactProbe, RegionSetTermProjectionRejection> {
        let immediate = match self.inline_value() {
            Some(ActivatedModuleLiteralInline::Small(value)) => RegionSetExactImmediate::Small(
                CanonicalSmall::new(*value)
                    .map_err(map_semantic_projection_rejection)?
                    .value(),
            ),
            Some(ActivatedModuleLiteralInline::Atom(atom)) => {
                RegionSetExactImmediate::Atom(atom.atom().clone())
            }
            Some(ActivatedModuleLiteralInline::EmptyTuple) => {
                return Ok(RegionSetExactProbe::OtherClass(LexicalTermClass::Tuple {
                    arity: 0,
                }));
            }
            Some(ActivatedModuleLiteralInline::Nil) => RegionSetExactImmediate::Nil,
            None => {
                return self.with_term_ref(|term| {
                    if let Some(atom) = term.direct_atom() {
                        return Ok(RegionSetExactProbe::Immediate(
                            RegionSetExactImmediate::Atom(atom.clone()),
                        ));
                    }
                    match term.class()? {
                        LexicalTermClass::Nil => {
                            Ok(RegionSetExactProbe::Immediate(RegionSetExactImmediate::Nil))
                        }
                        LexicalTermClass::Integer => match term.as_small()? {
                            Some(value) => Ok(RegionSetExactProbe::Immediate(
                                RegionSetExactImmediate::Small(value),
                            )),
                            None => term.class().map(RegionSetExactProbe::OtherClass),
                        },
                        class => Ok(RegionSetExactProbe::OtherClass(class)),
                    }
                })?;
            }
        };
        Ok(RegionSetExactProbe::Immediate(immediate))
    }

    /// Lend this exact activated value through one non-escaping semantic view.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the sealed literal graph cannot be
    /// read or required temporary storage cannot be admitted.
    pub fn with_term_ref<R>(
        &self,
        read: impl for<'term> FnOnce(ActivatedModuleLiteralTermRef<'term>) -> R,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        let source = match &self.storage {
            ActivatedModuleLiteralSelectionStorage::Inline(
                ActivatedModuleLiteralInline::Small(value),
            ) => ActivatedModuleLiteralTermSource::Small(*value),
            ActivatedModuleLiteralSelectionStorage::Inline(ActivatedModuleLiteralInline::Atom(
                atom,
            )) => ActivatedModuleLiteralTermSource::Atom(atom),
            ActivatedModuleLiteralSelectionStorage::Inline(
                ActivatedModuleLiteralInline::EmptyTuple,
            ) => ActivatedModuleLiteralTermSource::EmptyTuple,
            ActivatedModuleLiteralSelectionStorage::Inline(ActivatedModuleLiteralInline::Nil) => {
                ActivatedModuleLiteralTermSource::Nil
            }
            ActivatedModuleLiteralSelectionStorage::Role(role) => match &role.storage {
                ActivatedModuleLiteralRoleStorage::Inline(ActivatedModuleLiteralInline::Small(
                    value,
                )) => ActivatedModuleLiteralTermSource::Small(*value),
                ActivatedModuleLiteralRoleStorage::Inline(ActivatedModuleLiteralInline::Atom(
                    atom,
                )) => ActivatedModuleLiteralTermSource::Atom(atom),
                ActivatedModuleLiteralRoleStorage::Inline(
                    ActivatedModuleLiteralInline::EmptyTuple,
                ) => ActivatedModuleLiteralTermSource::EmptyTuple,
                ActivatedModuleLiteralRoleStorage::Inline(ActivatedModuleLiteralInline::Nil) => {
                    ActivatedModuleLiteralTermSource::Nil
                }
                ActivatedModuleLiteralRoleStorage::Fragment { .. }
                | ActivatedModuleLiteralRoleStorage::Hamt { .. } => {
                    let source = self
                        .state
                        .semantic
                        .root(role.ordinal)
                        .map_err(map_semantic_projection_rejection)?;
                    ActivatedModuleLiteralTermSource::Forest(source)
                }
            },
        };
        Ok(read(ActivatedModuleLiteralTermRef {
            source,
            coordinate: ActivatedModuleLiteralTermCoordinate::Root,
        }))
    }
}

impl ActivatedModuleLiteralTermRef<'_> {
    pub(in crate::execution_word) fn map_entry_literal_origin<'a>(
        &'a self,
        root: &'a PersistentRoot,
        work: &mut super::super::persistent_map_store::InlineWork,
    ) -> Result<
        Option<(
            &'a super::super::fragment_lifecycle::ImmutableLiteralSourceOrigin,
            super::super::structural_fragment::ResolvedFragmentRoot,
        )>,
        PersistentMapRejection,
    > {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.map_entry_literal_origin(root, work)
    }

    pub(in crate::execution_word) fn map_field_literal_origin(
        &self,
        object: PreparedSemanticObject,
        index: usize,
        work: &mut super::super::persistent_map_store::InlineWork,
    ) -> Result<
        Option<(
            &super::super::fragment_lifecycle::ImmutableLiteralSourceOrigin,
            super::super::structural_fragment::ResolvedFragmentRoot,
        )>,
        PersistentMapRejection,
    > {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.map_field_literal_origin(object, index, work)
    }

    pub(in crate::execution_word) fn with_flat_map_view<'source, R>(
        &'source self,
        object: PreparedSemanticObject,
        scan: impl for<'loan> FnOnce(
            Option<&'loan PreparedSemanticFlatMapView<'loan, 'source>>,
        ) -> Result<R, PersistentMapRejection>,
    ) -> Result<R, PersistentMapRejection> {
        match &self.source {
            ActivatedModuleLiteralTermSource::Forest(source) => {
                source.with_flat_map_view(object, scan)
            }
            _ => scan(None),
        }
    }

    // Only a leaf borrowed from this term's checked HAMT enters here.
    pub(in crate::execution_word) fn map_entry_value<'a>(
        &'a self,
        root: &'a PersistentRoot,
    ) -> Result<SemanticValue<'a, PreparedSemanticObject>, PersistentMapRejection> {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.map_entry_value(root)
    }

    pub(in crate::execution_word) fn borrowed_exact_map_store(
        &self,
        object: PreparedSemanticObject,
    ) -> Result<
        Option<(
            &PersistentMapStore,
            &super::super::persistent_map_store::PersistentSemanticPlan,
        )>,
        PersistentMapRejection,
    > {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        Ok(source
            .borrowed_map_store(object)?
            .map(|store| (store, source.borrowed_plan())))
    }
}

impl ExactMapKeySemanticSource for ActivatedModuleLiteralTermRef<'_> {
    type Object = PreparedSemanticObject;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match &self.source {
            ActivatedModuleLiteralTermSource::Small(value) => Ok(SemanticValue::Scalar(
                SemanticScalar::Small(CanonicalSmall::new(*value)?),
            )),
            ActivatedModuleLiteralTermSource::Atom(atom) => {
                Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                    crate::execution_word::persistent_map_store::SemanticAtom::from_atom_index(
                        atom,
                    ),
                )))
            }
            ActivatedModuleLiteralTermSource::EmptyTuple => {
                Ok(SemanticValue::Scalar(SemanticScalar::EmptyTuple))
            }
            ActivatedModuleLiteralTermSource::Nil => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            ActivatedModuleLiteralTermSource::Forest(source) => match self.coordinate {
                ActivatedModuleLiteralTermCoordinate::Root => source.root_value(),
                ActivatedModuleLiteralTermCoordinate::Object(object) => {
                    Ok(SemanticValue::Object(object))
                }
                ActivatedModuleLiteralTermCoordinate::Field { object, index } => {
                    source.object_field_value(object, index)
                }
            },
        }
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.object_header(object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.native_record_field_name(object, index)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.object_field_value(object, index)
    }

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<
        Option<crate::otp_hamt::OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>,
        PersistentMapRejection,
    > {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Ok(None);
        };
        source.map_hash_node(object)
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        let ActivatedModuleLiteralTermSource::Forest(source) = &self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.map_hash_entry_at(map, path, index, role)
    }
}

impl ActivatedModuleLiteralSelection<'_> {
    /// Prepare one ordered activated-value batch for a single destination
    /// RegionSet transaction.
    ///
    /// Qualification, exact backing grouping, repeated-root alias grouping,
    /// and Flat/HAMT lineage checks all finish before any Fragment source can
    /// enter destination transit.
    ///
    /// # Errors
    ///
    /// Returns a batch preparation rejection when a value belongs to another
    /// VM, a retained role or map lineage is invalid, counters overflow, or
    /// exact grouping storage cannot be allocated.
    pub fn prepare_same_vm_process_module_literal_batch_import<'activation>(
        values: Vec<ActivatedModuleLiteralSelection<'activation>>,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        type GroupedLiteralRoot = (
            usize,
            SharedFragmentRoot,
            Option<usize>,
            Option<Arc<ActivatedModuleLiteralHamtCohort>>,
        );
        struct SharedBuilder {
            activation: Arc<ModuleLiteralSourceQualification>,
            roots: Vec<GroupedLiteralRoot>,
        }

        enum InputRole<'a> {
            Inline(ActivatedModuleLiteralInline),
            SharedRoot {
                root: usize,
                expected_hamt_state: Option<usize>,
                hamts: Option<&'a Arc<ActivatedModuleLiteralHamtCohort>>,
            },
        }

        if values.is_empty() {
            return Err(ModuleLiteralValueBatchPreparationRejection::Empty);
        }
        let role_count = values.len();
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(role_count)
            .map_err(|_| ModuleLiteralValueBatchPreparationRejection::Storage)?;
        if roles.capacity() != role_count {
            return Err(ModuleLiteralValueBatchPreparationRejection::Storage);
        }
        let mut shared = Vec::<SharedBuilder>::new();

        for value in values {
            if !lease.belongs_to_vm(&value.state.vm) {
                return Err(ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch);
            }
            let input = match value.storage {
                ActivatedModuleLiteralSelectionStorage::Inline(inline) => InputRole::Inline(inline),
                ActivatedModuleLiteralSelectionStorage::Role(ActivatedModuleLiteralRole {
                    storage: ActivatedModuleLiteralRoleStorage::Inline(inline),
                    ..
                }) => InputRole::Inline(inline.clone()),
                ActivatedModuleLiteralSelectionStorage::Role(ActivatedModuleLiteralRole {
                    storage: ActivatedModuleLiteralRoleStorage::Fragment { root },
                    ..
                }) => InputRole::SharedRoot {
                    root: *root,
                    expected_hamt_state: None,
                    hamts: value.state.hamts.as_ref(),
                },
                ActivatedModuleLiteralSelectionStorage::Role(ActivatedModuleLiteralRole {
                    storage: ActivatedModuleLiteralRoleStorage::Hamt { root, state_index },
                    ..
                }) => InputRole::SharedRoot {
                    root: *root,
                    expected_hamt_state: Some(*state_index),
                    hamts: Some(
                        value
                            .state
                            .hamts
                            .as_ref()
                            .filter(|cohort| cohort.store(*state_index).is_some())
                            .ok_or(ModuleLiteralValueBatchPreparationRejection::InvalidRole)?,
                    ),
                },
            };
            match input {
                InputRole::Inline(inline) => {
                    roles.push(PreparedModuleLiteralValueBatchRole::Inline(inline));
                }
                InputRole::SharedRoot {
                    root,
                    expected_hamt_state,
                    hamts,
                } => {
                    let source = shared.iter().position(|candidate| {
                        Arc::ptr_eq(&candidate.activation, &value.state.qualification)
                    });
                    let source = match source {
                        Some(source) => source,
                        None => {
                            shared.try_reserve(1).map_err(|_| {
                                ModuleLiteralValueBatchPreparationRejection::Storage
                            })?;
                            let source = shared.len();
                            shared.push(SharedBuilder {
                                activation: Arc::clone(&value.state.qualification),
                                roots: Vec::new(),
                            });
                            source
                        }
                    };
                    let selected = shared[source]
                        .roots
                        .iter()
                        .position(|(candidate, _, _, _)| *candidate == root);
                    let selected = match selected {
                        Some(selected) => {
                            let same_hamts =
                                match (shared[source].roots[selected].3.as_ref(), hamts) {
                                    (None, None) => true,
                                    (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                                    (None, Some(_)) | (Some(_), None) => false,
                                };
                            if shared[source].roots[selected].2 != expected_hamt_state
                                || !same_hamts
                            {
                                return Err(
                                    ModuleLiteralValueBatchPreparationRejection::InvalidRole,
                                );
                            }
                            selected
                        }
                        None => {
                            let selected_root =
                                value.state.roots.get(root).cloned().ok_or(
                                    ModuleLiteralValueBatchPreparationRejection::InvalidRole,
                                )?;
                            shared[source].roots.try_reserve(1).map_err(|_| {
                                ModuleLiteralValueBatchPreparationRejection::Storage
                            })?;
                            let selected = shared[source].roots.len();
                            shared[source].roots.push((
                                root,
                                selected_root,
                                expected_hamt_state,
                                hamts.map(Arc::clone),
                            ));
                            selected
                        }
                    };
                    roles.push(PreparedModuleLiteralValueBatchRole::SharedRoot {
                        source,
                        root: selected,
                    });
                }
            }
        }

        let source_count = shared.len();
        let mut exact_shared = Vec::new();
        exact_shared
            .try_reserve_exact(source_count)
            .map_err(|_| ModuleLiteralValueBatchPreparationRejection::Storage)?;
        if exact_shared.capacity() != source_count {
            return Err(ModuleLiteralValueBatchPreparationRejection::Storage);
        }
        for source in shared {
            let selected_count = source.roots.len();
            let mut selected = Vec::new();
            selected
                .try_reserve_exact(selected_count)
                .map_err(|_| ModuleLiteralValueBatchPreparationRejection::Storage)?;
            if selected.capacity() != selected_count {
                return Err(ModuleLiteralValueBatchPreparationRejection::Storage);
            }
            selected.extend(
                source
                    .roots
                    .into_iter()
                    .map(|(_, root, expected_hamt_state, hamts)| {
                        (root, expected_hamt_state, hamts)
                    }),
            );
            let prepared = PreparedSharedModuleLiteralImport::prepare(
                selected.into_boxed_slice(),
                source.activation,
                lease.vm_identity_domain(),
            )
            .map_err(|rejection| match rejection {
                ModuleLiteralImportPreparationRejection::Storage => {
                    ModuleLiteralValueBatchPreparationRejection::Storage
                }
                ModuleLiteralImportPreparationRejection::InvalidRoot
                | ModuleLiteralImportPreparationRejection::MixedBacking => {
                    ModuleLiteralValueBatchPreparationRejection::InvalidRole
                }
                ModuleLiteralImportPreparationRejection::InvalidLineage => {
                    ModuleLiteralValueBatchPreparationRejection::InvalidLineage
                }
            })?;
            exact_shared.push(prepared);
        }
        Ok(PreparedModuleLiteralValueBatch {
            roles: roles.into_boxed_slice(),
            shared: exact_shared.into_boxed_slice(),
            source_vm: Some(lease.vm_identity_domain()),
        })
    }
}

impl PreparedModuleLiteralValueBatch {
    /// Whether this prepared import retains an origin that can name an exact
    /// literal area. This is a storage preadmission hint only. The import
    /// still asks the area for its actual admission during copy planning.
    #[doc(hidden)]
    #[must_use]
    pub fn may_admit_literal_area_admissions(&self) -> bool {
        self.shared
            .iter()
            .any(PreparedSharedModuleLiteralImport::may_admit_literal_area_admissions)
    }

    /// Construct an empty imported-role batch for an enclosing build with no
    /// activated inputs.
    #[doc(hidden)]
    pub fn empty() -> Self {
        Self {
            roles: Box::new([]),
            shared: Box::new([]),
            source_vm: None,
        }
    }

    pub(in crate::execution_word) fn has_shared_sources(&self) -> bool {
        !self.shared.is_empty()
    }

    pub(in crate::execution_word) fn matches_source_lease(
        &self,
        lease: &SchedulerTermLease,
    ) -> bool {
        self.source_vm
            .as_ref()
            .is_none_or(|vm| lease.belongs_to_vm(vm))
    }

    pub(in crate::execution_word) fn roles(&self) -> &[PreparedModuleLiteralValueBatchRole] {
        &self.roles
    }

    /// Number of ordered activated roles retained by this batch.
    #[doc(hidden)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.roles.len()
    }

    /// Whether the batch retains no activated roles.
    #[doc(hidden)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roles.is_empty()
    }

    /// Retire every prepared source after a destination refusal, containing final drops.
    #[doc(hidden)]
    pub fn retire_contained(self) -> bool {
        let mut incident = false;
        for source in self.shared.into_vec() {
            incident |= source.retire_contained();
        }
        incident
    }

    pub(in crate::execution_word) fn into_nonmoving_parts(
        self,
    ) -> (
        Box<[PreparedModuleLiteralValueBatchRole]>,
        Box<[PreparedSharedModuleLiteralImport]>,
        Option<VmIdentityDomain>,
    ) {
        (self.roles, self.shared, self.source_vm)
    }

    pub(in crate::execution_word) fn from_nonmoving_parts(
        roles: Box<[PreparedModuleLiteralValueBatchRole]>,
        shared: Box<[PreparedSharedModuleLiteralImport]>,
        source_vm: Option<VmIdentityDomain>,
    ) -> Self {
        Self {
            roles,
            shared,
            source_vm,
        }
    }

    pub(in crate::execution_word) fn into_module_literal_batch_parts(
        self,
    ) -> (
        Box<[PreparedModuleLiteralValueBatchRole]>,
        Box<[PreparedSharedModuleLiteralImport]>,
    ) {
        (self.roles, self.shared)
    }
}

impl fmt::Debug for ActivatedModuleLiteralCohort {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ActivatedModuleLiteralCohort")
            .field("len", &self.state.roles.len())
            .finish_non_exhaustive()
    }
}

/// Why one portable module image could not activate in a destination VM.
#[doc(hidden)]
#[derive(Debug)]
pub enum ModuleLiteralActivationRejection<ResolveError> {
    /// Exact planner or output storage could not be reserved.
    Allocation,
    /// A canonical atom could not be resolved by the destination authority.
    AtomResolution(ResolveError),
    /// The resolver returned another atom identity or an invalid packed index.
    AtomIdentity,
    /// A portable identity could not be classified for the destination VM.
    Identity(IdentityClassificationError),
    /// A leased Binary owner could not represent the portable byte extent.
    BinaryOwner,
    /// Word or coordinate arithmetic exceeded the selected representation.
    Capacity,
    /// One structural word could not be encoded.
    Word(FragmentStorageWordError),
    /// One execution-word atom preflight could not be encoded.
    AtomWord(ExecutionWordError),
    /// A numeric payload violated the canonical Fragment representation.
    Numeric(FragmentNumericPayloadRejection),
    /// A manifest lease ID exceeded the selected representation.
    ManifestWord(FragmentLeaseIdRejection),
    /// Structural validation rejected the complete candidate.
    Structural(StructuralFragmentSealRejection),
    /// Fragment lifecycle admission rejected publication.
    Fragment(FragmentBuildRejection),
    /// Unique-to-shared publication rejected after semantic preparation.
    Share(FragmentShareRejection),
    /// Destination-VM map semantics rejected one portable pair carrier.
    MapSemantics,
    /// Complete shared-root publication rejected.
    Roots(super::super::SharedRootPublicationRejection),
    /// The complete published root cohort did not match planned roles.
    RootArity,
}

impl<ResolveError: fmt::Display> fmt::Display for ModuleLiteralActivationRejection<ResolveError> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allocation => {
                formatter.write_str("module literal activation storage is unavailable")
            }
            Self::AtomResolution(error) => {
                write!(formatter, "module atom resolution failed: {error}")
            }
            Self::AtomIdentity => {
                formatter.write_str("module atom resolution returned another canonical identity")
            }
            Self::Identity(error) => {
                write!(formatter, "module identity classification failed: {error}")
            }
            Self::BinaryOwner => formatter.write_str("module binary owner rejected"),
            Self::Capacity => {
                formatter.write_str("module literal activation exceeded a representation bound")
            }
            Self::Word(error) => write!(formatter, "module Fragment word rejected: {error:?}"),
            Self::AtomWord(error) => {
                write!(formatter, "module atom execution word rejected: {error:?}")
            }
            Self::Numeric(error) => write!(formatter, "module numeric payload rejected: {error:?}"),
            Self::ManifestWord(error) => {
                write!(formatter, "module manifest word rejected: {error:?}")
            }
            Self::Structural(error) => {
                write!(formatter, "module structural Fragment rejected: {error:?}")
            }
            Self::Fragment(error) => {
                write!(formatter, "module Fragment publication rejected: {error}")
            }
            Self::Share(error) => write!(formatter, "module Fragment sharing rejected: {error}"),
            Self::MapSemantics => formatter.write_str("module map semantics rejected"),
            Self::Roots(error) => write!(formatter, "module root publication rejected: {error:?}"),
            Self::RootArity => {
                formatter.write_str("module published root arity differs from the portable image")
            }
        }
    }
}

impl<ResolveError> std::error::Error for ModuleLiteralActivationRejection<ResolveError> where
    ResolveError: std::error::Error + 'static
{
}

enum RootRole {
    Inline(ActivatedModuleLiteralInline),
    Fragment(usize),
}

enum InlineValue<'image> {
    Small(i64),
    Atom(&'image Atom),
    EmptyTuple,
    Nil,
}

enum PlannedValue<'image> {
    Inline(InlineValue<'image>),
    Node { word: FragmentStorageWord },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct InternalRootLocus {
    kind: u8,
    segment: u32,
    word_offset: u64,
}

impl From<super::super::FragmentReference> for InternalRootLocus {
    fn from(reference: super::super::FragmentReference) -> Self {
        Self {
            kind: match reference.kind() {
                FragmentReferenceKind::Boxed => 0,
                FragmentReferenceKind::Cons => 1,
            },
            segment: reference.segment().get(),
            word_offset: reference.word_offset().get(),
        }
    }
}

#[derive(Clone, Copy)]
enum Source<'image> {
    Etf(&'image EtfTerm),
    ListCell {
        elements: &'image [EtfTerm],
        index: usize,
        tail: &'image EtfTerm,
    },
    LocalFun(&'image ModuleLiteralLocalFun),
}

enum NodeSource<'image> {
    Tuple(&'image [EtfTerm]),
    ListCell {
        elements: &'image [EtfTerm],
        index: usize,
        tail: &'image EtfTerm,
    },
    Map {
        source: usize,
        pairs: &'image [(EtfTerm, EtfTerm)],
    },
    MapKeys {
        pairs: &'image [(EtfTerm, EtfTerm)],
        map_plan: Option<usize>,
    },
    NativeRecord {
        record: &'image NativeRecord,
        definition: FragmentStorageWord,
        fields: Vec<usize>,
    },
    RecordDefinition {
        record: &'image NativeRecord,
        order: FragmentStorageWord,
        fields: Vec<usize>,
        hash: u32,
    },
    RecordFieldOrder(Vec<usize>),
    Float(f64),
    BigInt(&'image EtfBigInt),
    Binary {
        kind: ObjectKind,
        bytes: &'image [u8],
        bit_len: u64,
        lease_id: Option<NonZeroU32>,
    },
    LocalIdentity {
        kind: ObjectKind,
        words: [u64; erly_symbols::REF_MAX_IDS],
        len: usize,
    },
    ExternalIdentity {
        kind: ObjectKind,
        lease_id: NonZeroU32,
    },
    Export(&'image erly_etf::Export),
    NewFun(&'image NewFun),
    LocalFun(&'image ModuleLiteralLocalFun),
    Done,
}

struct PlannedNode<'image> {
    source: NodeSource<'image>,
    offset: usize,
    map_plan: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModuleLiteralMapBuildMode {
    ScratchFlat,
    Final,
}

struct ModuleLiteralMapPlan {
    route: ModuleLiteralFragmentMapBuildPlan,
    hamt: Option<Arc<ModuleHamtLayout>>,
}

type ModuleHamtLayout = HamtRouteLayout;
type ModuleHamtNode = HamtRouteNode;

struct ModuleLiteralPlanner<'image, 'lease, Resolve> {
    lease: ScopedModuleActivationLease<'lease>,
    resolver: Resolve,
    atoms: HashMap<Atom, AtomIndex>,
    nodes: Vec<PlannedNode<'image>>,
    words: Vec<FragmentStorageWord>,
    starts: Vec<super::super::FragmentObjectStart>,
    roots: Vec<super::super::FragmentRootLocation>,
    roles: Vec<RootRole>,
    manifest: Vec<ModuleLiteralManifestEntry>,
    internal_root_by_locus: HashMap<InternalRootLocus, usize>,
    map_build_mode: ModuleLiteralMapBuildMode,
    map_source_loci: Vec<(usize, usize)>,
    map_plan_by_source: HashMap<usize, usize>,
    map_plans: Vec<ModuleLiteralMapPlan>,
}

impl<'image, 'lease, Resolve> ModuleLiteralPlanner<'image, 'lease, Resolve>
where
    Resolve: AtomResolver,
{
    fn new(lease: ScopedModuleActivationLease<'lease>, resolver: Resolve) -> Self {
        Self {
            lease,
            resolver,
            atoms: HashMap::new(),
            nodes: Vec::new(),
            words: Vec::new(),
            starts: Vec::new(),
            roots: Vec::new(),
            roles: Vec::new(),
            manifest: Vec::new(),
            internal_root_by_locus: HashMap::new(),
            map_build_mode: ModuleLiteralMapBuildMode::ScratchFlat,
            map_source_loci: Vec::new(),
            map_plan_by_source: HashMap::new(),
            map_plans: Vec::new(),
        }
    }

    fn reserve_vec<T>(
        values: &mut Vec<T>,
        additional: usize,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        #[cfg(test)]
        if RESERVATION_FAILURE_AFTER.with(|fault| match fault.get() {
            Some(0) => {
                fault.set(None);
                true
            }
            Some(remaining) => {
                fault.set(Some(remaining - 1));
                false
            }
            None => false,
        }) {
            return Err(ModuleLiteralActivationRejection::Allocation);
        }
        values
            .try_reserve(additional)
            .map_err(|_| ModuleLiteralActivationRejection::Allocation)
    }

    fn resolve_atoms(
        &mut self,
        inputs: &[ModuleLiteralInput<'image>],
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        let mut work = Vec::new();
        Self::reserve_vec(&mut work, inputs.len())?;
        for input in inputs.iter().rev() {
            match input.storage {
                ModuleLiteralInputStorage::Etf(term) => work.push(Source::Etf(term)),
                ModuleLiteralInputStorage::LocalFun(fun) => {
                    self.resolve_one_atom(&fun.module)?;
                    self.resolve_one_atom(&fun.function)?;
                }
            }
        }
        while let Some(source) = work.pop() {
            let Source::Etf(term) = source else {
                continue;
            };
            match term {
                EtfTerm::Atom(atom) => self.resolve_one_atom(atom)?,
                EtfTerm::Tuple(elements) => {
                    Self::reserve_vec(&mut work, elements.len())?;
                    work.extend(elements.iter().rev().map(Source::Etf));
                }
                EtfTerm::List { elements, tail } => {
                    Self::reserve_vec(&mut work, elements.len().saturating_add(1))?;
                    work.push(Source::Etf(tail));
                    work.extend(elements.iter().rev().map(Source::Etf));
                }
                EtfTerm::Map(pairs) => {
                    Self::reserve_vec(&mut work, pairs.len().saturating_mul(2))?;
                    for (key, value) in pairs.iter().rev() {
                        work.push(Source::Etf(value));
                        work.push(Source::Etf(key));
                    }
                }
                EtfTerm::NativeRecord(record) => {
                    self.resolve_one_atom(&record.module)?;
                    self.resolve_one_atom(&record.name)?;
                    self.resolve_one_atom(&Atom::known(if record.is_exported {
                        "true"
                    } else {
                        "false"
                    }))?;
                    Self::reserve_vec(&mut work, record.fields.len())?;
                    for (name, value) in record.fields.iter().rev() {
                        self.resolve_one_atom(name)?;
                        work.push(Source::Etf(value));
                    }
                }
                EtfTerm::Export(fun) => {
                    self.resolve_one_atom(&fun.module)?;
                    self.resolve_one_atom(&fun.function)?;
                }
                EtfTerm::NewFun(fun) => {
                    self.resolve_one_atom(&fun.module)?;
                    Self::reserve_vec(&mut work, fun.free_vars.len())?;
                    work.extend(fun.free_vars.iter().rev().map(Source::Etf));
                }
                EtfTerm::SmallInteger(_)
                | EtfTerm::Integer(_)
                | EtfTerm::BigInt(_)
                | EtfTerm::Float(_)
                | EtfTerm::Nil
                | EtfTerm::Binary(_)
                | EtfTerm::BitBinary(_)
                | EtfTerm::Pid(_)
                | EtfTerm::Port(_)
                | EtfTerm::Reference(_) => {}
            }
        }
        Ok(())
    }

    fn resolve_one_atom(
        &mut self,
        atom: &Atom,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        if self.atoms.contains_key(atom) {
            return Ok(());
        }
        self.atoms
            .try_reserve(1)
            .map_err(|_| ModuleLiteralActivationRejection::Allocation)?;
        let resolved = self
            .resolver
            .resolve(atom.clone())
            .map_err(ModuleLiteralActivationRejection::AtomResolution)?;
        if resolved.atom() != atom || resolved.generation() != 0 || resolved.reserved() != 0 {
            return Err(ModuleLiteralActivationRejection::AtomIdentity);
        }
        super::super::ExecutionWord::atom(resolved.index())
            .map_err(ModuleLiteralActivationRejection::AtomWord)?;
        if atom_registry::resolve(resolved.index())
            .is_none_or(|entry| entry.atom_index() != &resolved)
        {
            return Err(ModuleLiteralActivationRejection::AtomIdentity);
        }
        self.atoms.insert(atom.clone(), resolved);
        Ok(())
    }

    fn atom_index(
        &self,
        atom: &Atom,
    ) -> Result<u32, ModuleLiteralActivationRejection<Resolve::Error>> {
        self.atoms
            .get(atom)
            .map(AtomIndex::index)
            .ok_or(ModuleLiteralActivationRejection::AtomIdentity)
    }

    fn plan_root(
        &mut self,
        source: Source<'image>,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        match self.plan_value(source)? {
            PlannedValue::Inline(InlineValue::Small(value)) => {
                Self::reserve_vec(&mut self.roles, 1)?;
                self.roles
                    .push(RootRole::Inline(ActivatedModuleLiteralInline::Small(value)));
            }
            PlannedValue::Inline(InlineValue::Atom(atom)) => {
                Self::reserve_vec(&mut self.roles, 1)?;
                self.roles
                    .push(RootRole::Inline(ActivatedModuleLiteralInline::Atom(
                        self.atoms
                            .get(atom)
                            .cloned()
                            .ok_or(ModuleLiteralActivationRejection::AtomIdentity)?,
                    )));
            }
            PlannedValue::Inline(InlineValue::EmptyTuple) => {
                Self::reserve_vec(&mut self.roles, 1)?;
                self.roles
                    .push(RootRole::Inline(ActivatedModuleLiteralInline::EmptyTuple));
            }
            PlannedValue::Inline(InlineValue::Nil) => {
                Self::reserve_vec(&mut self.roles, 1)?;
                self.roles
                    .push(RootRole::Inline(ActivatedModuleLiteralInline::Nil));
            }
            PlannedValue::Node { word } => {
                let reference = match word
                    .decode()
                    .map_err(ModuleLiteralActivationRejection::Word)?
                {
                    super::super::DecodedFragmentStorageWord::Local(reference) => reference,
                    _ => return Err(ModuleLiteralActivationRejection::Capacity),
                };
                Self::reserve_vec(&mut self.roots, 1)?;
                Self::reserve_vec(&mut self.roles, 1)?;
                let root = self.roots.len();
                self.roots
                    .push(execution_word_proof().fragment_root_location(
                        match reference.kind() {
                            FragmentReferenceKind::Boxed => FragmentRootShape::Boxed,
                            FragmentReferenceKind::Cons => FragmentRootShape::Cons,
                        },
                        reference.segment(),
                        reference.word_offset(),
                    ));
                self.roles.push(RootRole::Fragment(root));
            }
        }
        Ok(())
    }

    fn plan_value(
        &mut self,
        source: Source<'image>,
    ) -> Result<PlannedValue<'image>, ModuleLiteralActivationRejection<Resolve::Error>> {
        match source {
            Source::Etf(EtfTerm::SmallInteger(value)) => {
                Ok(PlannedValue::Inline(InlineValue::Small(i64::from(*value))))
            }
            Source::Etf(EtfTerm::Integer(value)) => {
                Ok(PlannedValue::Inline(InlineValue::Small(i64::from(*value))))
            }
            Source::Etf(EtfTerm::BigInt(value)) => match bigint_small(value) {
                Some(value) => Ok(PlannedValue::Inline(InlineValue::Small(value))),
                None => self.add_node(NodeSource::BigInt(value)),
            },
            Source::Etf(EtfTerm::Atom(atom)) => Ok(PlannedValue::Inline(InlineValue::Atom(atom))),
            Source::Etf(EtfTerm::Nil) => Ok(PlannedValue::Inline(InlineValue::Nil)),
            Source::Etf(EtfTerm::List { elements, tail }) if elements.is_empty() => {
                self.plan_value(Source::Etf(tail))
            }
            Source::Etf(EtfTerm::Tuple(elements)) if elements.is_empty() => {
                Ok(PlannedValue::Inline(InlineValue::EmptyTuple))
            }
            Source::Etf(EtfTerm::Tuple(elements)) => self.add_node(NodeSource::Tuple(elements)),
            Source::Etf(EtfTerm::List { elements, tail }) => self.add_node(NodeSource::ListCell {
                elements,
                index: 0,
                tail,
            }),
            Source::ListCell {
                elements,
                index,
                tail,
            } => self.add_node(NodeSource::ListCell {
                elements,
                index,
                tail,
            }),
            Source::Etf(map @ EtfTerm::Map(pairs)) => self.add_node(NodeSource::Map {
                source: core::ptr::from_ref(map) as usize,
                pairs,
            }),
            Source::Etf(EtfTerm::NativeRecord(record)) => {
                let mut fields = Vec::new();
                Self::reserve_vec(&mut fields, record.fields.len())?;
                fields.extend(0..record.fields.len());
                fields.sort_unstable_by_key(|index| {
                    (self.atoms[&record.fields[*index].0].index(), *index)
                });
                let mut order = Vec::new();
                Self::reserve_vec(&mut order, fields.len())?;
                order.resize(fields.len(), 0);
                for (sorted, original) in fields.iter().copied().enumerate() {
                    order[original] = sorted;
                }
                let order = if order.is_empty() {
                    execution_word_proof().fragment_empty_tuple()
                } else {
                    let PlannedValue::Node { word } =
                        self.add_node(NodeSource::RecordFieldOrder(order))?
                    else {
                        unreachable!("a nonempty order tuple is boxed");
                    };
                    word
                };
                let hash = crate::execution_word::native_record_definition_hash(
                    &record.module,
                    &record.name,
                    record.is_exported,
                    record.fields.len(),
                    record.fields.iter().map(|(name, _)| name),
                )
                .map_err(|_| ModuleLiteralActivationRejection::Allocation)?;
                let mut keys = Vec::new();
                Self::reserve_vec(&mut keys, fields.len())?;
                keys.extend_from_slice(&fields);
                let PlannedValue::Node { word: definition } =
                    self.add_node(NodeSource::RecordDefinition {
                        record,
                        order,
                        fields: keys,
                        hash,
                    })?
                else {
                    unreachable!("a definition tuple is boxed");
                };
                self.add_node(NodeSource::NativeRecord {
                    record,
                    definition,
                    fields,
                })
            }
            Source::Etf(EtfTerm::Float(value)) => self.add_node(NodeSource::Float(value.value())),
            Source::Etf(EtfTerm::Binary(bytes)) => self.add_binary(
                ObjectKind::Binary,
                bytes,
                bytes
                    .len()
                    .checked_mul(8)
                    .and_then(|bits| u64::try_from(bits).ok())
                    .ok_or(ModuleLiteralActivationRejection::Capacity)?,
            ),
            Source::Etf(EtfTerm::BitBinary(binary)) => {
                let byte_bits = binary
                    .bytes()
                    .len()
                    .saturating_sub(1)
                    .checked_mul(8)
                    .ok_or(ModuleLiteralActivationRejection::Capacity)?;
                let bit_len = u64::try_from(byte_bits)
                    .ok()
                    .and_then(|bits| bits.checked_add(u64::from(binary.bits_in_last_byte())))
                    .ok_or(ModuleLiteralActivationRejection::Capacity)?;
                let kind = if bit_len.is_multiple_of(8) {
                    ObjectKind::Binary
                } else {
                    ObjectKind::BitBinary
                };
                self.add_binary(kind, binary.bytes(), bit_len)
            }
            Source::Etf(EtfTerm::Pid(identity)) => self.add_pid(identity.clone()),
            Source::Etf(EtfTerm::Port(identity)) => self.add_port(identity.clone()),
            Source::Etf(EtfTerm::Reference(identity)) => self.add_ref(identity.clone()),
            Source::Etf(EtfTerm::Export(fun)) => self.add_node(NodeSource::Export(fun)),
            Source::Etf(EtfTerm::NewFun(fun)) => {
                drop(
                    self.lease
                        .state
                        .vm
                        .classify_pid(fun.pid.clone(), None)
                        .map_err(ModuleLiteralActivationRejection::Identity)?,
                );
                self.add_node(NodeSource::NewFun(fun))
            }
            Source::LocalFun(fun) => self.add_node(NodeSource::LocalFun(fun)),
        }
    }

    fn add_binary(
        &mut self,
        kind: ObjectKind,
        bytes: &'image [u8],
        bit_len: u64,
    ) -> Result<PlannedValue<'image>, ModuleLiteralActivationRejection<Resolve::Error>> {
        if bit_len <= 512 {
            return self.add_node(NodeSource::Binary {
                kind,
                bytes,
                bit_len,
                lease_id: None,
            });
        }
        let offset = self.words.len();
        let lease_id = self.next_manifest_id()?;
        let lease_word_offset = WordOffset::new(
            u64::try_from(offset)
                .ok()
                .and_then(|offset| offset.checked_add(4))
                .ok_or(ModuleLiteralActivationRejection::Capacity)?,
        )
        .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
        let entry = ModuleLiteralManifestEntry::binary(
            BinaryStorage::ordinary(Arc::from(bytes)),
            segment_id(),
            lease_word_offset,
        )
        .map_err(|(storage, _rejection)| {
            drop(storage);
            ModuleLiteralActivationRejection::BinaryOwner
        })?;
        Self::reserve_vec(&mut self.manifest, 1)?;
        self.manifest.push(entry);
        self.add_node(NodeSource::Binary {
            kind,
            bytes,
            bit_len,
            lease_id: Some(lease_id),
        })
    }

    fn next_manifest_id(
        &self,
    ) -> Result<NonZeroU32, ModuleLiteralActivationRejection<Resolve::Error>> {
        u32::try_from(self.manifest.len())
            .ok()
            .and_then(|id| id.checked_add(1))
            .and_then(NonZeroU32::new)
            .ok_or(ModuleLiteralActivationRejection::Capacity)
    }

    fn add_pid(
        &mut self,
        identity: erly_symbols::Pid,
    ) -> Result<PlannedValue<'image>, ModuleLiteralActivationRejection<Resolve::Error>> {
        let identity = self
            .lease
            .state
            .vm
            .classify_pid(identity, None)
            .map_err(ModuleLiteralActivationRejection::Identity)?;
        if let Some((id, serial)) = identity.local_parts(&self.lease.state.vm) {
            self.add_local_identity(ObjectKind::Pid, &[u64::from(id), u64::from(serial)])
        } else {
            self.add_external_identity(ObjectKind::Pid, ExternalOwner::Pid(identity))
        }
    }

    fn add_port(
        &mut self,
        identity: erly_symbols::Port,
    ) -> Result<PlannedValue<'image>, ModuleLiteralActivationRejection<Resolve::Error>> {
        let identity = self
            .lease
            .state
            .vm
            .classify_port(identity, None)
            .map_err(ModuleLiteralActivationRejection::Identity)?;
        if let Some(id) = identity.local_parts(&self.lease.state.vm) {
            self.add_local_identity(ObjectKind::Port, &[id])
        } else {
            self.add_external_identity(ObjectKind::Port, ExternalOwner::Port(identity))
        }
    }

    fn add_ref(
        &mut self,
        identity: erly_symbols::Ref,
    ) -> Result<PlannedValue<'image>, ModuleLiteralActivationRejection<Resolve::Error>> {
        let identity = self
            .lease
            .state
            .vm
            .classify_ref(identity, None)
            .map_err(ModuleLiteralActivationRejection::Identity)?;
        if let Some(ids) = identity.local_parts(&self.lease.state.vm) {
            let mut words = [0_u64; erly_symbols::REF_MAX_IDS];
            for (destination, source) in words.iter_mut().zip(ids) {
                *destination = u64::from(*source);
            }
            self.add_local_identity(ObjectKind::Ref, &words[..ids.len()])
        } else {
            self.add_external_identity(ObjectKind::Ref, ExternalOwner::Ref(identity))
        }
    }

    fn add_local_identity(
        &mut self,
        kind: ObjectKind,
        source: &[u64],
    ) -> Result<PlannedValue<'image>, ModuleLiteralActivationRejection<Resolve::Error>> {
        if source.len() > erly_symbols::REF_MAX_IDS {
            return Err(ModuleLiteralActivationRejection::Capacity);
        }
        let mut words = [0; erly_symbols::REF_MAX_IDS];
        words[..source.len()].copy_from_slice(source);
        self.add_node(NodeSource::LocalIdentity {
            kind,
            words,
            len: source.len(),
        })
    }

    fn add_external_identity(
        &mut self,
        kind: ObjectKind,
        owner: ExternalOwner,
    ) -> Result<PlannedValue<'image>, ModuleLiteralActivationRejection<Resolve::Error>> {
        let offset = self.words.len();
        let lease_id = self.next_manifest_id()?;
        let lease_word_offset = WordOffset::new(
            u64::try_from(offset)
                .ok()
                .and_then(|offset| offset.checked_add(2))
                .ok_or(ModuleLiteralActivationRejection::Capacity)?,
        )
        .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
        let entry = match owner {
            ExternalOwner::Ref(identity) => {
                ModuleLiteralManifestEntry::external_ref(identity, segment_id(), lease_word_offset)
            }
            ExternalOwner::Port(identity) => {
                ModuleLiteralManifestEntry::external_port(identity, segment_id(), lease_word_offset)
            }
            ExternalOwner::Pid(identity) => {
                ModuleLiteralManifestEntry::external_pid(identity, segment_id(), lease_word_offset)
            }
        };
        Self::reserve_vec(&mut self.manifest, 1)?;
        self.manifest.push(entry);
        self.add_node(NodeSource::ExternalIdentity { kind, lease_id })
    }

    fn add_node(
        &mut self,
        source: NodeSource<'image>,
    ) -> Result<PlannedValue<'image>, ModuleLiteralActivationRejection<Resolve::Error>> {
        let map_source = match &source {
            NodeSource::Map { source, .. } => Some(*source),
            _ => None,
        };
        let map_plan = match (self.map_build_mode, map_source) {
            (ModuleLiteralMapBuildMode::ScratchFlat, _) => None,
            (ModuleLiteralMapBuildMode::Final, Some(source)) => Some(
                self.map_plan_by_source
                    .get(&source)
                    .copied()
                    .ok_or(ModuleLiteralActivationRejection::MapSemantics)?,
            ),
            (ModuleLiteralMapBuildMode::Final, None) => None,
        };
        let (shape, span, root_offset) = match (&source, map_plan) {
            (NodeSource::Map { .. }, Some(plan_index)) => {
                let plan = self
                    .map_plans
                    .get(plan_index)
                    .ok_or(ModuleLiteralActivationRejection::MapSemantics)?;
                match &plan.hamt {
                    Some(hamt) => (
                        FragmentObjectShape::HamtMap,
                        hamt.physical_words,
                        hamt.head_offset,
                    ),
                    None => {
                        let (_, span) = node_shape_span(&source)?;
                        (FragmentObjectShape::FlatMap, span, 0)
                    }
                }
            }
            _ => {
                let (shape, span) = node_shape_span(&source)?;
                (shape, span, 0)
            }
        };
        let offset = self.words.len();
        Self::reserve_vec(&mut self.words, span)?;
        let end = offset
            .checked_add(span)
            .ok_or(ModuleLiteralActivationRejection::Capacity)?;
        self.words
            .resize(end, execution_word_proof().fragment_nil());
        if let (NodeSource::Map { .. }, Some(plan_index)) = (&source, map_plan) {
            if let Some(hamt) = self
                .map_plans
                .get(plan_index)
                .and_then(|plan| plan.hamt.as_ref())
            {
                Self::reserve_vec(&mut self.starts, hamt.starts.len())?;
                for start in &hamt.starts {
                    let absolute = offset
                        .checked_add(start.offset)
                        .ok_or(ModuleLiteralActivationRejection::Capacity)?;
                    let word_offset = WordOffset::new(
                        u64::try_from(absolute)
                            .map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
                    )
                    .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
                    self.starts.push(if start.private {
                        super::super::FragmentObjectStart::private_map_from_region_set_detach(
                            word_offset,
                            start.shape,
                        )
                    } else {
                        execution_word_proof().fragment_object_start(word_offset, start.shape)
                    });
                }
            } else {
                Self::reserve_vec(&mut self.starts, 1)?;
                let word_offset = WordOffset::new(
                    u64::try_from(offset)
                        .map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
                )
                .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
                self.starts
                    .push(execution_word_proof().fragment_object_start(word_offset, shape));
            }
        } else {
            Self::reserve_vec(&mut self.starts, 1)?;
            let word_offset = WordOffset::new(
                u64::try_from(offset).map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
            )
            .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
            self.starts
                .push(execution_word_proof().fragment_object_start(word_offset, shape));
        }
        if let (ModuleLiteralMapBuildMode::ScratchFlat, Some(source)) =
            (self.map_build_mode, map_source)
        {
            Self::reserve_vec(&mut self.map_source_loci, 1)?;
            self.map_source_loci.push((source, offset));
        }
        Self::reserve_vec(&mut self.nodes, 1)?;
        self.nodes.push(PlannedNode {
            source,
            offset,
            map_plan,
        });
        let root_offset = offset
            .checked_add(root_offset)
            .ok_or(ModuleLiteralActivationRejection::Capacity)?;
        let kind = if shape == FragmentObjectShape::Cons {
            FragmentReferenceKind::Cons
        } else {
            FragmentReferenceKind::Boxed
        };
        let word_offset = WordOffset::new(
            u64::try_from(root_offset).map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
        )
        .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
        let word = execution_word_proof().fragment_local(kind, segment_id(), word_offset);
        Ok(PlannedValue::Node { word })
    }

    fn encode_nodes(&mut self) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        let mut index = 0;
        while index < self.nodes.len() {
            let source = core::mem::replace(&mut self.nodes[index].source, NodeSource::Done);
            let offset = self.nodes[index].offset;
            let map_plan = self.nodes[index].map_plan;
            match source {
                NodeSource::Tuple(elements) => {
                    self.header(offset, ObjectKind::Tuple, elements.len())?;
                    for (field, value) in elements.iter().enumerate() {
                        let word = self.field_word(Source::Etf(value))?;
                        self.words[offset + 1 + field] = word;
                    }
                }
                NodeSource::ListCell {
                    elements,
                    index: element,
                    tail,
                } => {
                    self.words[offset] = self.field_word(Source::Etf(&elements[element]))?;
                    self.words[offset + 1] = if element + 1 < elements.len() {
                        self.field_word(Source::ListCell {
                            elements,
                            index: element + 1,
                            tail,
                        })?
                    } else {
                        self.field_word(Source::Etf(tail))?
                    };
                }
                NodeSource::Map { pairs, .. } => match map_plan {
                    Some(plan_index)
                        if self
                            .map_plans
                            .get(plan_index)
                            .is_some_and(|plan| plan.hamt.is_some()) =>
                    {
                        let layout = self
                            .map_plans
                            .get_mut(plan_index)
                            .and_then(|plan| plan.hamt.take())
                            .ok_or(ModuleLiteralActivationRejection::MapSemantics)?;
                        let result = self.encode_hamt_map(offset, pairs, &layout);
                        self.map_plans[plan_index].hamt = Some(layout);
                        result?;
                    }
                    _ => self.encode_flat_map(offset, pairs, map_plan)?,
                },
                NodeSource::MapKeys { pairs, map_plan } => {
                    self.header(offset, ObjectKind::Tuple, pairs.len())?;
                    for field in 0..pairs.len() {
                        let pair = map_plan
                            .and_then(|plan| self.map_plans.get(plan))
                            .and_then(|plan| plan.route.loader_order.get(field))
                            .copied()
                            .unwrap_or(field);
                        let key = &pairs
                            .get(pair)
                            .ok_or(ModuleLiteralActivationRejection::MapSemantics)?
                            .0;
                        self.words[offset + 1 + field] = self.map_field(Source::Etf(key))?;
                    }
                }
                NodeSource::NativeRecord {
                    record,
                    definition,
                    fields,
                } => {
                    self.header(offset, ObjectKind::NativeRecord, record.fields.len() + 1)?;
                    self.words[offset + 1] = definition;
                    for (physical, original) in fields.into_iter().enumerate() {
                        self.words[offset + 2 + physical] =
                            self.field_word(Source::Etf(&record.fields[original].1))?;
                    }
                }
                NodeSource::RecordFieldOrder(order) => {
                    self.header(offset, ObjectKind::Tuple, order.len())?;
                    for (original, sorted) in order.into_iter().enumerate() {
                        self.words[offset + 1 + original] = execution_word_proof()
                            .fragment_small(
                                i64::try_from(sorted)
                                    .map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
                            )
                            .map_err(ModuleLiteralActivationRejection::Word)?;
                    }
                }
                NodeSource::RecordDefinition {
                    record,
                    order,
                    fields,
                    hash,
                } => {
                    self.header(offset, ObjectKind::Tuple, record.fields.len() + 5)?;
                    self.words[offset + 1] = order;
                    self.words[offset + 2] = execution_word_proof()
                        .fragment_small(i64::from(hash))
                        .map_err(ModuleLiteralActivationRejection::Word)?;
                    self.words[offset + 3] = self.atom_fragment_word(&record.module)?;
                    self.words[offset + 4] = self.atom_fragment_word(&record.name)?;
                    self.words[offset + 5] =
                        self.atom_fragment_word(&Atom::known(if record.is_exported {
                            "true"
                        } else {
                            "false"
                        }))?;
                    for (physical, original) in fields.into_iter().enumerate() {
                        self.words[offset + 6 + physical] =
                            self.atom_fragment_word(&record.fields[original].0)?;
                    }
                }
                NodeSource::Float(value) => {
                    self.header(offset, ObjectKind::Float, 1)?;
                    self.words[offset + 1] = execution_word_proof()
                        .fragment_float_payload(value)
                        .map_err(ModuleLiteralActivationRejection::Numeric)?;
                }
                NodeSource::BigInt(value) => self.encode_bigint(offset, value)?,
                NodeSource::Binary {
                    kind,
                    bytes,
                    bit_len,
                    lease_id,
                } => self.encode_binary(offset, kind, bytes, bit_len, lease_id)?,
                NodeSource::LocalIdentity { kind, words, len } => {
                    self.header(offset, kind, len)?;
                    for (field, word) in words[..len].iter().enumerate() {
                        self.words[offset + 1 + field] =
                            execution_word_proof().fragment_bigint_limb(*word);
                    }
                }
                NodeSource::ExternalIdentity { kind, lease_id } => {
                    self.header(offset, kind, 2)?;
                    self.words[offset + 1] =
                        execution_word_proof().fragment_external_identity_marker();
                    self.words[offset + 2] = execution_word_proof()
                        .fragment_lease_id(lease_id)
                        .map_err(ModuleLiteralActivationRejection::ManifestWord)?;
                }
                NodeSource::Export(fun) => self.encode_export(offset, fun)?,
                NodeSource::NewFun(fun) => self.encode_new_fun(offset, fun)?,
                NodeSource::LocalFun(fun) => self.encode_local_fun(offset, fun)?,
                NodeSource::Done => return Err(ModuleLiteralActivationRejection::Capacity),
            }
            index += 1;
        }
        Ok(())
    }

    fn encode_flat_map(
        &mut self,
        offset: usize,
        pairs: &'image [(EtfTerm, EtfTerm)],
        map_plan: Option<usize>,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        let fields = pairs
            .len()
            .checked_add(2)
            .ok_or(ModuleLiteralActivationRejection::Capacity)?;
        self.header(offset, ObjectKind::FlatMap, fields)?;
        self.words[offset + 1] = FragmentStorageWord::from_region_set_scalar(
            u64::try_from(pairs.len()).map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
        );
        if pairs.is_empty() {
            self.words[offset + 2] = execution_word_proof().fragment_empty_tuple();
        } else {
            let keys = self.add_node(NodeSource::MapKeys { pairs, map_plan })?;
            let PlannedValue::Node { word } = keys else {
                return Err(ModuleLiteralActivationRejection::MapSemantics);
            };
            self.words[offset + 2] = word;
        }
        for field in 0..pairs.len() {
            let pair = map_plan
                .and_then(|plan| self.map_plans.get(plan))
                .and_then(|plan| plan.route.loader_order.get(field))
                .copied()
                .unwrap_or(field);
            let value = &pairs
                .get(pair)
                .ok_or(ModuleLiteralActivationRejection::MapSemantics)?
                .1;
            self.words[offset + 3 + field] = self.map_field(Source::Etf(value))?;
        }
        Ok(())
    }

    fn encode_hamt_map(
        &mut self,
        base: usize,
        pairs: &'image [(EtfTerm, EtfTerm)],
        layout: &ModuleHamtLayout,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        for child in &layout.children {
            self.encode_hamt_node(base, pairs, child)?;
        }
        let head = base
            .checked_add(layout.head_offset)
            .ok_or(ModuleLiteralActivationRejection::Capacity)?;
        let fields = layout
            .children
            .len()
            .checked_add(2)
            .ok_or(ModuleLiteralActivationRejection::Capacity)?;
        self.header(head, ObjectKind::HamtMap, fields)?;
        self.words[head + 1] =
            FragmentStorageWord::from_region_set_scalar(u64::from(layout.bitmap));
        self.words[head + 2] = FragmentStorageWord::from_region_set_scalar(
            u64::try_from(pairs.len()).map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
        );
        for (index, child) in layout.children.iter().enumerate() {
            self.words[head + 3 + index] = module_hamt_node_word(base, child)?;
        }
        Ok(())
    }

    fn encode_hamt_node(
        &mut self,
        base: usize,
        pairs: &'image [(EtfTerm, EtfTerm)],
        node: &ModuleHamtNode,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        match node {
            ModuleHamtNode::Leaf { pair, offset } => {
                self.encode_hamt_leaf(base, pairs, *pair, *offset)
            }
            ModuleHamtNode::Bitmap {
                bitmap,
                children,
                offset,
            } => {
                for child in children {
                    self.encode_hamt_node(base, pairs, child)?;
                }
                let start = base
                    .checked_add(*offset)
                    .ok_or(ModuleLiteralActivationRejection::Capacity)?;
                self.header(
                    start,
                    ObjectKind::HamtMap,
                    children
                        .len()
                        .checked_add(1)
                        .ok_or(ModuleLiteralActivationRejection::Capacity)?,
                )?;
                self.words[start + 1] =
                    FragmentStorageWord::from_region_set_scalar(u64::from(*bitmap));
                for (index, child) in children.iter().enumerate() {
                    self.words[start + 2 + index] = module_hamt_node_word(base, child)?;
                }
                Ok(())
            }
            ModuleHamtNode::Collision {
                pairs: leaves,
                offset,
            } => {
                for leaf in leaves {
                    self.encode_hamt_leaf(base, pairs, leaf.pair, leaf.offset)?;
                }
                let start = base
                    .checked_add(*offset)
                    .ok_or(ModuleLiteralActivationRejection::Capacity)?;
                self.header(start, ObjectKind::Tuple, leaves.len())?;
                for (index, leaf) in leaves.iter().enumerate() {
                    let leaf_node = ModuleHamtNode::Leaf {
                        pair: leaf.pair,
                        offset: leaf.offset,
                    };
                    self.words[start + 1 + index] = module_hamt_node_word(base, &leaf_node)?;
                }
                Ok(())
            }
        }
    }

    fn encode_hamt_leaf(
        &mut self,
        base: usize,
        pairs: &'image [(EtfTerm, EtfTerm)],
        pair: usize,
        offset: usize,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        let (key, value) = pairs
            .get(pair)
            .ok_or(ModuleLiteralActivationRejection::MapSemantics)?;
        let start = base
            .checked_add(offset)
            .ok_or(ModuleLiteralActivationRejection::Capacity)?;
        self.words[start] = self.map_field(Source::Etf(key))?;
        self.words[start + 1] = self.map_field(Source::Etf(value))?;
        Ok(())
    }

    fn field_word(
        &mut self,
        source: Source<'image>,
    ) -> Result<FragmentStorageWord, ModuleLiteralActivationRejection<Resolve::Error>> {
        match self.plan_value(source)? {
            PlannedValue::Inline(InlineValue::Small(value)) => execution_word_proof()
                .fragment_small(value)
                .map_err(ModuleLiteralActivationRejection::Word),
            PlannedValue::Inline(InlineValue::Atom(atom)) => self.atom_fragment_word(atom),
            PlannedValue::Inline(InlineValue::EmptyTuple) => {
                Ok(execution_word_proof().fragment_empty_tuple())
            }
            PlannedValue::Inline(InlineValue::Nil) => Ok(execution_word_proof().fragment_nil()),
            PlannedValue::Node { word } => Ok(word),
        }
    }

    fn map_field(
        &mut self,
        source: Source<'image>,
    ) -> Result<FragmentStorageWord, ModuleLiteralActivationRejection<Resolve::Error>> {
        match self.plan_value(source)? {
            PlannedValue::Inline(InlineValue::Small(value)) => execution_word_proof()
                .fragment_small(value)
                .map_err(ModuleLiteralActivationRejection::Word),
            PlannedValue::Inline(InlineValue::Atom(atom)) => self.atom_fragment_word(atom),
            PlannedValue::Inline(InlineValue::EmptyTuple) => {
                Ok(execution_word_proof().fragment_empty_tuple())
            }
            PlannedValue::Inline(InlineValue::Nil) => Ok(execution_word_proof().fragment_nil()),
            PlannedValue::Node { word } => {
                let reference = match word
                    .decode()
                    .map_err(ModuleLiteralActivationRejection::Word)?
                {
                    super::super::DecodedFragmentStorageWord::Local(reference) => reference,
                    _ => return Err(ModuleLiteralActivationRejection::Capacity),
                };
                let locus = InternalRootLocus::from(reference);
                if !self.internal_root_by_locus.contains_key(&locus) {
                    Self::reserve_vec(&mut self.roots, 1)?;
                    self.internal_root_by_locus
                        .try_reserve(1)
                        .map_err(|_| ModuleLiteralActivationRejection::Allocation)?;
                    let root = self.roots.len();
                    self.roots
                        .push(execution_word_proof().fragment_root_location(
                            match reference.kind() {
                                FragmentReferenceKind::Boxed => FragmentRootShape::Boxed,
                                FragmentReferenceKind::Cons => FragmentRootShape::Cons,
                            },
                            reference.segment(),
                            reference.word_offset(),
                        ));
                    if self.internal_root_by_locus.insert(locus, root).is_some() {
                        return Err(ModuleLiteralActivationRejection::Capacity);
                    }
                }
                Ok(word)
            }
        }
    }

    fn atom_fragment_word(
        &self,
        atom: &Atom,
    ) -> Result<FragmentStorageWord, ModuleLiteralActivationRejection<Resolve::Error>> {
        execution_word_proof()
            .fragment_atom(self.atom_index(atom)?)
            .map_err(ModuleLiteralActivationRejection::Word)
    }

    fn header(
        &mut self,
        offset: usize,
        kind: ObjectKind,
        fields: usize,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        self.words[offset] = execution_word_proof()
            .fragment_header(
                kind,
                u64::try_from(fields).map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
            )
            .map_err(ModuleLiteralActivationRejection::Word)?;
        Ok(())
    }

    fn encode_bigint(
        &mut self,
        offset: usize,
        value: &EtfBigInt,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        let digits = normalized_digits(&value.digits);
        let limb_count = digits.len().div_ceil(8);
        self.header(
            offset,
            ObjectKind::BigInt,
            limb_count
                .checked_add(1)
                .ok_or(ModuleLiteralActivationRejection::Capacity)?,
        )?;
        self.words[offset + 1] = execution_word_proof().fragment_bigint_sign(match value.sign {
            EtfSign::Positive => FragmentBigIntSign::Positive,
            EtfSign::Negative => FragmentBigIntSign::Negative,
        });
        for limb in 0..limb_count {
            let start = limb * 8;
            let mut bytes = [0_u8; 8];
            let source = &digits[start..digits.len().min(start + 8)];
            bytes[..source.len()].copy_from_slice(source);
            self.words[offset + 2 + limb] =
                execution_word_proof().fragment_bigint_limb(u64::from_le_bytes(bytes));
        }
        Ok(())
    }

    fn encode_binary(
        &mut self,
        offset: usize,
        kind: ObjectKind,
        bytes: &[u8],
        bit_len: u64,
        lease_id: Option<NonZeroU32>,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        match lease_id {
            Some(lease_id) => {
                self.header(offset, kind, 4)?;
                self.words[offset + 1] =
                    execution_word_proof().fragment_bigint_limb(BINARY_WINDOW_LEASED);
                self.words[offset + 2] = execution_word_proof().fragment_bigint_limb(bit_len);
                self.words[offset + 3] = execution_word_proof().fragment_bigint_limb(0);
                self.words[offset + 4] = execution_word_proof()
                    .fragment_lease_id(lease_id)
                    .map_err(ModuleLiteralActivationRejection::ManifestWord)?;
            }
            None => {
                let data_words = usize::try_from(bit_len.div_ceil(64))
                    .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
                self.header(
                    offset,
                    kind,
                    data_words
                        .checked_add(2)
                        .ok_or(ModuleLiteralActivationRejection::Capacity)?,
                )?;
                self.words[offset + 1] =
                    execution_word_proof().fragment_bigint_limb(BINARY_WINDOW_INLINE);
                self.words[offset + 2] = execution_word_proof().fragment_bigint_limb(bit_len);
                for word in 0..data_words {
                    let start = word * 8;
                    let mut chunk = [0_u8; 8];
                    let source = &bytes[start..bytes.len().min(start + 8)];
                    chunk[..source.len()].copy_from_slice(source);
                    self.words[offset + 3 + word] =
                        execution_word_proof().fragment_bigint_limb(u64::from_be_bytes(chunk));
                }
            }
        }
        Ok(())
    }

    fn encode_export(
        &mut self,
        offset: usize,
        fun: &erly_etf::Export,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        self.header(offset, ObjectKind::Fun, FUN_METADATA_WORDS)?;
        let scalar = execution_word_proof();
        self.words[offset + 1] = scalar.fragment_bigint_limb(1);
        self.words[offset + 2] = self.atom_fragment_word(&fun.module)?;
        self.words[offset + 3] = self.atom_fragment_word(&fun.function)?;
        self.words[offset + 4] = scalar.fragment_bigint_limb(u64::from(fun.arity));
        self.words[offset + 5] = scalar.fragment_bigint_limb(u64::from(u32::MAX));
        for slot in 6..=14 {
            self.words[offset + slot] = scalar.fragment_bigint_limb(0);
        }
        Ok(())
    }

    fn encode_new_fun(
        &mut self,
        offset: usize,
        fun: &'image NewFun,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        self.header(
            offset,
            ObjectKind::Fun,
            FUN_METADATA_WORDS
                .checked_add(fun.free_vars.len())
                .ok_or(ModuleLiteralActivationRejection::Capacity)?,
        )?;
        self.encode_local_fun_metadata(
            offset,
            &fun.module,
            &fun.module,
            u32::from(fun.arity),
            u32::MAX,
            fun.index,
            fun.old_index,
            fun.old_uniq as u32,
            Some(fun.uniq),
        )?;
        for (field, value) in fun.free_vars.iter().enumerate() {
            self.words[offset + 1 + FUN_METADATA_WORDS + field] =
                self.field_word(Source::Etf(value))?;
        }
        Ok(())
    }

    fn encode_local_fun(
        &mut self,
        offset: usize,
        fun: &ModuleLiteralLocalFun,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        self.header(offset, ObjectKind::Fun, FUN_METADATA_WORDS)?;
        self.encode_local_fun_metadata(
            offset,
            &fun.module,
            &fun.function,
            fun.arity,
            fun.fun_label,
            fun.index,
            fun.old_index,
            fun.old_uniq,
            fun.new_uniq,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_local_fun_metadata(
        &mut self,
        offset: usize,
        module: &Atom,
        function: &Atom,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: Option<[u8; 16]>,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        let scalar = execution_word_proof();
        self.words[offset + 1] = scalar.fragment_bigint_limb(0);
        self.words[offset + 2] = self.atom_fragment_word(module)?;
        self.words[offset + 3] = self.atom_fragment_word(function)?;
        self.words[offset + 4] = scalar.fragment_bigint_limb(u64::from(arity));
        self.words[offset + 5] = scalar.fragment_bigint_limb(u64::from(fun_label));
        self.words[offset + 6] = scalar.fragment_bigint_limb(u64::from(index));
        self.words[offset + 7] = scalar.fragment_bigint_limb(u64::from(old_index as u32));
        self.words[offset + 8] = scalar.fragment_bigint_limb(u64::from(old_uniq));
        let (marker, low, high) = match new_uniq {
            Some(bytes) => (
                1,
                u64::from_le_bytes(bytes[..8].try_into().expect("eight-byte prefix")),
                u64::from_le_bytes(bytes[8..].try_into().expect("eight-byte suffix")),
            ),
            None => (0, 0, 0),
        };
        self.words[offset + 9] = scalar.fragment_bigint_limb(marker);
        self.words[offset + 10] = scalar.fragment_bigint_limb(low);
        self.words[offset + 11] = scalar.fragment_bigint_limb(high);
        self.words[offset + 12] = scalar.fragment_bigint_limb(1);
        self.words[offset + 13] = scalar.fragment_bigint_limb(0);
        self.words[offset + 14] = scalar.fragment_bigint_limb(0);
        Ok(())
    }

    fn plan_image(
        &mut self,
        inputs: &[ModuleLiteralInput<'image>],
        definitions: &'image [EtfTerm],
    ) -> Result<(usize, usize), ModuleLiteralActivationRejection<Resolve::Error>> {
        Self::reserve_vec(&mut self.roles, inputs.len())?;
        for input in inputs {
            match input.storage {
                ModuleLiteralInputStorage::Etf(term) => self.plan_root(Source::Etf(term))?,
                ModuleLiteralInputStorage::LocalFun(fun) => {
                    self.plan_root(Source::LocalFun(fun))?
                }
            }
        }
        let image_role_count = self.roles.len();
        for definition in definitions {
            self.plan_root(Source::Etf(definition))?;
        }
        let public_root_count = self.roots.len();
        self.encode_nodes()?;
        Ok((image_role_count, public_root_count))
    }

    fn build_fragment(
        &mut self,
    ) -> Result<super::super::LocalFragmentBuilding, ModuleLiteralActivationRejection<Resolve::Error>>
    {
        let published_words = WordCount::new(
            u64::try_from(self.words.len())
                .map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
        )
        .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
        let manifest = exact_boxed(core::mem::take(&mut self.manifest))?;
        let roots = exact_vec(core::mem::take(&mut self.roots))?;
        let words = core::mem::take(&mut self.words);
        let starts = core::mem::take(&mut self.starts);
        let segment = execution_word_proof().structural_fragment_segment(
            segment_id(),
            published_words,
            words,
            starts,
        );
        let mut segments = empty_exact_vec(1)?;
        segments.push(segment);
        let candidate = execution_word_proof().fragment_storage_seal_candidate(segments, roots);
        let (proof, _) = candidate
            .seal()
            .map_err(|error| ModuleLiteralActivationRejection::Structural(error.reason()))?
            .into_parts();
        self.lease
            .build_module_literal_fragment(proof, manifest)
            .map_err(ModuleLiteralActivationRejection::Fragment)
    }

    fn prepare_map_plans(
        &mut self,
        building: &super::super::LocalFragmentBuilding,
        schedule: &CanonicalFragmentMapSchedule,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        for index in 0..self.map_source_loci.len() {
            let (source, offset) = self.map_source_loci[index];
            if self.map_plan_by_source.contains_key(&source) {
                continue;
            }
            let location = execution_word_proof().fragment_root_location(
                FragmentRootShape::Boxed,
                segment_id(),
                WordOffset::new(
                    u64::try_from(offset)
                        .map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
                )
                .map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
            );
            let map = building
                .module_literal_storage()
                .resolve_location(location)
                .ok_or(ModuleLiteralActivationRejection::MapSemantics)?;
            let route = schedule
                .module_literal_build_plan(building, map)
                .map_err(|rejection| match rejection {
                    PersistentMapRejection::Storage { .. }
                    | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
                        ModuleLiteralActivationRejection::Allocation
                    }
                    _ => ModuleLiteralActivationRejection::MapSemantics,
                })?;
            let hamt = if route.pair_hashes.len() > PERSISTENT_FLAT_MAP_LIMIT {
                Some(module_hamt_layout(&route)?)
            } else {
                None
            };
            let plan_index = self.map_plans.len();
            Self::reserve_vec(&mut self.map_plans, 1)?;
            self.map_plan_by_source
                .try_reserve(1)
                .map_err(|_| ModuleLiteralActivationRejection::Allocation)?;
            if self.map_plan_by_source.insert(source, plan_index).is_some() {
                return Err(ModuleLiteralActivationRejection::MapSemantics);
            }
            self.map_plans.push(ModuleLiteralMapPlan { route, hamt });
        }
        Ok(())
    }

    fn reset_graph(&mut self) {
        self.nodes.clear();
        self.words.clear();
        self.starts.clear();
        self.roots.clear();
        self.roles.clear();
        self.manifest.clear();
        self.internal_root_by_locus.clear();
        self.map_source_loci.clear();
        self.map_build_mode = ModuleLiteralMapBuildMode::Final;
    }

    fn finish(
        mut self,
        inputs: &[ModuleLiteralInput<'image>],
        definitions: &'image [EtfTerm],
        activation: ModuleLiteralActivationIdentity,
    ) -> Result<ActivatedModuleLiteralCohort, ModuleLiteralActivationRejection<Resolve::Error>>
    {
        let qualification = ModuleLiteralSourceQualification::new();
        self.resolve_atoms(inputs)?;
        let mut definition_inputs = Vec::new();
        Self::reserve_vec(&mut definition_inputs, definitions.len())?;
        definition_inputs.extend(definitions.iter().map(ModuleLiteralInput::etf));
        self.resolve_atoms(&definition_inputs)?;
        let (image_role_count, public_root_count) = self.plan_image(inputs, definitions)?;
        let (image_role_count, public_root_count) = if self.map_source_loci.is_empty() {
            self.map_build_mode = ModuleLiteralMapBuildMode::Final;
            (image_role_count, public_root_count)
        } else {
            // Source loci and map schedule ordinals belong to the complete
            // image traversal, including shared non-map roots. Keep that graph
            // intact across both passes; synchronous sealing batches its raw
            // extents and initialization without changing those identities.
            let scratch = self.build_fragment()?;
            let schedule = prepare_module_literal_fragment_map_schedule(&scratch)
                .map_err(|_| ModuleLiteralActivationRejection::MapSemantics)?;
            self.prepare_map_plans(&scratch, &schedule)?;
            drop(schedule);
            drop(scratch);
            self.reset_graph();
            self.plan_image(inputs, definitions)?
        };
        if self.roots.is_empty() {
            debug_assert!(self.manifest.is_empty());
            let mut roles = empty_exact_vec(self.roles.len())?;
            for (ordinal, role) in self.roles.into_iter().enumerate() {
                match role {
                    RootRole::Inline(value) => roles.push(ActivatedModuleLiteralRole {
                        activation: Arc::clone(&qualification),
                        ordinal,
                        storage: ActivatedModuleLiteralRoleStorage::Inline(value),
                    }),
                    RootRole::Fragment(_) => {
                        return Err(ModuleLiteralActivationRejection::RootArity);
                    }
                }
            }
            let semantic = activated_semantic_forest(&roles, &[], &[])?;
            return Ok(ActivatedModuleLiteralCohort {
                state: Arc::new(ActivatedModuleLiteralState {
                    identity: activation,
                    qualification,
                    vm: self.lease.state.vm.clone(),
                    roles: roles.into_boxed_slice(),
                    image_role_count,
                    roots: Box::new([]),
                    area: None,
                    hamts: None,
                    semantic: Arc::new(semantic),
                }),
            });
        }
        let building = self.build_fragment()?;
        let schedule = prepare_module_literal_fragment_map_schedule(&building)
            .map_err(|_| ModuleLiteralActivationRejection::MapSemantics)?;
        let requires_lineage = schedule.requires_module_literal_lineage();
        let lineage = requires_lineage
            .then(|| {
                schedule
                    .compact_module_literal_lineage(&building, public_root_count)
                    .map_err(|_| ModuleLiteralActivationRejection::MapSemantics)
            })
            .transpose()?;
        let roles = activated_roles(
            self.roles,
            &building,
            lineage.as_deref().map(|lineage| &lineage[0]),
            public_root_count,
            &qualification,
        )?;
        let public_hamt_states = activated_public_hamt_states(
            &building,
            lineage.as_deref().map(|lineage| &lineage[0]),
            public_root_count,
        )?;
        let has_hamt_states = lineage
            .as_deref()
            .is_some_and(|lineage| !lineage[0].large_postorder().is_empty());
        let fragment = match lineage {
            Some(lineage) => building
                .retain_module_literal_map_lineage(lineage)
                .and_then(super::super::LocalFragmentBuilding::seal),
            None => building.seal(),
        }
        .map_err(ModuleLiteralActivationRejection::Fragment)?;
        drop(schedule);
        let fragment = fragment
            .stamp_activated_module_literal_origin(
                Arc::clone(&qualification),
                self.lease.state.vm.clone(),
            )
            .map_err(ModuleLiteralActivationRejection::Fragment)?;
        let shared = fragment
            .into_shared()
            .map_err(ModuleLiteralActivationRejection::Share)?;
        let roots = if requires_lineage {
            shared.publish_module_literal_public_roots()
        } else {
            shared.publish_roots()
        }
        .map_err(ModuleLiteralActivationRejection::Roots)?;
        drop(shared);
        let roots = roots.into_roots();
        if roots.len() != public_root_count {
            return Err(ModuleLiteralActivationRejection::RootArity);
        }
        let roots = exact_boxed(roots)?;
        let prepared_hamts = if has_hamt_states {
            let mut selected = empty_exact_vec(public_root_count)?;
            selected.extend(
                roots
                    .iter()
                    .cloned()
                    .zip(public_hamt_states.iter().copied()),
            );
            let prepared =
                PreparedSharedModuleLiteralImport::prepare_activation(selected.into_boxed_slice())
                    .map_err(|rejection| match rejection {
                        ModuleLiteralImportPreparationRejection::Storage => {
                            ModuleLiteralActivationRejection::Allocation
                        }
                        ModuleLiteralImportPreparationRejection::InvalidRoot
                        | ModuleLiteralImportPreparationRejection::InvalidLineage
                        | ModuleLiteralImportPreparationRejection::MixedBacking => {
                            ModuleLiteralActivationRejection::MapSemantics
                        }
                    })?;
            Some(
                prepare_activated_module_literal_hamt_cohort(prepared).map_err(|rejection| {
                    match rejection {
                        ModuleLiteralImportPreparationRejection::Storage => {
                            ModuleLiteralActivationRejection::Allocation
                        }
                        ModuleLiteralImportPreparationRejection::InvalidRoot
                        | ModuleLiteralImportPreparationRejection::InvalidLineage
                        | ModuleLiteralImportPreparationRejection::MixedBacking => {
                            ModuleLiteralActivationRejection::MapSemantics
                        }
                    }
                })?,
            )
        } else {
            None
        };
        let semantic = activated_semantic_forest(
            &roles,
            &roots,
            prepared_hamts.as_ref().map_or(&[], |hamts| hamts.stores()),
        )?;
        let semantic = Arc::new(semantic);
        let hamts = prepared_hamts
            .map(|hamts| {
                hamts
                    .finish(Arc::clone(&semantic), roles.len())
                    .map(Arc::new)
            })
            .transpose()
            .map_err(|rejection| match rejection {
                PersistentMapRejection::Storage { .. }
                | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
                    ModuleLiteralActivationRejection::Allocation
                }
                _ => ModuleLiteralActivationRejection::MapSemantics,
            })?;
        let area_words = semantic
            .module_literal_area_and_root_words()
            .map_err(|rejection| match rejection {
                PersistentMapRejection::Storage { .. }
                | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
                    ModuleLiteralActivationRejection::Allocation
                }
                _ => ModuleLiteralActivationRejection::MapSemantics,
            })?;
        let area = if let Some((original_semantic_words, per_root_words)) = area_words {
            // The area retains the original public Fragment-root prefix;
            // inline roles and private HAMT Store roots remain forest-only.
            let mut per_root_words = per_root_words.into_vec();
            per_root_words.truncate(roots.len());
            let per_root_words = per_root_words.into_boxed_slice();
            let mut area_roots = empty_exact_vec(roots.len())?;
            area_roots.extend(roots.iter().cloned());
            Some(
                ResidentLiteralArea::from_roots(
                    area_roots,
                    original_semantic_words,
                    per_root_words,
                )
                .map_err(|rejection| match rejection {
                    super::super::ResidentLiteralAreaBuildRejection::Allocation => {
                        ModuleLiteralActivationRejection::Allocation
                    }
                    _ => ModuleLiteralActivationRejection::MapSemantics,
                })?,
            )
        } else {
            None
        };
        if let Some(area) = &area {
            qualification
                .bind_area(area)
                .map_err(ModuleLiteralActivationRejection::Fragment)?;
        }
        Ok(ActivatedModuleLiteralCohort {
            state: Arc::new(ActivatedModuleLiteralState {
                identity: activation,
                qualification,
                vm: self.lease.state.vm.clone(),
                roles,
                image_role_count,
                roots,
                area,
                hamts,
                semantic,
            }),
        })
    }
}

enum ExternalOwner {
    Ref(Ref),
    Port(Port),
    Pid(Pid),
}

fn segment_id() -> SegmentId {
    SegmentId::new(FRAGMENT_SEGMENT).expect("one is the canonical module literal segment")
}

fn node_shape_span<Error>(
    source: &NodeSource<'_>,
) -> Result<(FragmentObjectShape, usize), ModuleLiteralActivationRejection<Error>> {
    let result = match source {
        NodeSource::Tuple(elements) => (FragmentObjectShape::Tuple, elements.len().checked_add(1)),
        NodeSource::ListCell { .. } => (FragmentObjectShape::Cons, Some(2)),
        NodeSource::Map { pairs, .. } => (FragmentObjectShape::FlatMap, pairs.len().checked_add(3)),
        NodeSource::MapKeys { pairs, .. } => {
            (FragmentObjectShape::Tuple, pairs.len().checked_add(1))
        }
        NodeSource::NativeRecord { record, .. } => (
            FragmentObjectShape::NativeRecord,
            record.fields.len().checked_add(2),
        ),
        NodeSource::RecordDefinition { record, .. } => (
            FragmentObjectShape::Tuple,
            record.fields.len().checked_add(6),
        ),
        NodeSource::RecordFieldOrder(order) => {
            (FragmentObjectShape::Tuple, order.len().checked_add(1))
        }
        NodeSource::Float(_) => (FragmentObjectShape::Float, Some(2)),
        NodeSource::BigInt(value) => (
            FragmentObjectShape::BigInt,
            normalized_digits(&value.digits)
                .len()
                .div_ceil(8)
                .checked_add(2),
        ),
        NodeSource::Binary {
            bit_len, lease_id, ..
        } => (
            if bit_len.is_multiple_of(8) {
                FragmentObjectShape::Binary
            } else {
                FragmentObjectShape::BitBinary
            },
            if lease_id.is_some() {
                Some(5)
            } else {
                usize::try_from(bit_len.div_ceil(64))
                    .ok()
                    .and_then(|data| data.checked_add(3))
            },
        ),
        NodeSource::LocalIdentity { kind, len, .. } => (identity_shape(*kind), len.checked_add(1)),
        NodeSource::ExternalIdentity { kind, .. } => (identity_shape(*kind), Some(3)),
        NodeSource::Export(_) | NodeSource::LocalFun(_) => {
            (FragmentObjectShape::Fun, Some(1 + FUN_METADATA_WORDS))
        }
        NodeSource::NewFun(fun) => (
            FragmentObjectShape::Fun,
            fun.free_vars.len().checked_add(1 + FUN_METADATA_WORDS),
        ),
        NodeSource::Done => return Err(ModuleLiteralActivationRejection::Capacity),
    };
    result
        .1
        .map(|span| (result.0, span))
        .ok_or(ModuleLiteralActivationRejection::Capacity)
}

fn module_hamt_layout<Error>(
    route: &ModuleLiteralFragmentMapBuildPlan,
) -> Result<Arc<ModuleHamtLayout>, ModuleLiteralActivationRejection<Error>> {
    if route.pair_hashes.len() <= PERSISTENT_FLAT_MAP_LIMIT
        || route.semantic_order.len() != route.pair_hashes.len()
        || route.loader_order.len() != route.pair_hashes.len()
    {
        return Err(ModuleLiteralActivationRejection::MapSemantics);
    }
    route
        .hamt
        .clone()
        .ok_or(ModuleLiteralActivationRejection::MapSemantics)
}

fn module_hamt_node_word<Error>(
    base: usize,
    node: &ModuleHamtNode,
) -> Result<FragmentStorageWord, ModuleLiteralActivationRejection<Error>> {
    let (relative, kind) = match node {
        ModuleHamtNode::Leaf { offset, .. } => (*offset, FragmentReferenceKind::Cons),
        ModuleHamtNode::Bitmap { offset, .. } | ModuleHamtNode::Collision { offset, .. } => {
            (*offset, FragmentReferenceKind::Boxed)
        }
    };
    let offset = base
        .checked_add(relative)
        .ok_or(ModuleLiteralActivationRejection::Capacity)?;
    let offset = WordOffset::new(
        u64::try_from(offset).map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
    )
    .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
    Ok(execution_word_proof().fragment_local(kind, segment_id(), offset))
}

fn identity_shape(kind: ObjectKind) -> FragmentObjectShape {
    match kind {
        ObjectKind::Ref => FragmentObjectShape::Ref,
        ObjectKind::Port => FragmentObjectShape::Port,
        ObjectKind::Pid => FragmentObjectShape::Pid,
        _ => unreachable!("module identity planning admits only Ref, Port, or Pid"),
    }
}

fn normalized_digits(digits: &[u8]) -> &[u8] {
    let len = digits
        .iter()
        .rposition(|digit| *digit != 0)
        .map_or(0, |index| index + 1);
    &digits[..len]
}

fn bigint_small(value: &EtfBigInt) -> Option<i64> {
    let digits = normalized_digits(&value.digits);
    if digits.len() > 8 {
        return None;
    }
    let mut bytes = [0_u8; 8];
    bytes[..digits.len()].copy_from_slice(digits);
    let magnitude = u64::from_le_bytes(bytes);
    let signed = match value.sign {
        EtfSign::Positive => i128::from(magnitude),
        EtfSign::Negative => -i128::from(magnitude),
    };
    i64::try_from(signed)
        .ok()
        .filter(|value| (crate::fixnum::FIXNUM_MIN..=crate::fixnum::FIXNUM_MAX).contains(value))
}

fn activated_roles<Error>(
    roles: Vec<RootRole>,
    building: &super::super::LocalFragmentBuilding,
    lineage: Option<&super::super::persistent_map_store::ModuleLiteralMapLineage>,
    public_root_count: usize,
    qualification: &Arc<ModuleLiteralSourceQualification>,
) -> Result<Box<[ActivatedModuleLiteralRole]>, ModuleLiteralActivationRejection<Error>> {
    let mut values = empty_exact_vec(roles.len())?;
    for (ordinal, role) in roles.into_iter().enumerate() {
        let storage = match role {
            RootRole::Inline(value) => ActivatedModuleLiteralRoleStorage::Inline(value),
            RootRole::Fragment(root) => {
                if root >= public_root_count {
                    return Err(ModuleLiteralActivationRejection::RootArity);
                }
                let resolved = building
                    .module_literal_resolve_root(root)
                    .map_err(|_| ModuleLiteralActivationRejection::RootArity)?;
                match lineage.and_then(|lineage| lineage.representation(resolved)) {
                    Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }) => {
                        ActivatedModuleLiteralRoleStorage::Hamt { root, state_index }
                    }
                    Some(ModuleLiteralMapRepresentation::Flat { .. }) | None => {
                        ActivatedModuleLiteralRoleStorage::Fragment { root }
                    }
                }
            }
        };
        values.push(ActivatedModuleLiteralRole {
            activation: Arc::clone(qualification),
            ordinal,
            storage,
        });
    }
    Ok(values.into_boxed_slice())
}

fn activated_semantic_forest<Error>(
    roles: &[ActivatedModuleLiteralRole],
    roots: &[SharedFragmentRoot],
    stores: &[Arc<PersistentMapStore>],
) -> Result<PersistentSemanticForest, ModuleLiteralActivationRejection<Error>> {
    let root_count = roles
        .len()
        .checked_add(stores.len())
        .ok_or(ModuleLiteralActivationRejection::Capacity)?;
    let mut semantic_roots = empty_exact_vec(root_count)?;
    for role in roles {
        let root = match &role.storage {
            ActivatedModuleLiteralRoleStorage::Inline(ActivatedModuleLiteralInline::Small(
                value,
            )) => PersistentRoot::inline(
                PortableImmediate::small(*value)
                    .map_err(|_| ModuleLiteralActivationRejection::RootArity)?,
            ),
            ActivatedModuleLiteralRoleStorage::Inline(ActivatedModuleLiteralInline::Atom(atom)) => {
                PersistentRoot::inline(PortableImmediate::atom(atom.atom().clone()))
            }
            ActivatedModuleLiteralRoleStorage::Inline(ActivatedModuleLiteralInline::EmptyTuple) => {
                PersistentRoot::inline(PortableImmediate::empty_tuple())
            }
            ActivatedModuleLiteralRoleStorage::Inline(ActivatedModuleLiteralInline::Nil) => {
                PersistentRoot::inline(PortableImmediate::nil())
            }
            ActivatedModuleLiteralRoleStorage::Fragment { root }
            | ActivatedModuleLiteralRoleStorage::Hamt { root, .. } => {
                let root = roots
                    .get(*root)
                    .ok_or(ModuleLiteralActivationRejection::RootArity)?;
                PersistentRoot::from_module_literal_fragment(root.clone())
            }
        };
        semantic_roots.push(root);
    }
    // Public role ordinals stay the prefix. Each HAMT state then owns one
    // source-qualified semantic root in the same literal forest, preserving
    // nested Fragment map lineage instead of rebuilding a generic Store view.
    semantic_roots.extend(stores.iter().cloned().map(|store| {
        PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(store))
    }));
    PersistentSemanticForest::from_module_literal_roots(semantic_roots, stores).map_err(
        |rejection| match rejection {
            PersistentMapRejection::Storage { .. }
            | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
                ModuleLiteralActivationRejection::Allocation
            }
            _ => ModuleLiteralActivationRejection::MapSemantics,
        },
    )
}

fn activated_public_hamt_states<Error>(
    building: &super::super::LocalFragmentBuilding,
    lineage: Option<&super::super::persistent_map_store::ModuleLiteralMapLineage>,
    public_root_count: usize,
) -> Result<Box<[Option<usize>]>, ModuleLiteralActivationRejection<Error>> {
    let mut states = empty_exact_vec(public_root_count)?;
    for root in 0..public_root_count {
        let resolved = building
            .module_literal_resolve_root(root)
            .map_err(|_| ModuleLiteralActivationRejection::RootArity)?;
        states.push(
            match lineage.and_then(|lineage| lineage.representation(resolved)) {
                Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }) => Some(state_index),
                Some(ModuleLiteralMapRepresentation::Flat { .. }) | None => None,
            },
        );
    }
    Ok(states.into_boxed_slice())
}

fn empty_exact_vec<T, Error>(
    len: usize,
) -> Result<Vec<T>, ModuleLiteralActivationRejection<Error>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| ModuleLiteralActivationRejection::Allocation)?;
    if values.capacity() != len {
        return Err(ModuleLiteralActivationRejection::Allocation);
    }
    Ok(values)
}

fn exact_vec<T, Error>(source: Vec<T>) -> Result<Vec<T>, ModuleLiteralActivationRejection<Error>> {
    let mut exact = empty_exact_vec(source.len())?;
    exact.extend(source);
    Ok(exact)
}

fn exact_boxed<T, Error>(
    source: Vec<T>,
) -> Result<Box<[T]>, ModuleLiteralActivationRejection<Error>> {
    Ok(exact_vec(source)?.into_boxed_slice())
}

impl ScopedModuleActivationLease<'_> {
    /// Activate the public image and private actual record definition roots.
    ///
    /// Private roots share the exact immutable activation and remain outside
    /// the portable image prefix. They retain literal storage, not code leases.
    ///
    /// # Errors
    /// Returns the same complete activation refusals as the image-only method.
    #[doc(hidden)]
    pub fn activate_module_literal_image_with_record_definitions<'image, Resolve>(
        &self,
        inputs: &[ModuleLiteralInput<'image>],
        definitions: &'image [EtfTerm],
        activation: ModuleLiteralActivationIdentity,
        resolve_atom: Resolve,
    ) -> Result<ActivatedModuleLiteralCohort, ModuleLiteralActivationRejection<Resolve::Error>>
    where
        Resolve: AtomResolver,
    {
        ModuleLiteralPlanner::new(*self, resolve_atom).finish(inputs, definitions, activation)
    }
}

impl SchedulerTermLease {
    /// Activate the public image and private actual record definition roots.
    ///
    /// Private roots share the exact immutable activation and remain outside
    /// the portable image prefix. They retain literal storage, not code leases.
    ///
    /// # Errors
    /// Returns the same complete activation refusals as the image-only method.
    #[doc(hidden)]
    pub fn activate_module_literal_image_with_record_definitions<'image, Resolve>(
        &self,
        inputs: &[ModuleLiteralInput<'image>],
        definitions: &'image [EtfTerm],
        activation: ModuleLiteralActivationIdentity,
        resolve_atom: Resolve,
    ) -> Result<ActivatedModuleLiteralCohort, ModuleLiteralActivationRejection<Resolve::Error>>
    where
        Resolve: AtomResolver,
    {
        self.scoped_module_activation_lease()
            .activate_module_literal_image_with_record_definitions(
                inputs,
                definitions,
                activation,
                resolve_atom,
            )
    }

    /// Activate one complete portable module term image in this exact VM.
    ///
    /// Atom and identity resolution, graph planning, manifest construction,
    /// structural validation, and complete shared-root publication occur as
    /// one operation. Compound entries share one immutable backing. Inline
    /// entries publish no Fragment when the image contains no compound value.
    ///
    /// # Errors
    ///
    /// Rejects atom or identity resolution failures, unsupported portable
    /// families, allocation or representation bounds, invalid destination map
    /// semantics, and Fragment lifecycle closure without returning a partial
    /// cohort.
    pub fn activate_module_literal_image<'image, Resolve>(
        &self,
        inputs: &'image [ModuleLiteralInput<'image>],
        activation: ModuleLiteralActivationIdentity,
        resolve_atom: Resolve,
    ) -> Result<ActivatedModuleLiteralCohort, ModuleLiteralActivationRejection<Resolve::Error>>
    where
        Resolve: AtomResolver,
    {
        ModuleLiteralPlanner::new(self.scoped_module_activation_lease(), resolve_atom).finish(
            inputs,
            &[],
            activation,
        )
    }

    /// Construct the actual tuple graph for one admitted module definition.
    ///
    /// # Errors
    /// Refuses native scratch allocation or unrepresentable field geometry.
    #[doc(hidden)]
    pub fn native_record_definition_literal<ResolveError>(
        module: &AtomIndex,
        name: &AtomIndex,
        exported: bool,
        fields: &[AtomIndex],
    ) -> Result<EtfTerm, ModuleLiteralActivationRejection<ResolveError>> {
        let count = fields.len();
        let hash = crate::execution_word::native_record_definition_hash(
            module.atom(),
            name.atom(),
            exported,
            count,
            fields.iter().map(AtomIndex::atom),
        )
        .map_err(|_| ModuleLiteralActivationRejection::Allocation)?;
        let mut sorted = empty_exact_vec(count)?;
        sorted.extend(0..count);
        sorted.sort_unstable_by_key(|index| (fields[*index].index(), *index));
        let mut order = empty_exact_vec(count)?;
        order.resize(count, EtfTerm::Integer(0));
        for (physical, original) in sorted.iter().copied().enumerate() {
            order[original] = EtfTerm::Integer(
                i32::try_from(physical).map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
            );
        }
        let hash = if let Ok(hash) = i32::try_from(hash) {
            EtfTerm::Integer(hash)
        } else {
            let mut digits = empty_exact_vec(4)?;
            digits.extend_from_slice(&hash.to_le_bytes());
            EtfTerm::BigInt(EtfBigInt {
                sign: EtfSign::Positive,
                digits,
            })
        };
        let mut definition = empty_exact_vec(
            count
                .checked_add(5)
                .ok_or(ModuleLiteralActivationRejection::Capacity)?,
        )?;
        definition.extend([
            EtfTerm::Tuple(order),
            hash,
            EtfTerm::Atom(module.atom().clone()),
            EtfTerm::Atom(name.atom().clone()),
            EtfTerm::Atom(Atom::known(if exported { "true" } else { "false" })),
        ]);
        definition.extend(
            sorted
                .into_iter()
                .map(|index| EtfTerm::Atom(fields[index].atom().clone())),
        );
        Ok(EtfTerm::Tuple(definition))
    }
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;

    use crate::{VmIdentityDomain, VmIdentityRuntimeOwner};

    use super::*;

    fn term_domain() -> (
        VmIdentityRuntimeOwner,
        super::super::TermDomainOwner,
        SchedulerTermLease,
    ) {
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm);
        let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
        (runtime, owner, lease)
    }

    fn resolve_atom(atom: Atom) -> Result<AtomIndex, Infallible> {
        Ok(atom_registry::intern_atom(&atom))
    }

    fn activation_identity() -> ModuleLiteralActivationIdentity {
        ModuleLiteralActivationIdentity::new(
            NonZeroU64::new(1).unwrap(),
            NonZeroU64::new(1).unwrap(),
        )
    }

    #[test]
    fn module_literal_area_and_root_words_reuses_scratch_without_changing_sizes() {
        let (_runtime, _owner, lease) = term_domain();
        let nested = EtfTerm::Tuple(vec![EtfTerm::Map(
            (0_u8..40)
                .map(|key| {
                    (
                        EtfTerm::SmallInteger(key),
                        EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key)]),
                    )
                })
                .collect(),
        )]);
        let inline = EtfTerm::SmallInteger(7);
        let cohort = lease
            .activate_module_literal_image(
                &[
                    ModuleLiteralInput::etf(&nested),
                    ModuleLiteralInput::etf(&inline),
                ],
                activation_identity(),
                resolve_atom,
            )
            .unwrap();
        let mut roots =
            vec![PersistentRoot::from_module_literal_fragment(cohort.state.roots[0].clone()); 2];
        roots.push(PersistentRoot::inline(PortableImmediate::small(7).unwrap()));
        let stores = cohort
            .state
            .hamts
            .as_ref()
            .map_or(&[][..], |hamts| hamts.stores());
        // Retain the same explicit Store-root suffix as the module planner.
        roots.extend(stores.iter().cloned().map(|store| {
            PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(store))
        }));
        let forest = PersistentSemanticForest::from_module_literal_roots(roots, stores).unwrap();
        let (area, roots) = forest
            .module_literal_area_and_root_words()
            .unwrap()
            .unwrap();
        assert_eq!(
            Some(area),
            super::super::super::persistent_map_store::module_literal_area_words(&forest).unwrap()
        );
        for (index, words) in roots.iter().enumerate() {
            assert_eq!(
                Some(*words),
                super::super::super::persistent_map_store::module_literal_root_words(
                    &forest, index
                )
                .unwrap()
            );
        }
        assert_eq!(roots[0], roots[1]);
        assert_eq!(roots[2], 0);
        // Store roots add their own source-qualified allocations. Check the
        // once-only physical Fragment property separately from those Stores.
        let plain = EtfTerm::Tuple(vec![EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7)])]);
        let plain = lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&plain)],
                activation_identity(),
                resolve_atom,
            )
            .unwrap();
        let forest = PersistentSemanticForest::from_module_literal_roots(
            vec![PersistentRoot::from_module_literal_fragment(plain.state.roots[0].clone()); 2],
            &[],
        )
        .unwrap();
        let (area, roots) = forest
            .module_literal_area_and_root_words()
            .unwrap()
            .unwrap();
        assert_eq!(roots[0], roots[1]);
        assert_eq!(
            area, roots[0],
            "shared roots count their original graph once"
        );
    }

    #[test]
    fn native_record_atom_work_reservation_refuses_before_graph_construction() {
        let (_runtime, _owner, lease) = term_domain();
        let record = EtfTerm::NativeRecord(Box::new(NativeRecord {
            module: Atom::known("literal_record_module"),
            name: Atom::known("literal_record_name"),
            is_exported: false,
            fields: (0..16)
                .map(|index| {
                    (
                        Atom::known(&format!("literal_field_{index}")),
                        EtfTerm::Atom(Atom::known(&format!("literal_value_{index}"))),
                    )
                })
                .collect(),
        }));
        let inputs = [ModuleLiteralInput::etf(&record)];
        let before = lease.fragment_lifecycle_snapshot_for_test();
        let mut visited = Vec::new();
        let mut planner =
            ModuleLiteralPlanner::new(lease.scoped_module_activation_lease(), |atom: Atom| {
                visited.push(atom.clone());
                resolve_atom(atom)
            });
        RESERVATION_FAILURE_AFTER.with(|fault| fault.set(Some(1)));
        let result = planner.resolve_atoms(&inputs);
        RESERVATION_FAILURE_AFTER.with(|fault| fault.set(None));
        assert!(matches!(
            result,
            Err(ModuleLiteralActivationRejection::Allocation)
        ));
        assert!(planner.nodes.is_empty());
        assert!(planner.roots.is_empty());
        assert!(planner.words.is_empty());
        assert!(planner.manifest.is_empty());
        drop(planner);
        assert_eq!(
            visited,
            [
                Atom::known("literal_record_module"),
                Atom::known("literal_record_name"),
                Atom::known("false")
            ]
        );
        assert_eq!(lease.fragment_lifecycle_snapshot_for_test(), before);

        // Retry the same source: metadata names retain reverse visitation and
        // field values retain forward visitation after the stack unwinds.
        let mut visited = Vec::new();
        ModuleLiteralPlanner::new(lease.scoped_module_activation_lease(), |atom: Atom| {
            visited.push(atom.clone());
            resolve_atom(atom)
        })
        .resolve_atoms(&inputs)
        .unwrap();
        let mut expected = vec![
            Atom::known("literal_record_module"),
            Atom::known("literal_record_name"),
            Atom::known("false"),
        ];
        expected.extend(
            (0..16)
                .rev()
                .map(|index| Atom::known(&format!("literal_field_{index}"))),
        );
        expected.extend((0..16).map(|index| Atom::known(&format!("literal_value_{index}"))));
        assert_eq!(visited, expected);
    }

    #[test]
    fn portable_inline_image_uses_no_fragment_and_resolves_each_atom_once() {
        let (_runtime, _owner, lease) = term_domain();
        let ok = Atom::known("module_literal_inline_ok");
        let values = [
            EtfTerm::SmallInteger(7),
            EtfTerm::Atom(ok.clone()),
            EtfTerm::Nil,
            EtfTerm::Atom(ok),
        ];
        let inputs = values
            .iter()
            .map(ModuleLiteralInput::etf)
            .collect::<Vec<_>>();
        let before = lease.fragment_lifecycle_snapshot_for_test();
        let mut resolutions = 0_usize;
        let cohort = lease
            .activate_module_literal_image(&inputs, activation_identity(), |atom| {
                resolutions += 1;
                resolve_atom(atom)
            })
            .unwrap();
        assert_eq!(resolutions, 1);
        assert_eq!(cohort.len(), 4);
        assert!(cohort.belongs_to_vm(&lease.state.vm));
        assert_eq!(cohort.roles().len(), 4);
        for role in cohort.roles() {
            assert!(cohort.select_role(role).is_some());
        }
        assert_eq!(lease.fragment_lifecycle_snapshot_for_test(), before);
    }

    #[test]
    fn activated_numeric_and_callable_projections_match_resident_scalar_contract() {
        let (_runtime, _owner, lease) = term_domain();
        let float = EtfTerm::Float(erly_etf::EtfFloat::try_from(-0.0).unwrap());
        let rounded_big = EtfTerm::BigInt(EtfBigInt {
            sign: EtfSign::Positive,
            digits: {
                let mut digits = vec![0; 15];
                digits[0] = 1;
                digits[7] = 0x80;
                digits[14] = 0x10;
                digits
            },
        });
        let overflow_big = EtfTerm::BigInt(EtfBigInt {
            sign: EtfSign::Positive,
            digits: {
                let mut digits = vec![0; 129];
                digits[128] = 1;
                digits
            },
        });
        let local_fun = ModuleLiteralLocalFun::new(
            Atom::known("projection_fun_module"),
            Atom::known("projection_fun_function"),
            7,
            11,
            13,
            17,
            19,
            None,
        );
        let external_fun = EtfTerm::Export(erly_etf::Export {
            module: Atom::known("projection_export_module"),
            function: Atom::known("projection_export_function"),
            arity: 9,
        });
        let inputs = [
            ModuleLiteralInput::etf(&float),
            ModuleLiteralInput::etf(&rounded_big),
            ModuleLiteralInput::etf(&overflow_big),
            ModuleLiteralInput::local_fun(&local_fun),
            ModuleLiteralInput::etf(&external_fun),
        ];
        let cohort = lease
            .activate_module_literal_image(&inputs, activation_identity(), resolve_atom)
            .unwrap();

        cohort
            .select_role(&cohort.roles()[0])
            .unwrap()
            .with_term_ref(|term| {
                assert_eq!(
                    term.exact_f64().unwrap().map(f64::to_bits),
                    Some((-0.0_f64).to_bits())
                );
                assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Value(-0.0));
            })
            .unwrap();
        cohort
            .select_role(&cohort.roles()[1])
            .unwrap()
            .with_term_ref(|term| {
                let LexicalFconvF64::Value(value) = term.fconv_f64().unwrap() else {
                    panic!("the activated canonical bignum must remain finite")
                };
                assert_eq!(value.to_bits(), 0x4730_0000_0000_0000);
                assert_eq!(
                    term.function_arity_argument().unwrap(),
                    LexicalFunctionArityArgument::NeverMatches
                );
            })
            .unwrap();
        cohort
            .select_role(&cohort.roles()[2])
            .unwrap()
            .with_term_ref(|term| {
                assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Badarith);
            })
            .unwrap();
        cohort
            .select_role(&cohort.roles()[3])
            .unwrap()
            .with_term_ref(|term| {
                assert_eq!(term.callable_arity().unwrap(), Some(7));
                assert_eq!(term.exact_f64().unwrap(), None);
            })
            .unwrap();
        cohort
            .select_role(&cohort.roles()[4])
            .unwrap()
            .with_term_ref(|term| {
                assert_eq!(term.callable_arity().unwrap(), Some(9));
            })
            .unwrap();

        cohort
            .select_inline_small(3)
            .unwrap()
            .with_term_ref(|term| {
                assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Value(3.0));
                assert_eq!(
                    term.function_arity_argument().unwrap(),
                    LexicalFunctionArityArgument::Exact(3)
                );
            })
            .unwrap();
        cohort
            .select_inline_nil()
            .with_term_ref(|term| {
                assert_eq!(term.fconv_f64().unwrap(), LexicalFconvF64::Badarith);
                assert_eq!(term.callable_arity().unwrap(), None);
                assert_eq!(
                    term.function_arity_argument().unwrap(),
                    LexicalFunctionArityArgument::Invalid
                );
            })
            .unwrap();
    }

    #[test]
    fn activated_tagged_tuple_projection_checks_arity_and_canonical_tag() {
        let (_runtime, _owner, lease) = term_domain();
        let tag = Atom::known("selected_tagged_tuple");
        let other = Atom::known("selected_other_tag");
        let matching = EtfTerm::Tuple(vec![EtfTerm::Atom(tag.clone()), EtfTerm::SmallInteger(41)]);
        let tag_atom = EtfTerm::Atom(tag.clone());
        let inputs = [
            ModuleLiteralInput::etf(&matching),
            ModuleLiteralInput::etf(&tag_atom),
        ];
        let cohort = lease
            .activate_module_literal_image(&inputs, activation_identity(), resolve_atom)
            .unwrap();
        let tag = atom_registry::intern_atom(&tag);
        let other = atom_registry::intern_atom(&other);

        cohort
            .select_role(&cohort.roles()[0])
            .unwrap()
            .with_term_ref(|term| {
                assert!(term.is_tagged_tuple(2, &tag).unwrap());
                assert!(!term.is_tagged_tuple(1, &tag).unwrap());
                assert!(!term.is_tagged_tuple(2, &other).unwrap());
            })
            .unwrap();
        cohort
            .select_role(&cohort.roles()[1])
            .unwrap()
            .with_term_ref(|term| assert!(!term.is_tagged_tuple(2, &tag).unwrap()))
            .unwrap();
    }

    #[test]
    fn compound_image_publishes_one_shared_backing_and_retires_on_final_drop() {
        let (_runtime, _owner, lease) = term_domain();
        let tuple = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(29)]);
        let binary = EtfTerm::Binary((0_u8..65).collect());
        let inputs = [
            ModuleLiteralInput::etf(&tuple),
            ModuleLiteralInput::etf(&tuple),
            ModuleLiteralInput::etf(&binary),
        ];
        let before = lease.fragment_lifecycle_snapshot_for_test();
        let cohort = lease
            .activate_module_literal_image(&inputs, activation_identity(), resolve_atom)
            .unwrap();
        let live = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(live.live_registrations, before.live_registrations + 1);
        assert_eq!(
            live.live_manifest_retained_binary_bytes,
            before.live_manifest_retained_binary_bytes + 65
        );
        let retained =
            ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
                vec![cohort.select_role(&cohort.roles()[0]).unwrap()],
                &lease,
            )
            .unwrap();
        drop(cohort);
        assert_eq!(
            lease
                .fragment_lifecycle_snapshot_for_test()
                .live_registrations,
            before.live_registrations + 1
        );
        drop(retained);
        let retired = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(retired.live_registrations, before.live_registrations);
        assert_eq!(
            retired.live_manifest_retained_binary_bytes,
            before.live_manifest_retained_binary_bytes
        );
        assert_eq!(retired.retirements, before.retirements + 1);
    }

    #[test]
    fn duplicate_portable_map_key_rejects_before_shared_publication() {
        let (_runtime, _owner, lease) = term_domain();
        let key = EtfTerm::Atom(Atom::known("module_literal_duplicate_key"));
        let map = EtfTerm::Map(vec![
            (key.clone(), EtfTerm::SmallInteger(1)),
            (key, EtfTerm::SmallInteger(2)),
        ]);
        let inputs = [ModuleLiteralInput::etf(&map)];
        let before = lease.fragment_lifecycle_snapshot_for_test();
        assert!(matches!(
            lease.activate_module_literal_image(&inputs, activation_identity(), resolve_atom,),
            Err(ModuleLiteralActivationRejection::MapSemantics)
        ));
        let after = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(after.live_registrations, before.live_registrations);
        assert_eq!(after.retirements, before.retirements + 1);
        assert_eq!(
            after.live_manifest_requested_bytes,
            before.live_manifest_requested_bytes
        );
    }

    #[test]
    fn activation_freezes_flat_and_hamt_roles_at_the_store_threshold() {
        let (_runtime, _owner, lease) = term_domain();
        let flat = EtfTerm::Map(
            (0_u8..32)
                .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
                .collect(),
        );
        let hamt = EtfTerm::Map(
            (0_u8..33)
                .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
                .collect(),
        );
        let cohort = lease
            .activate_module_literal_image(
                &[
                    ModuleLiteralInput::etf(&flat),
                    ModuleLiteralInput::etf(&hamt),
                ],
                activation_identity(),
                resolve_atom,
            )
            .unwrap();
        assert_eq!(cohort.state.roots.len(), 2);
        assert!(matches!(
            cohort.state.roles[0].storage,
            ActivatedModuleLiteralRoleStorage::Fragment { root: 0 }
        ));
        assert!(matches!(
            cohort.state.roles[1].storage,
            ActivatedModuleLiteralRoleStorage::Hamt {
                root: 1,
                state_index: 0
            }
        ));
        assert_eq!(cohort.state.hamts.as_ref().unwrap().stores.len(), 1);
    }

    #[test]
    fn activated_shared_map_keys_cross_flat_hamt_boundary() {
        let (_runtime, _owner, lease) = term_domain();
        // OTP 29.0.5 erl_map.c: erts_map_from_ks_and_vs hashes compound
        // keys above MAP_SMALL_MAP_LIMIT and preserves the same map values.
        for size in [32_u8, 33, 40] {
            for map_keys in [true, false] {
                let literal = EtfTerm::Map(
                    (0..size)
                        .map(|index| {
                            let integer = EtfTerm::SmallInteger(index);
                            let key = if map_keys {
                                EtfTerm::Map(vec![(
                                    integer.clone(),
                                    EtfTerm::SmallInteger(index + 1),
                                )])
                            } else {
                                EtfTerm::Tuple(vec![integer.clone()])
                            };
                            (key, EtfTerm::Tuple(vec![integer]))
                        })
                        .collect(),
                );
                let inputs = [ModuleLiteralInput::etf(&literal)];
                let first = lease
                    .activate_module_literal_image(&inputs, activation_identity(), resolve_atom)
                    .unwrap_or_else(|error| panic!("size {size}, map keys {map_keys}: {error:?}"));
                let independent = lease
                    .activate_module_literal_image(&inputs, activation_identity(), resolve_atom)
                    .unwrap();
                let expected_stores = usize::from(size > 32);
                assert_eq!(
                    first
                        .state
                        .hamts
                        .as_ref()
                        .map_or(0, |hamts| hamts.stores.len()),
                    expected_stores
                );
                let first = first.select_role(&first.roles()[0]).unwrap();
                let independent = independent.select_role(&independent.roles()[0]).unwrap();
                first
                    .with_term_ref(|left| {
                        independent
                            .with_term_ref(|right| {
                                assert!(left.exact_equal(&right).unwrap());
                            })
                            .unwrap()
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn atom_identity_mismatch_rejects_without_fragment_work() {
        let (_runtime, _owner, lease) = term_domain();
        let wanted = Atom::known("module_literal_wanted_atom");
        let other = atom_registry::intern_atom(&Atom::known("module_literal_other_atom"));
        let value = EtfTerm::Tuple(vec![EtfTerm::Atom(wanted)]);
        let inputs = [ModuleLiteralInput::etf(&value)];
        let before = lease.fragment_lifecycle_snapshot_for_test();
        assert!(matches!(
            lease.activate_module_literal_image(&inputs, activation_identity(), |_atom| Ok::<
                _,
                Infallible,
            >(
                other.clone()
            ),),
            Err(ModuleLiteralActivationRejection::AtomIdentity)
        ));
        assert_eq!(lease.fragment_lifecycle_snapshot_for_test(), before);
    }

    #[test]
    fn activated_semantic_forest_reuses_nested_and_sibling_hamt_stores() {
        let (_runtime, _owner, lease) = term_domain();
        let large_map = |value_offset: u8| {
            EtfTerm::Map(
                (0_u8..33)
                    .map(|key| {
                        (
                            EtfTerm::SmallInteger(key),
                            EtfTerm::SmallInteger(key + value_offset),
                        )
                    })
                    .collect(),
            )
        };
        let nested = EtfTerm::Tuple(vec![large_map(1)]);
        let sibling = large_map(2);
        let cohort = lease
            .activate_module_literal_image(
                &[
                    ModuleLiteralInput::etf(&nested),
                    ModuleLiteralInput::etf(&sibling),
                ],
                activation_identity(),
                resolve_atom,
            )
            .unwrap();
        let hamts = cohort
            .state
            .hamts
            .as_ref()
            .expect("both large maps retain one activation HAMT cohort");

        assert_eq!(hamts.stores().len(), 2);
        for store in hamts.stores() {
            assert!(cohort.state.semantic.shares_store_for_test(store));
        }
    }

    #[test]
    fn ownerless_plan_reads_nested_hamt_from_fragment_after_dense_stores_retire() {
        // The sparse head and all-slot head take distinct OTP hash events.
        for pair_count in [33_u8, 64] {
            ownerless_plan_reads_nested_hamt_case(pair_count);
        }
    }

    fn ownerless_plan_reads_nested_hamt_case(pair_count: u8) {
        let (_runtime, _owner, lease) = term_domain();
        let large = |offset: u8| {
            EtfTerm::Map(
                (0_u8..pair_count)
                    .map(|key| {
                        (
                            EtfTerm::SmallInteger(key),
                            EtfTerm::SmallInteger(key + offset),
                        )
                    })
                    .collect(),
            )
        };
        let literals = [
            EtfTerm::Tuple(vec![large(1)]),
            EtfTerm::Tuple(vec![large(2)]),
        ];
        let cohort = lease
            .activate_module_literal_image(
                &literals
                    .iter()
                    .map(ModuleLiteralInput::etf)
                    .collect::<Vec<_>>(),
                activation_identity(),
                resolve_atom,
            )
            .unwrap();
        let roots = cohort
            .state
            .roles
            .iter()
            .map(|role| {
                let ActivatedModuleLiteralRoleStorage::Fragment { root } = role.storage else {
                    panic!("tuple root must retain the activated Fragment");
                };
                PersistentRoot::from_module_literal_fragment(cohort.state.roots[root].clone())
            })
            .collect::<Vec<_>>();
        assert!(!roots[0].same_storage(&roots[1]));
        let dense_left = cohort.state.semantic.root(0).unwrap();
        let dense_right = cohort.state.semantic.root(1).unwrap();
        let dense_left_hash = semantic_hash_with(&dense_left).unwrap().0;
        let dense_right_hash = semantic_hash_with(&dense_right).unwrap().0;
        let stores = cohort
            .state
            .hamts
            .as_ref()
            .unwrap()
            .stores()
            .iter()
            .map(Arc::downgrade)
            .collect::<Vec<_>>();

        let forest = PersistentSemanticForest::from_persistent_binding_roots(
            roots[0].clone(),
            roots[1].clone(),
        )
        .unwrap();
        {
            let raw = forest.root(0).unwrap();
            assert_eq!(semantic_hash_with(&raw).unwrap().0, dense_left_hash);
            assert!(exact_semantic_equal(&dense_left, &raw).unwrap().0);
            assert_eq!(
                exact_semantic_compare_for_test(&dense_left, &raw)
                    .unwrap()
                    .0,
                core::cmp::Ordering::Equal
            );
        }
        drop(cohort);
        assert!(stores.into_iter().all(|store| store.upgrade().is_none()));
        let left = forest.root(0).unwrap();
        let right = forest.root(1).unwrap();
        assert_eq!(semantic_hash_with(&left).unwrap().0, dense_left_hash);
        assert_eq!(semantic_hash_with(&right).unwrap().0, dense_right_hash);
        assert!(!exact_semantic_equal(&left, &right).unwrap().0);
        assert_eq!(
            exact_semantic_compare_for_test(&left, &right).unwrap().0,
            core::cmp::Ordering::Less
        );
        for (source, offset) in [(&left, 1_usize), (&right, 2_usize)] {
            let SemanticValue::Object(tuple) = source.root_value().unwrap() else {
                panic!("nested literal root must remain a tuple");
            };
            let SemanticValue::Object(map) = source.object_field_value(tuple, 0).unwrap() else {
                panic!("tuple child must remain a semantic map");
            };
            let tag = source.resident_map_hash_node(map).unwrap().unwrap().tag();
            assert_eq!(
                tag,
                if pair_count == 64 {
                    crate::otp_hamt::OtpHamtHashNodeTag::HeadArray16 {
                        size: usize::from(pair_count),
                    }
                } else {
                    crate::otp_hamt::OtpHamtHashNodeTag::HeadBitmap {
                        size: usize::from(pair_count),
                    }
                }
            );
            assert!(matches!(
                source.object_header(map).unwrap(),
                SemanticObjectHeader::Map {
                    pair_count: observed,
                    field_count
                } if observed == usize::from(pair_count)
                    && field_count == usize::from(pair_count) * 2
            ));
            for pair in 0..usize::from(pair_count) {
                assert!(matches!(
                    source.object_field_value(map, pair).unwrap(),
                    SemanticValue::Scalar(SemanticScalar::Small(value))
                        if usize::try_from(value.value()).unwrap() == pair
                ));
                assert!(matches!(
                    source
                        .object_field_value(map, usize::from(pair_count) + pair)
                        .unwrap(),
                    SemanticValue::Scalar(SemanticScalar::Small(value))
                        if usize::try_from(value.value()).unwrap() == pair + offset
                ));
            }
        }
    }

    #[test]
    fn ownerless_plan_keeps_flat_loader_and_hamt_exact_orders_after_store_retirement() {
        let (_runtime, _owner, lease) = term_domain();
        let z_atom = Atom::from_utf8(b"zz_ownerless_nested_order_atom").expect("valid test atom");
        let a_atom = Atom::from_utf8(b"aa_ownerless_nested_order_atom").expect("valid test atom");
        let z_index = atom_registry::intern_atom(&z_atom);
        let a_index = atom_registry::intern_atom(&a_atom);
        assert!(z_index.index() < a_index.index());
        assert!(z_atom.as_str() > a_atom.as_str());

        let flat = EtfTerm::Map(vec![
            (EtfTerm::Atom(a_atom.clone()), EtfTerm::SmallInteger(1)),
            (EtfTerm::Atom(z_atom.clone()), EtfTerm::SmallInteger(9)),
        ]);
        let mut hamt_atoms = vec![z_atom.clone(), a_atom.clone()];
        for ordinal in 0_u8..31 {
            let atom =
                Atom::from_utf8(format!("mm_ownerless_nested_order_atom_{ordinal:02}").as_bytes())
                    .expect("valid test atom");
            atom_registry::intern_atom(&atom);
            hamt_atoms.push(atom);
        }
        let mut expected_hamt = hamt_atoms
            .iter()
            .enumerate()
            .map(|(ordinal, atom)| (atom.as_str().to_owned(), u8::try_from(ordinal + 1).unwrap()))
            .collect::<Vec<_>>();
        expected_hamt.sort_by(|left, right| left.0.cmp(&right.0));
        let hamt = EtfTerm::Map(
            hamt_atoms
                .into_iter()
                .enumerate()
                .map(|(ordinal, atom)| {
                    (
                        EtfTerm::Tuple(vec![EtfTerm::Atom(atom)]),
                        EtfTerm::SmallInteger(u8::try_from(ordinal + 1).unwrap()),
                    )
                })
                .collect(),
        );
        let literals = [EtfTerm::Tuple(vec![flat, hamt])];
        let inputs = literals
            .iter()
            .map(ModuleLiteralInput::etf)
            .collect::<Vec<_>>();
        let cohort = lease
            .activate_module_literal_image(&inputs, activation_identity(), resolve_atom)
            .unwrap();
        let root = cohort
            .state
            .roles
            .first()
            .map(|role| {
                let ActivatedModuleLiteralRoleStorage::Fragment { root } = role.storage else {
                    panic!("tuple root must retain the activated Fragment");
                };
                PersistentRoot::from_module_literal_fragment(cohort.state.roots[root].clone())
            })
            .unwrap();
        let stores = cohort
            .state
            .hamts
            .as_ref()
            .unwrap()
            .stores()
            .iter()
            .map(Arc::downgrade)
            .collect::<Vec<_>>();
        let forest =
            PersistentSemanticForest::from_persistent_binding_roots(root.clone(), root).unwrap();
        drop(cohort);
        assert!(stores.into_iter().all(|store| store.upgrade().is_none()));
        let source = forest.root(0).unwrap();
        {
            let SemanticValue::Object(tuple) = source.root_value().unwrap() else {
                panic!("nested literal root must remain a tuple");
            };
            let SemanticValue::Object(flat) = source.object_field_value(tuple, 0).unwrap() else {
                panic!("first tuple child must remain a Flat map");
            };
            assert!(matches!(
                source.object_header(flat).unwrap(),
                SemanticObjectHeader::Map {
                    pair_count: 2,
                    field_count: 4
                }
            ));
            assert!(matches!(
                source.object_field_value(flat, 0).unwrap(),
                SemanticValue::Scalar(SemanticScalar::Atom(name)) if name == a_atom.as_str()
            ));
            assert!(matches!(
                source.object_field_value(flat, 2).unwrap(),
                SemanticValue::Scalar(SemanticScalar::Small(value)) if value.value() == 1
            ));
            assert!(matches!(
                source.object_loader_field_value(flat, 0).unwrap(),
                SemanticValue::Scalar(SemanticScalar::Atom(name)) if name == z_atom.as_str()
            ));
            assert!(matches!(
                source.object_loader_field_value(flat, 2).unwrap(),
                SemanticValue::Scalar(SemanticScalar::Small(value)) if value.value() == 9
            ));

            let SemanticValue::Object(hamt) = source.object_field_value(tuple, 1).unwrap() else {
                panic!("second tuple child must remain a HAMT map");
            };
            assert!(matches!(
                source.object_header(hamt).unwrap(),
                SemanticObjectHeader::Map {
                    pair_count: 33,
                    field_count: 66
                }
            ));
            for (pair, (expected_atom, expected_value)) in expected_hamt.iter().enumerate() {
                let SemanticValue::Object(key) = source.object_field_value(hamt, pair).unwrap()
                else {
                    panic!("HAMT key must remain a tuple");
                };
                assert!(matches!(
                    source.object_header(key).unwrap(),
                    SemanticObjectHeader::Tuple { arity: 1 }
                ));
                assert!(matches!(
                    source.object_field_value(key, 0).unwrap(),
                    SemanticValue::Scalar(SemanticScalar::Atom(name))
                        if name.as_str() == expected_atom
                ));
                assert!(matches!(
                    source.object_field_value(hamt, 33 + pair).unwrap(),
                    SemanticValue::Scalar(SemanticScalar::Small(value))
                        if value.value() == i64::from(*expected_value)
                ));
            }
        }
    }

    #[test]
    fn dense_activated_value_import_keeps_nested_hamt_store_backed() {
        let (_runtime, _owner, lease) = term_domain();
        let large = EtfTerm::Map(
            (0_u8..33)
                .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
                .collect(),
        );
        let outer = EtfTerm::Map(vec![(EtfTerm::SmallInteger(0), large)]);
        let cohort = lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&outer)],
                activation_identity(),
                resolve_atom,
            )
            .unwrap();
        let SemanticValue::Object(map) = cohort.state.semantic.root_value_at(0).unwrap() else {
            panic!("outer literal must remain a semantic map");
        };
        assert!(matches!(
            cohort
                .state
                .semantic
                .map_value_import_at(0, map, 0)
                .unwrap(),
            PersistentMapPairRoot::NestedMap(_)
        ));
    }
}
