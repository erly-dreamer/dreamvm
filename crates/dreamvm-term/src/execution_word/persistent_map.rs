//! Closed persistent-root ownership for the detached HAMT design.
//!
//! A compound Fragment root is created by consuming one complete
//! [`SharedFragmentRootGroup`] and selecting one semantic root. The resulting
//! value retains one canonical shared owner plus that root's opaque identity.
//! The backing itself still owns the complete [`super::RootGroup`], so the
//! unselected per-root capabilities are released during publication instead
//! of becoming redundant `Arc` edges. A second private arm carries one opaque
//! same-VM nested persistent Store edge created only by that Store's consuming
//! constructor.
//!
//! One backing is one unpartitioned retirement cohort. Internal DAG aliases
//! and multiple exported roots may share it as one declared semantic lifetime
//! unit. The private `PersistentMapStore` rejects reuse of that backing across
//! independently replaceable keys, values, or entries until a partitioned
//! backing and manifest authority exists. This root module has no HAMT nodes,
//! semantic algorithm, routing seed, cursor, process word, mailbox, or public
//! constructor. A Fragment root may contain structurally sealed flat maps; map
//! semantics remain solely in the sibling Store module.
//!
//! Persistent-term values additionally retain their actual Fragment behind a
//! table-specific source owner. Immutable versions share that binding. Ordinary
//! map admission still checks both source and physical backing exclusivity.

#[cfg(test)]
use std::cell::Cell;
use std::fmt;
use std::sync::Arc;

use erly_symbols::Atom;

use super::fragment_lifecycle::{
    FragmentBinaryLeaseObservation, FragmentBuildRejection, JoinedFragmentBinaryProjection,
    JoinedFragmentBinarySemanticView, JoinedFragmentExternalIdentitySemantic,
    JoinedFragmentLocalMagicIdentity, JoinedFragmentLocalMagicIdentityRejection,
    JoinedFragmentMagicProjection, JoinedFragmentResourceIdentity, ResidentLiteralArea,
    RootResolutionRejection,
};
use super::persistent_map_store::{PersistentMapStore, PersistentNestedStoreEdge};
use super::structural_fragment::{FragmentBackingV1, ResolvedFragmentRoot};
use super::{SMALL_MAX, SMALL_MIN, SharedFragmentRoot, SharedFragmentRootGroup};
use crate::VmIdentityDomain;

/// Rejection from constructing a portable immediate root.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortableImmediateRejection {
    /// The integer requires a boxed bignum representation.
    BoxedIntegerRequired {
        /// Rejected integer.
        value: i64,
    },
}

impl fmt::Display for PortableImmediateRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BoxedIntegerRequired { value } => {
                write!(
                    formatter,
                    "integer {value} does not fit the canonical i60 immediate"
                )
            }
        }
    }
}

impl std::error::Error for PortableImmediateRejection {}

#[derive(Clone, PartialEq, Eq)]
enum PortableImmediateRepr {
    Small(i64),
    Atom(Atom),
    EmptyTuple,
    Nil,
}

/// Closed process-independent immediate admitted by a persistent map root.
///
/// Small integers are limited to the canonical signed 60-bit execution-word
/// range. Atoms retain their canonical `erly-symbols` identity rather than a
/// VM-local packed registry index. Empty tuples and nil are canonical leaves. Boxed terms,
/// nonempty compounds, and the interpreter non-value have no constructor.
#[doc(hidden)]
#[derive(Clone, PartialEq, Eq)]
pub struct PortableImmediate {
    repr: PortableImmediateRepr,
}

impl PortableImmediate {
    /// Construct one canonical small-integer root.
    ///
    /// # Errors
    ///
    /// Rejects an integer outside the signed i60 execution-word range.
    pub fn small(value: i64) -> Result<Self, PortableImmediateRejection> {
        if !(SMALL_MIN..=SMALL_MAX).contains(&value) {
            return Err(PortableImmediateRejection::BoxedIntegerRequired { value });
        }
        Ok(Self {
            repr: PortableImmediateRepr::Small(value),
        })
    }

    /// Retain one canonical atom identity without a VM-local packed index.
    #[must_use]
    pub fn atom(atom: Atom) -> Self {
        Self {
            repr: PortableImmediateRepr::Atom(atom),
        }
    }

    /// Construct the canonical zero-word empty tuple.
    #[must_use]
    pub const fn empty_tuple() -> Self {
        Self {
            repr: PortableImmediateRepr::EmptyTuple,
        }
    }

    /// Whether this is the canonical empty tuple.
    #[must_use]
    pub const fn is_empty_tuple(&self) -> bool {
        matches!(self.repr, PortableImmediateRepr::EmptyTuple)
    }

    /// Construct the canonical nil root.
    #[must_use]
    pub const fn nil() -> Self {
        Self {
            repr: PortableImmediateRepr::Nil,
        }
    }

    /// Return the small integer when this is the small arm.
    #[must_use]
    pub const fn as_small(&self) -> Option<i64> {
        match self.repr {
            PortableImmediateRepr::Small(value) => Some(value),
            PortableImmediateRepr::Atom(_)
            | PortableImmediateRepr::Nil
            | PortableImmediateRepr::EmptyTuple => None,
        }
    }

    /// Return the canonical atom when this is the atom arm.
    #[must_use]
    pub const fn as_atom(&self) -> Option<&Atom> {
        match &self.repr {
            PortableImmediateRepr::Atom(atom) => Some(atom),
            PortableImmediateRepr::Small(_)
            | PortableImmediateRepr::Nil
            | PortableImmediateRepr::EmptyTuple => None,
        }
    }

    /// Whether this is the canonical nil arm.
    #[must_use]
    pub const fn is_nil(&self) -> bool {
        matches!(self.repr, PortableImmediateRepr::Nil)
    }
}

impl fmt::Debug for PortableImmediate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            PortableImmediateRepr::Small(value) => formatter
                .debug_tuple("PortableImmediate::Small")
                .field(value)
                .finish(),
            PortableImmediateRepr::Atom(atom) => formatter
                .debug_tuple("PortableImmediate::Atom")
                .field(atom)
                .finish(),
            PortableImmediateRepr::EmptyTuple => {
                formatter.write_str("PortableImmediate::EmptyTuple")
            }
            PortableImmediateRepr::Nil => formatter.write_str("PortableImmediate::Nil"),
        }
    }
}

/// Transactional rejection from publishing one Fragment retirement cohort.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistentRootPublicationRejection {
    /// The closed complete-group type unexpectedly contained no roots.
    EmptyRootGroup,
    /// The selected semantic root was outside the complete group.
    UnknownSemanticRoot {
        /// Requested zero-based root index.
        selected: usize,
        /// Number of roots in the complete group.
        root_count: usize,
    },
    /// A root no longer resolved through the exact owner that published it.
    InvalidRoot {
        /// Zero-based root index rejected during validation.
        index: usize,
    },
    /// The complete group contained a root from a different backing.
    MixedBacking {
        /// Zero-based root index whose owner differed.
        index: usize,
    },
    /// Deterministic evidence failure after a validation progress boundary.
    #[cfg(test)]
    FaultInjected {
        /// Number of roots validated before the injected failure.
        validated: usize,
    },
}

impl fmt::Display for PersistentRootPublicationRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRootGroup => formatter.write_str("persistent root group is empty"),
            Self::UnknownSemanticRoot {
                selected,
                root_count,
            } => write!(
                formatter,
                "persistent semantic root {selected} is outside the {root_count}-root cohort"
            ),
            Self::InvalidRoot { index } => {
                write!(formatter, "persistent cohort root {index} is invalid")
            }
            Self::MixedBacking { index } => write!(
                formatter,
                "persistent cohort root {index} belongs to a different Fragment backing"
            ),
            #[cfg(test)]
            Self::FaultInjected { validated } => write!(
                formatter,
                "persistent cohort publication fault after {validated} validated roots"
            ),
        }
    }
}

impl std::error::Error for PersistentRootPublicationRejection {}

#[cfg(test)]
std::thread_local! {
    static PUBLICATION_FAULT_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(test)]
fn arm_publication_fault_after(validated: usize) {
    PUBLICATION_FAULT_AFTER.with(|armed| {
        assert!(
            armed.replace(Some(validated)).is_none(),
            "persistent-root publication fault already armed"
        );
    });
}

#[cfg(test)]
fn inject_publication_fault(validated: usize) -> bool {
    PUBLICATION_FAULT_AFTER.with(|armed| {
        if armed.get() == Some(validated) {
            armed.set(None);
            true
        } else {
            false
        }
    })
}

enum PersistentRootRepr {
    Inline(PortableImmediate),
    Fragment(SharedFragmentRoot),
    PersistentTermValue(Arc<PersistentTermValueSource>),
    NestedMap(PersistentNestedStoreEdge),
}

// A table value retains its actual Fragment once across immutable versions.
// This is the per-value binding owner, not a Store or table-version identity.
pub(super) struct PersistentTermValueSource {
    pub(super) root: SharedFragmentRoot,
    pub(super) publication: Arc<PersistentTermValuePublication>,
    // Eligible bindings own one complete original pair. The value root is
    // above; Drop custody keeps an independently backed key alive until the
    // last Source holder retires, even after the table Entry disappears.
    _retained_key: Option<PersistentRoot>,
}

// The source and installed origins share this one publication authority.
// Keeping the cell alive retains no term, resource, or user destructor.
pub(super) struct PersistentTermValuePublication {
    retired: std::sync::atomic::AtomicBool,
    literal_area_words: Option<core::num::NonZeroUsize>,
    area: Option<ResidentLiteralArea>,
}

impl PersistentTermValuePublication {
    pub(super) fn is_published(&self) -> bool {
        !self.retired.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(super) fn literal_area_words(&self) -> Option<usize> {
        self.literal_area_words.map(core::num::NonZeroUsize::get)
    }

    pub(super) fn literal_area_for_admission(&self) -> Option<&ResidentLiteralArea> {
        self.literal_area_words?;
        self.area.as_ref()
    }

    pub(super) fn literal_area(&self) -> Option<&ResidentLiteralArea> {
        self.area.as_ref()
    }

    pub(super) fn retire(&self) {
        if let Some(area) = &self.area {
            area.close_admission();
        }
        let was_retired = self.retired.swap(true, std::sync::atomic::Ordering::AcqRel);
        assert!(!was_retired, "a persistent value binding retires once");
    }
}

impl PersistentTermValueSource {
    pub(super) fn is_published(&self) -> bool {
        self.publication.is_published()
    }

    pub(super) fn literal_area(&self) -> Option<&ResidentLiteralArea> {
        self.publication.literal_area()
    }

    pub(super) fn retire(&self) {
        self.publication.retire();
    }
}

/// One purpose-qualified root clone for a resident map-pair build.
///
/// This enum never leaves the execution-word kernel. It prevents the
/// destination transaction from gaining a general [`PersistentRoot`]
/// projection while still carrying the exact owner edge needed to prepare one
/// key or value.
pub(super) enum PersistentMapPairRoot {
    Inline(PortableImmediate),
    Fragment(SharedFragmentRoot),
    NestedMap(PersistentNestedStoreEdge),
}

/// One move-only, operation-scoped Fragment semantic edge.
///
/// Only [`PersistentRoot::clone_fragment_for_semantic_operation`] can mint
/// this restricted owner. It exposes immutable semantic projections to the
/// Store sibling, never the raw root, manifest, or a clone/retire/materialize
/// capability.
pub(super) struct PersistentFragmentSemanticEdge {
    owner: SharedFragmentRoot,
}

impl PersistentFragmentSemanticEdge {
    fn new(owner: SharedFragmentRoot) -> Self {
        Self { owner }
    }

    pub(super) fn identity(&self) -> super::UniqueFragmentIdentity {
        self.owner.fragment_identity()
    }

    pub(super) fn literal_copy_origin_step_borrowed(
        &self,
        resolved: ResolvedFragmentRoot,
        index: usize,
    ) -> Option<
        Option<(
            &super::fragment_lifecycle::ImmutableLiteralSourceOrigin,
            ResolvedFragmentRoot,
        )>,
    > {
        self.owner
            .literal_copy_origin_step_borrowed(resolved, index)
    }

    pub(super) fn literal_copy_origin_step(
        &self,
        resolved: ResolvedFragmentRoot,
        index: usize,
    ) -> Option<
        Option<(
            super::fragment_lifecycle::ImmutableLiteralSourceOrigin,
            ResolvedFragmentRoot,
        )>,
    > {
        self.owner.literal_copy_origin_step(resolved, index)
    }

    pub(super) fn is_literal_copy_root(&self, resolved: ResolvedFragmentRoot) -> bool {
        self.owner.is_literal_copy_root(resolved)
    }

    pub(super) fn literal_copy_root_step(
        &self,
        resolved: ResolvedFragmentRoot,
        index: usize,
    ) -> Option<bool> {
        self.owner.literal_copy_root_step(resolved, index)
    }

    pub(super) fn semantic_backing(&self) -> Result<&FragmentBackingV1, RootResolutionRejection> {
        self.owner.projection().map(|(backing, _)| backing)
    }

    /// Retain one exact compound child selected by the immutable semantic
    /// forest.
    ///
    /// This remains a purpose-local owner clone. The caller cannot recover a
    /// root identity or backing capability and may only feed the result into
    /// the selected map-value import transaction.
    pub(super) fn select_semantic_child(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<SharedFragmentRoot, RootResolutionRejection> {
        self.owner.select_internal_root(resolved)
    }

    pub(super) fn module_literal_map_lineage(
        &self,
    ) -> Result<
        Option<&super::persistent_map_store::ModuleLiteralMapLineage>,
        RootResolutionRejection,
    > {
        self.owner.projection()?;
        Ok(self.owner.module_literal_map_lineage())
    }

    pub(super) fn joined_resource_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceIdentity<'_>, FragmentBuildRejection> {
        self.owner.joined_resource_identity(resolved)
    }

    pub(super) fn joined_binary_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinaryProjection<'_>, FragmentBuildRejection> {
        self.owner.joined_binary_projection(resolved)
    }

    pub(super) fn joined_binary_semantic_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, FragmentBuildRejection> {
        self.owner.joined_binary_semantic_view(resolved)
    }

    /// Borrow the actual manifest owner for final literal-shell copying.
    pub(super) fn joined_magic_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentMagicProjection<'_>, FragmentBuildRejection> {
        self.owner.joined_magic_projection(resolved)
    }

    pub(super) fn joined_local_magic_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentLocalMagicIdentity, JoinedFragmentLocalMagicIdentityRejection> {
        self.owner.joined_local_magic_identity(resolved)
    }

    pub(super) fn clone_external_identity_for_detach(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<super::fragment_lifecycle::B5ExternalIdentityHandoff>, FragmentBuildRejection>
    {
        self.owner.clone_external_identity_for_portable(resolved)
    }

    pub(super) fn joined_external_identity_semantic(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, FragmentBuildRejection> {
        self.owner.joined_external_identity_semantic(resolved)
    }

    pub(super) fn has_joined_persistent_map_for_semantic_operation(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<bool, FragmentBuildRejection> {
        self.owner.has_persistent_map(resolved)
    }

    pub(super) fn clone_joined_persistent_map_for_semantic_operation(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<Arc<PersistentMapStore>>, FragmentBuildRejection> {
        self.owner.clone_persistent_map_for_portable(resolved)
    }
}

impl Clone for PersistentRootRepr {
    fn clone(&self) -> Self {
        match self {
            Self::Inline(immediate) => Self::Inline(immediate.clone()),
            Self::Fragment(root) => Self::Fragment(root.clone()),
            Self::PersistentTermValue(source) => Self::PersistentTermValue(Arc::clone(source)),
            Self::NestedMap(edge) => Self::NestedMap(edge.clone_for_root()),
        }
    }
}

pub(super) enum PersistentRootProjection<'root> {
    Inline(&'root PortableImmediate),
    Fragment {
        backing: &'root FragmentBackingV1,
        resolved: ResolvedFragmentRoot,
    },
    NestedMap,
}

/// One closed independently retainable root for the private persistent map.
///
/// A Fragment arm can be created only by consuming one complete shared root
/// group. Construction validates every capability against one exact backing,
/// selects one semantic root, and releases the redundant per-root `Arc`
/// capabilities before returning. The backing retains its complete root group
/// and immutable graph. The private nested-map arm consumes one same-VM Store
/// and exposes only opaque identity and VM predicates to this sibling module.
/// Clones share the selected retirement cohort or nested Store across private
/// persistent HAMT versions.
///
/// This type intentionally implements neither `Eq` nor `Hash`. Root or backing
/// identity cannot decide BEAM map-key semantics; the private representation-
/// neutral semantic kernel supplies exact equality and routing hashes.
#[doc(hidden)]
#[derive(Clone)]
#[must_use = "a persistent root retains its immediate, Fragment, or nested Store owner"]
pub struct PersistentRoot {
    repr: PersistentRootRepr,
}

const _: () = {
    assert!(core::mem::size_of::<PortableImmediate>() == 24);
    assert!(core::mem::align_of::<PortableImmediate>() == 8);
    assert!(core::mem::size_of::<SharedFragmentRoot>() == 32);
    assert!(core::mem::align_of::<SharedFragmentRoot>() == 8);
    assert!(core::mem::size_of::<PersistentRoot>() == 40);
    assert!(core::mem::align_of::<PersistentRoot>() == 8);
};

impl PersistentRoot {
    pub(super) fn from_persistent_term_value(
        root: SharedFragmentRoot,
        literal_area_words: Option<core::num::NonZeroUsize>,
        key: PersistentRoot,
        area: Option<ResidentLiteralArea>,
    ) -> Self {
        Self {
            repr: PersistentRootRepr::PersistentTermValue(Arc::new(PersistentTermValueSource {
                root,
                _retained_key: literal_area_words.map(|_| key),
                publication: Arc::new(PersistentTermValuePublication {
                    retired: std::sync::atomic::AtomicBool::new(false),
                    literal_area_words,
                    area,
                }),
            })),
        }
    }

    pub(super) fn persistent_term_source(&self) -> Option<&Arc<PersistentTermValueSource>> {
        match &self.repr {
            PersistentRootRepr::PersistentTermValue(source) => Some(source),
            _ => None,
        }
    }

    pub(super) fn from_persistent_term_source(source: Arc<PersistentTermValueSource>) -> Self {
        Self {
            repr: PersistentRootRepr::PersistentTermValue(source),
        }
    }

    pub(super) fn into_persistent_term_owned(self) -> Result<super::OwnedTerm, Self> {
        use super::fragment_lifecycle::OwnedTermStorage;
        let storage = match self.repr {
            PersistentRootRepr::Inline(value) => OwnedTermStorage::Inline(value),
            PersistentRootRepr::Fragment(root) => OwnedTermStorage::FragmentRoot(root),
            PersistentRootRepr::PersistentTermValue(source) => {
                OwnedTermStorage::PersistentTermValue(source)
            }
            PersistentRootRepr::NestedMap(edge) => OwnedTermStorage::PersistentMap(edge),
        };
        Ok(super::OwnedTerm { storage })
    }

    pub(in crate::execution_word) fn fragment_root(&self) -> Option<&SharedFragmentRoot> {
        match &self.repr {
            PersistentRootRepr::Fragment(root) => Some(root),
            PersistentRootRepr::PersistentTermValue(source) => Some(&source.root),
            PersistentRootRepr::Inline(_) | PersistentRootRepr::NestedMap(_) => None,
        }
    }

    /// Wrap one already-closed portable immediate.
    pub const fn inline(immediate: PortableImmediate) -> Self {
        Self {
            repr: PersistentRootRepr::Inline(immediate),
        }
    }

    /// Consume one lineage-qualified module-literal Fragment root.
    ///
    /// The module-literal importer is the sole producer of this private
    /// single-root capability. It has already checked the exact backing and
    /// declared internal locus, so this constructor does not weaken the
    /// complete public root-group publication law below.
    pub(super) fn from_module_literal_fragment(root: SharedFragmentRoot) -> Self {
        Self {
            repr: PersistentRootRepr::Fragment(root),
        }
    }

    /// Clone one already-published detached root for a read-only semantic
    /// workspace. The `OwnedTerm` remains the caller's exact source authority;
    /// this private wrapper only lends the Store's map-aware source machinery
    /// to a bounded comparison cursor.
    pub(super) fn from_owned_semantic_fragment(root: SharedFragmentRoot) -> Self {
        Self {
            repr: PersistentRootRepr::Fragment(root),
        }
    }

    /// Consume a complete shared Fragment root group into one cohort root.
    ///
    /// All validation and the optional deterministic fault happen before the
    /// group is collapsed. On every failure, the complete input group is
    /// dropped and no `PersistentRoot` is published.
    ///
    /// # Errors
    ///
    /// Rejects an out-of-range selection, any root that no longer resolves
    /// through its exact owner, or a group containing mixed backing owners.
    pub fn from_fragment_group(
        group: SharedFragmentRootGroup,
        selected: usize,
    ) -> Result<Self, PersistentRootPublicationRejection> {
        let root_count = group.len();
        let Some(canonical) = group.get(0) else {
            return Err(PersistentRootPublicationRejection::EmptyRootGroup);
        };
        if selected >= root_count {
            return Err(PersistentRootPublicationRejection::UnknownSemanticRoot {
                selected,
                root_count,
            });
        }

        #[cfg(test)]
        if inject_publication_fault(0) {
            return Err(PersistentRootPublicationRejection::FaultInjected { validated: 0 });
        }

        for index in 0..root_count {
            let root = group
                .get(index)
                .ok_or(PersistentRootPublicationRejection::InvalidRoot { index })?;
            root.resolve()
                .map_err(|_| PersistentRootPublicationRejection::InvalidRoot { index })?;
            if !canonical.shares_backing_with(root) {
                return Err(PersistentRootPublicationRejection::MixedBacking { index });
            }
            #[cfg(test)]
            if inject_publication_fault(index + 1) {
                return Err(PersistentRootPublicationRejection::FaultInjected {
                    validated: index + 1,
                });
            }
        }

        let selected_root = group.into_selected_root(selected).ok_or(
            PersistentRootPublicationRejection::UnknownSemanticRoot {
                selected,
                root_count,
            },
        )?;
        Ok(Self {
            repr: PersistentRootRepr::Fragment(selected_root),
        })
    }

    pub(super) fn from_nested_store_edge(edge: PersistentNestedStoreEdge) -> Self {
        Self {
            repr: PersistentRootRepr::NestedMap(edge),
        }
    }

    /// Borrow the portable immediate arm.
    #[must_use]
    pub const fn as_inline(&self) -> Option<&PortableImmediate> {
        match &self.repr {
            PersistentRootRepr::Inline(immediate) => Some(immediate),
            PersistentRootRepr::Fragment(_)
            | PersistentRootRepr::PersistentTermValue(_)
            | PersistentRootRepr::NestedMap(_) => None,
        }
    }

    pub(super) fn shares_fragment_backing_with(&self, other: &Self) -> bool {
        match (self.fragment_root(), other.fragment_root()) {
            (Some(left), Some(right)) => left.shares_backing_with(right),
            _ => false,
        }
    }

    pub(super) fn same_storage(&self, other: &Self) -> bool {
        match (&self.repr, &other.repr) {
            (PersistentRootRepr::Inline(left), PersistentRootRepr::Inline(right)) => left == right,
            (PersistentRootRepr::Fragment(left), PersistentRootRepr::Fragment(right)) => {
                left.same_storage(right)
            }
            (
                PersistentRootRepr::PersistentTermValue(left),
                PersistentRootRepr::PersistentTermValue(right),
            ) => Arc::ptr_eq(left, right),
            (PersistentRootRepr::NestedMap(left), PersistentRootRepr::NestedMap(right)) => {
                left.same_store(right)
            }
            _ => false,
        }
    }

    pub(super) fn fragment_storage_identity(&self) -> Option<super::UniqueFragmentIdentity> {
        self.fragment_root()
            .map(SharedFragmentRoot::fragment_identity)
    }

    /// Mint one restricted operation-scoped semantic edge for the Fragment
    /// arm. The caller must reserve and deduplicate by backing identity before
    /// invoking this sole production clone seam.
    pub(super) fn clone_fragment_for_semantic_operation(
        &self,
    ) -> Option<PersistentFragmentSemanticEdge> {
        self.fragment_root()
            .map(|root| PersistentFragmentSemanticEdge::new(root.clone()))
    }

    pub(super) fn resolve_fragment(
        &self,
    ) -> Option<Result<ResolvedFragmentRoot, RootResolutionRejection>> {
        self.fragment_root().map(SharedFragmentRoot::resolve)
    }

    pub(super) fn project(&self) -> Result<PersistentRootProjection<'_>, RootResolutionRejection> {
        if let Some(root) = self.fragment_root() {
            let (backing, resolved) = root.projection()?;
            return Ok(PersistentRootProjection::Fragment { backing, resolved });
        }
        match &self.repr {
            PersistentRootRepr::Inline(immediate) => {
                Ok(PersistentRootProjection::Inline(immediate))
            }
            PersistentRootRepr::NestedMap(_) => Ok(PersistentRootProjection::NestedMap),
            PersistentRootRepr::Fragment(_) | PersistentRootRepr::PersistentTermValue(_) => {
                unreachable!("a Fragment source was projected above")
            }
        }
    }

    pub(super) const fn is_nested_map(&self) -> bool {
        matches!(&self.repr, PersistentRootRepr::NestedMap(_))
    }

    pub(super) fn borrow_joined_persistent_map_for_lexical(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<&PersistentMapStore>, FragmentBuildRejection> {
        self.fragment_root().map_or(Ok(None), |root| {
            root.borrow_persistent_map_for_lexical(resolved)
        })
    }

    pub(super) fn nested_store_edge(&self) -> Option<&PersistentNestedStoreEdge> {
        match &self.repr {
            PersistentRootRepr::NestedMap(edge) => Some(edge),
            PersistentRootRepr::Inline(_)
            | PersistentRootRepr::Fragment(_)
            | PersistentRootRepr::PersistentTermValue(_) => None,
        }
    }

    pub(super) fn clone_for_map_pair_import(&self) -> PersistentMapPairRoot {
        match &self.repr {
            PersistentRootRepr::Inline(immediate) => {
                PersistentMapPairRoot::Inline(immediate.clone())
            }
            PersistentRootRepr::Fragment(root) => PersistentMapPairRoot::Fragment(root.clone()),
            PersistentRootRepr::PersistentTermValue(source) => {
                let root = &source.root;
                PersistentMapPairRoot::Fragment(root.clone())
            }
            PersistentRootRepr::NestedMap(edge) => {
                PersistentMapPairRoot::NestedMap(edge.clone_for_root())
            }
        }
    }

    pub(super) fn into_map_pair_root(self) -> PersistentMapPairRoot {
        match self.repr {
            PersistentRootRepr::Inline(immediate) => PersistentMapPairRoot::Inline(immediate),
            PersistentRootRepr::Fragment(root) => PersistentMapPairRoot::Fragment(root),
            PersistentRootRepr::PersistentTermValue(source) => {
                let root = &source.root;
                PersistentMapPairRoot::Fragment(root.clone())
            }
            PersistentRootRepr::NestedMap(edge) => PersistentMapPairRoot::NestedMap(edge),
        }
    }

    pub(super) fn into_nested_store_edge(self) -> Result<PersistentNestedStoreEdge, Self> {
        match self.repr {
            PersistentRootRepr::NestedMap(edge) => Ok(edge),
            repr @ (PersistentRootRepr::Inline(_)
            | PersistentRootRepr::Fragment(_)
            | PersistentRootRepr::PersistentTermValue(_)) => Err(Self { repr }),
        }
    }

    /// Project one joined legacy resource identity through this root's owner.
    ///
    /// The caller supplies only a resolved locus previously projected from
    /// this root. No manifest or owner handle escapes this semantic borrow.
    pub(super) fn joined_resource_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Option<Result<JoinedFragmentResourceIdentity<'_>, FragmentBuildRejection>> {
        self.fragment_root()
            .map(|root| root.joined_resource_identity(resolved))
    }

    pub(super) fn joined_binary_semantic_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Option<Result<JoinedFragmentBinarySemanticView<'_>, FragmentBuildRejection>> {
        self.fragment_root()
            .map(|root| root.joined_binary_semantic_view(resolved))
    }

    pub(super) fn retained_binary_lease_observation(
        &self,
    ) -> Result<FragmentBinaryLeaseObservation, FragmentBuildRejection> {
        match &self.repr {
            PersistentRootRepr::Inline(_) => Ok(FragmentBinaryLeaseObservation::default()),
            PersistentRootRepr::Fragment(root) => root.retained_binary_lease_observation(),
            PersistentRootRepr::PersistentTermValue(source) => {
                let root = &source.root;
                root.retained_binary_lease_observation()
            }
            PersistentRootRepr::NestedMap(_) => Err(FragmentBuildRejection::ManifestMetadata),
        }
    }

    /// Project one joined local MagicRef through this root's exact owner.
    ///
    /// The result contains only a copied numeric reference shell. No reference,
    /// payload, manifest, domain, owner, or lease handle escapes.
    pub(super) fn joined_local_magic_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Option<Result<JoinedFragmentLocalMagicIdentity, JoinedFragmentLocalMagicIdentityRejection>>
    {
        self.fragment_root()
            .map(|root| root.joined_local_magic_identity(resolved))
    }

    pub(super) fn joined_external_identity_semantic(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Option<Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, FragmentBuildRejection>>
    {
        self.fragment_root()
            .map(|root| root.joined_external_identity_semantic(resolved))
    }

    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        match &self.repr {
            PersistentRootRepr::Inline(_) => true,
            PersistentRootRepr::Fragment(root) => root.belongs_to_vm(vm),
            PersistentRootRepr::PersistentTermValue(source) => {
                let root = &source.root;
                root.belongs_to_vm(vm)
            }
            PersistentRootRepr::NestedMap(edge) => edge.belongs_to_vm(vm),
        }
    }

    pub(super) fn has_exclusive_table_value_source(&self) -> bool {
        match &self.repr {
            PersistentRootRepr::PersistentTermValue(source) => Arc::strong_count(source) == 1,
            _ => true,
        }
    }

    pub(super) fn retained_persistent_value_source_requested_bytes(&self) -> usize {
        match &self.repr {
            PersistentRootRepr::PersistentTermValue(_) => {
                core::mem::size_of::<PersistentTermValueSource>()
                    + core::mem::size_of::<PersistentTermValuePublication>()
            }
            _ => 0,
        }
    }

    pub(super) fn has_exclusive_fragment_backing(&self) -> bool {
        self.has_exclusive_table_value_source()
            && self
                .fragment_root()
                .is_none_or(|root| root.backing_strong_count() == 1)
    }

    pub(super) fn fragment_backing_strong_count(&self) -> Option<usize> {
        self.fragment_root()
            .map(SharedFragmentRoot::backing_strong_count)
    }

    pub(super) fn retained_fragment_requested_bytes(&self) -> u64 {
        self.fragment_root()
            .map_or(0, SharedFragmentRoot::retained_requested_bytes)
    }

    pub(super) fn retained_fragment_requested_allocations(&self) -> u64 {
        self.fragment_root()
            .map_or(0, SharedFragmentRoot::retained_requested_allocations)
    }
}

impl fmt::Debug for PersistentRoot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            PersistentRootRepr::Inline(immediate) => formatter
                .debug_tuple("PersistentRoot::Inline")
                .field(immediate)
                .finish(),
            PersistentRootRepr::Fragment(root) => formatter
                .debug_struct("PersistentRoot::Fragment")
                .field("fragment_identity", &root.fragment_identity())
                .finish_non_exhaustive(),
            PersistentRootRepr::PersistentTermValue(source) => {
                let root = &source.root;
                formatter
                    .debug_struct("PersistentRoot::Fragment")
                    .field("fragment_identity", &root.fragment_identity())
                    .finish_non_exhaustive()
            }
            PersistentRootRepr::NestedMap(_) => formatter
                .debug_struct("PersistentRoot::NestedMap")
                .finish_non_exhaustive(),
        }
    }
}

pub(super) fn compare_persistent_root_immediate_key(
    root: &PersistentRoot,
    probe_word: super::ExecutionWord,
    mut match_inline_atom: impl FnMut(&Atom, u32) -> Result<bool, ()>,
) -> Result<Option<(bool, usize)>, ()> {
    use super::DecodedExecutionWord;
    let probe_decoded = probe_word.decode().map_err(|_| ())?;
    if !matches!(
        probe_decoded,
        DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::EmptyTuple
    ) {
        return Ok(None);
    }
    match root.project().map_err(|_| ())? {
        PersistentRootProjection::Inline(imm) => {
            let matched = if let Some(v) = imm.as_small() {
                matches!(probe_decoded, DecodedExecutionWord::Small(pv) if pv == v)
            } else if let Some(atom) = imm.as_atom() {
                match probe_decoded {
                    DecodedExecutionWord::Atom(pidx) => match_inline_atom(atom, pidx)?,
                    _ => false,
                }
            } else if imm.is_nil() {
                matches!(probe_decoded, DecodedExecutionWord::Nil)
            } else if imm.is_empty_tuple() {
                matches!(probe_decoded, DecodedExecutionWord::EmptyTuple)
            } else {
                return Ok(None);
            };
            Ok(Some((matched, 1)))
        }
        PersistentRootProjection::Fragment { .. } | PersistentRootProjection::NestedMap => {
            Ok(Some((false, 1)))
        }
    }
}

pub(super) fn compare_persistent_root_key_bounded(
    root: &PersistentRoot,
    probe_key: &crate::RegionSetTermRef<'_>,
    mut match_inline_atom: impl FnMut(&Atom, u32) -> Result<bool, ()>,
    max_work: usize,
) -> Result<Option<(bool, usize)>, ()> {
    use super::DecodedExecutionWord;
    use super::fragment_storage::{DecodedFragmentStorageWord, FragmentStorageWord};
    use super::structural_fragment::{
        FragmentBackingV1, FragmentBinaryProjection, FragmentObjectShape, ResolvedFragmentRoot,
    };

    fn compare_fragment_word(
        backing: &FragmentBackingV1,
        frag_word: FragmentStorageWord,
        probe: &crate::RegionSetTermRef<'_>,
        work: &mut usize,
        max_work: usize,
        depth: usize,
    ) -> Result<Option<bool>, ()> {
        if *work >= max_work || depth > 8 {
            return Ok(None);
        }
        *work += 1;
        let probe_decoded = probe.execution_word().decode().map_err(|_| ())?;
        match frag_word.decode().map_err(|_| ())? {
            DecodedFragmentStorageWord::Small(v) => Ok(Some(
                matches!(probe_decoded, DecodedExecutionWord::Small(pv) if pv == v),
            )),
            DecodedFragmentStorageWord::Atom(idx) => Ok(Some(
                matches!(probe_decoded, DecodedExecutionWord::Atom(pidx) if pidx == idx),
            )),
            DecodedFragmentStorageWord::Nil => {
                Ok(Some(matches!(probe_decoded, DecodedExecutionWord::Nil)))
            }
            DecodedFragmentStorageWord::EmptyTuple => Ok(Some(matches!(
                probe_decoded,
                DecodedExecutionWord::EmptyTuple
            ))),
            DecodedFragmentStorageWord::Local(reference) => {
                if matches!(
                    probe_decoded,
                    DecodedExecutionWord::Small(_)
                        | DecodedExecutionWord::Atom(_)
                        | DecodedExecutionWord::Nil
                        | DecodedExecutionWord::EmptyTuple
                ) {
                    return Ok(Some(false));
                }
                let resolved = backing.resolve_reference(reference).map_err(|_| ())?;
                compare_fragment_object(backing, resolved, probe, work, max_work, depth + 1)
            }
            DecodedFragmentStorageWord::Header(_) => Err(()),
        }
    }

    fn compare_fragment_object(
        backing: &FragmentBackingV1,
        resolved: ResolvedFragmentRoot,
        probe: &crate::RegionSetTermRef<'_>,
        work: &mut usize,
        max_work: usize,
        depth: usize,
    ) -> Result<Option<bool>, ()> {
        if *work >= max_work || depth > 8 {
            return Ok(None);
        }
        match resolved.shape() {
            FragmentObjectShape::Tuple => {
                let fields = backing.object_fields(resolved).map_err(|_| ())?;
                let Some(probe_arity) = probe.tuple_arity().map_err(|_| ())? else {
                    return Ok(Some(false));
                };
                if probe_arity != fields.len() {
                    return Ok(Some(false));
                }
                for (i, &field) in fields.iter().enumerate() {
                    let cmp = probe
                        .with_tuple_element(i, |child| {
                            compare_fragment_word(backing, field, &child, work, max_work, depth)
                        })
                        .map_err(|_| ())?
                        .ok_or(())??;
                    match cmp {
                        Some(true) => {}
                        Some(false) => return Ok(Some(false)),
                        None => return Ok(None),
                    }
                }
                Ok(Some(true))
            }
            FragmentObjectShape::Cons => {
                let fields = backing.object_fields(resolved).map_err(|_| ())?;
                let [head_f, tail_f] = *fields else {
                    return Err(());
                };
                let cmp = probe
                    .with_cons(|p_head, p_tail| {
                        let h =
                            compare_fragment_word(backing, head_f, &p_head, work, max_work, depth)?;
                        match h {
                            Some(true) => compare_fragment_word(
                                backing, tail_f, &p_tail, work, max_work, depth,
                            ),
                            other => Ok(other),
                        }
                    })
                    .map_err(|_| ())?;
                match cmp {
                    Some(res) => res,
                    None => Ok(Some(false)),
                }
            }
            FragmentObjectShape::Binary => {
                let FragmentBinaryProjection::Inline {
                    kind: _,
                    bit_len,
                    data,
                } = backing.binary_projection(resolved).map_err(|_| ())?
                else {
                    return Ok(None);
                };
                if !bit_len.is_multiple_of(8) || bit_len > 512 {
                    return Ok(None);
                }
                let byte_len = (bit_len / 8) as usize;
                let mut frag_bytes = [0_u8; 64];
                for (w, word) in data.iter().enumerate() {
                    let raw = word.scalar_payload_bits().to_be_bytes();
                    let off = w * 8;
                    if off >= byte_len {
                        break;
                    }
                    let n = (byte_len - off).min(8);
                    frag_bytes[off..off + n].copy_from_slice(&raw[..n]);
                }
                let matched = probe
                    .with_binary_bytes(|p_bytes| p_bytes == &frag_bytes[..byte_len])
                    .map_err(|_| ())?
                    .unwrap_or(false);
                Ok(Some(matched))
            }
            _ => Ok(None),
        }
    }

    if max_work == 0 {
        return Ok(None);
    }
    let probe_decoded = probe_key.execution_word().decode().map_err(|_| ())?;
    match root.project().map_err(|_| ())? {
        PersistentRootProjection::Inline(imm) => {
            let matched = if let Some(v) = imm.as_small() {
                matches!(probe_decoded, DecodedExecutionWord::Small(pv) if pv == v)
            } else if let Some(atom) = imm.as_atom() {
                match probe_decoded {
                    DecodedExecutionWord::Atom(pidx) => match_inline_atom(atom, pidx)?,
                    _ => false,
                }
            } else if imm.is_nil() {
                matches!(probe_decoded, DecodedExecutionWord::Nil)
            } else if imm.is_empty_tuple() {
                matches!(probe_decoded, DecodedExecutionWord::EmptyTuple)
            } else {
                return Ok(None);
            };
            Ok(Some((matched, 1)))
        }
        PersistentRootProjection::Fragment { backing, resolved } => {
            if matches!(
                probe_decoded,
                DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::Nil
                    | DecodedExecutionWord::EmptyTuple
            ) {
                return Ok(Some((false, 1)));
            }
            let mut work = 1_usize;
            let Some(matched) =
                compare_fragment_object(backing, resolved, probe_key, &mut work, max_work, 0)?
            else {
                return Ok(None);
            };
            Ok(Some((matched, work)))
        }
        PersistentRootProjection::NestedMap => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use core::mem::{align_of, needs_drop, size_of};
    use std::sync::{Arc, Weak};

    use proptest::prelude::*;

    use crate::VmIdentityDomain;
    use crate::external_manifest::{
        ExternalManifestDomain, ExternalManifestVmOwner, ManifestConservation,
    };

    use super::super::{
        FragmentBigIntSign, FragmentObjectShape, FragmentReferenceKind, FragmentRootLocation,
        FragmentRootShape, FragmentVmDomain, FragmentVmOwner, ObjectKind, SegmentId,
        StructuralFragmentSegment, WordCount, WordOffset, execution_word_proof,
    };
    use super::*;

    struct TestCohort {
        _manifest_owner: ExternalManifestVmOwner,
        manifest_domain: ExternalManifestDomain,
        _fragment_owner: FragmentVmOwner,
        fragment_domain: FragmentVmDomain,
        group: Option<SharedFragmentRootGroup>,
        backing_probe: Weak<()>,
    }

    impl TestCohort {
        fn group(&self) -> &SharedFragmentRootGroup {
            self.group.as_ref().expect("test cohort root group is live")
        }

        fn group_mut(&mut self) -> &mut SharedFragmentRootGroup {
            self.group.as_mut().expect("test cohort root group is live")
        }

        fn take_group(&mut self) -> SharedFragmentRootGroup {
            self.group.take().expect("test cohort root group is live")
        }
    }

    fn multi_root_cohort() -> TestCohort {
        let vm = VmIdentityDomain::new();
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner, fragment_domain) =
            FragmentVmOwner::new(vm, manifest_domain.clone()).unwrap();
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let tuple_offset = WordOffset::new(0).unwrap();
        let cons_offset = WordOffset::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
            proof.fragment_nil(),
            proof.fragment_nil(),
        ];
        let starts = vec![
            proof.fragment_object_start(tuple_offset, FragmentObjectShape::Tuple),
            proof.fragment_object_start(cons_offset, FragmentObjectShape::Cons),
        ];
        let segment: StructuralFragmentSegment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(3).unwrap(),
            words,
            starts,
        );
        let roots: Vec<FragmentRootLocation> = vec![
            proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, tuple_offset),
            proof.fragment_root_location(FragmentRootShape::Cons, segment_id, cons_offset),
        ];
        let mut candidate = proof.fragment_storage_seal_candidate(vec![segment], roots);
        let drop_probe = Arc::new(());
        let backing_probe = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _report) = candidate.seal().unwrap().into_parts();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let shared = fragment_domain
            .begin_local(storage, manifest)
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let group = shared.publish_roots().unwrap();
        drop(shared);
        TestCohort {
            _manifest_owner: manifest_owner,
            manifest_domain,
            _fragment_owner: fragment_owner,
            fragment_domain,
            group: Some(group),
            backing_probe,
        }
    }

    fn boxed_numeric_descendant_cohort() -> TestCohort {
        let vm = VmIdentityDomain::new();
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner, fragment_domain) =
            FragmentVmOwner::new(vm, manifest_domain.clone()).unwrap();
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let tuple_offset = WordOffset::new(0).unwrap();
        let bigint_offset = WordOffset::new(2).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_local(FragmentReferenceKind::Boxed, segment_id, bigint_offset),
            proof.fragment_header(ObjectKind::BigInt, 2).unwrap(),
            proof.fragment_bigint_sign(FragmentBigIntSign::Positive),
            proof.fragment_bigint_limb(1_u64 << 61),
        ];
        let starts = vec![
            proof.fragment_object_start(tuple_offset, FragmentObjectShape::Tuple),
            proof.fragment_object_start(bigint_offset, FragmentObjectShape::BigInt),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            starts,
        );
        let roots =
            vec![proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, tuple_offset)];
        let mut candidate = proof.fragment_storage_seal_candidate(vec![segment], roots);
        let drop_probe = Arc::new(());
        let backing_probe = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _report) = candidate.seal().unwrap().into_parts();
        let shared = fragment_domain
            .begin_local(storage, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let group = shared.publish_roots().unwrap();
        drop(shared);
        TestCohort {
            _manifest_owner: manifest_owner,
            manifest_domain,
            _fragment_owner: fragment_owner,
            fragment_domain,
            group: Some(group),
            backing_probe,
        }
    }

    fn assert_retired(cohort: &TestCohort) {
        assert!(cohort.backing_probe.upgrade().is_none());
        let lifecycle = cohort.fragment_domain.lifecycle_snapshot();
        assert_eq!(lifecycle.live_registrations, 0);
        assert_eq!(lifecycle.retirements, 1);
        let conservation: ManifestConservation = cohort.manifest_domain.conservation();
        assert_eq!(conservation.retired_manifests, 1);
        assert!(conservation.conserves());
        assert!(conservation.is_fully_released());
    }

    #[test]
    fn portable_immediate_is_closed_to_i60_atom_and_nil() {
        let minimum = PortableImmediate::small(SMALL_MIN).unwrap();
        let maximum = PortableImmediate::small(SMALL_MAX).unwrap();
        assert_eq!(minimum.as_small(), Some(SMALL_MIN));
        assert_eq!(maximum.as_small(), Some(SMALL_MAX));
        assert_eq!(
            PortableImmediate::small(SMALL_MIN - 1),
            Err(PortableImmediateRejection::BoxedIntegerRequired {
                value: SMALL_MIN - 1
            })
        );
        assert_eq!(
            PortableImmediate::small(SMALL_MAX + 1),
            Err(PortableImmediateRejection::BoxedIntegerRequired {
                value: SMALL_MAX + 1
            })
        );

        let atom = Atom::known("persistent_root");
        let immediate = PortableImmediate::atom(atom.clone());
        assert_eq!(immediate.as_atom(), Some(&atom));
        assert_eq!(immediate.as_small(), None);
        assert!(!immediate.is_nil());
        assert!(PortableImmediate::nil().is_nil());
    }

    #[test]
    fn persistent_root_layout_keeps_one_canonical_fragment_capability() {
        assert_eq!(size_of::<PortableImmediateRepr>(), 24);
        assert_eq!(align_of::<PortableImmediateRepr>(), 8);
        assert_eq!(size_of::<PortableImmediate>(), 24);
        assert_eq!(align_of::<PortableImmediate>(), 8);
        assert_eq!(size_of::<SharedFragmentRoot>(), 32);
        assert_eq!(align_of::<SharedFragmentRoot>(), 8);
        assert_eq!(size_of::<PersistentRootRepr>(), 40);
        assert_eq!(align_of::<PersistentRootRepr>(), 8);
        assert_eq!(size_of::<PersistentRoot>(), 40);
        assert_eq!(align_of::<PersistentRoot>(), 8);
        assert!(needs_drop::<PortableImmediate>());
        assert!(needs_drop::<PersistentRoot>());

        let inline = PersistentRoot::inline(PortableImmediate::nil());
        assert!(inline.as_inline().is_some());
        let mut cohort = multi_root_cohort();
        assert_eq!(cohort.group().get(0).unwrap().backing_strong_count(), 2);
        let root = PersistentRoot::from_fragment_group(cohort.take_group(), 1).unwrap();
        let PersistentRootRepr::Fragment(fragment) = &root.repr else {
            panic!("compound cohort published as an inline root");
        };
        assert_eq!(fragment.backing_strong_count(), 1);
        let resolved = root.resolve_fragment().unwrap().unwrap();
        assert_eq!(resolved.shape(), FragmentObjectShape::Cons);
        assert!(cohort.backing_probe.upgrade().is_some());
        drop(root);
        assert_retired(&cohort);
    }

    #[test]
    fn publication_rejects_unknown_invalid_and_mixed_roots_transactionally() {
        let mut cohort = multi_root_cohort();
        assert_eq!(
            PersistentRoot::from_fragment_group(cohort.take_group(), 2).unwrap_err(),
            PersistentRootPublicationRejection::UnknownSemanticRoot {
                selected: 2,
                root_count: 2,
            }
        );
        assert_retired(&cohort);

        let mut cohort = multi_root_cohort();
        let mut foreign = multi_root_cohort();
        let foreign_id = foreign.group().get(0).unwrap().root_id().clone();
        let replaced = cohort
            .group_mut()
            .replace_root_id_for_test(1, foreign_id)
            .unwrap();
        drop(replaced);
        assert_eq!(
            PersistentRoot::from_fragment_group(cohort.take_group(), 0).unwrap_err(),
            PersistentRootPublicationRejection::InvalidRoot { index: 1 }
        );
        assert_retired(&cohort);
        drop(foreign.take_group());
        assert_retired(&foreign);

        let mut cohort = multi_root_cohort();
        let mut foreign = multi_root_cohort();
        let replacement = foreign.group().get(0).unwrap().clone();
        let replaced = cohort
            .group_mut()
            .replace_root_for_test(1, replacement)
            .unwrap();
        drop(replaced);
        assert_eq!(
            PersistentRoot::from_fragment_group(cohort.take_group(), 0).unwrap_err(),
            PersistentRootPublicationRejection::MixedBacking { index: 1 }
        );
        assert_retired(&cohort);
        drop(foreign.take_group());
        assert_retired(&foreign);
    }

    #[test]
    fn publication_reuses_one_cohort_for_a_boxed_numeric_descendant() {
        let mut cohort = boxed_numeric_descendant_cohort();
        let root = PersistentRoot::from_fragment_group(cohort.take_group(), 0).unwrap();
        assert_eq!(
            root.resolve_fragment().unwrap().unwrap().shape(),
            FragmentObjectShape::Tuple
        );
        assert!(cohort.backing_probe.upgrade().is_some());
        drop(root);
        assert_retired(&cohort);
    }

    #[test]
    fn same_backing_clones_share_one_retirement_cohort() {
        fn assert_shared<T: Clone + Send + Sync>() {}
        assert_shared::<PortableImmediate>();
        assert_shared::<PersistentRoot>();

        let mut cohort = multi_root_cohort();
        let root = PersistentRoot::from_fragment_group(cohort.take_group(), 0).unwrap();
        let clone = root.clone();
        assert!(root.shares_fragment_backing_with(&clone));
        drop(root);
        assert_eq!(cohort.fragment_domain.lifecycle_snapshot().retirements, 0);
        assert!(cohort.backing_probe.upgrade().is_some());
        drop(clone);
        assert_retired(&cohort);
    }

    #[test]
    fn persistent_root_miri_fault_matrix_retires_complete_cohort_once() {
        for validated in 0..=2 {
            let mut cohort = multi_root_cohort();
            arm_publication_fault_after(validated);
            assert_eq!(
                PersistentRoot::from_fragment_group(cohort.take_group(), 1).unwrap_err(),
                PersistentRootPublicationRejection::FaultInjected { validated }
            );
            assert_retired(&cohort);
        }
    }

    #[test]
    fn persistent_root_miri_clone_drop_preserves_one_cohort_terminal() {
        let mut cohort = multi_root_cohort();
        let root = PersistentRoot::from_fragment_group(cohort.take_group(), 1).unwrap();
        let clones = vec![root.clone(), root.clone(), root.clone()];
        drop(root);
        assert_eq!(cohort.fragment_domain.lifecycle_snapshot().retirements, 0);
        for clone in clones {
            assert!(clone.resolve_fragment().unwrap().is_ok());
            drop(clone);
        }
        assert_retired(&cohort);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        #[test]
        fn clone_and_drop_schedules_preserve_one_cohort_terminal(
            operations in proptest::collection::vec(any::<u8>(), 0..64),
        ) {
            let mut cohort = multi_root_cohort();
            let root = PersistentRoot::from_fragment_group(cohort.take_group(), 0).unwrap();
            let mut roots = vec![root];

            for operation in operations {
                if roots.is_empty() {
                    prop_assert_eq!(cohort.fragment_domain.lifecycle_snapshot().retirements, 1);
                    prop_assert!(cohort.backing_probe.upgrade().is_none());
                    continue;
                }
                let index = usize::from(operation) % roots.len();
                if operation & 1 == 0 {
                    roots.push(roots[index].clone());
                } else {
                    drop(roots.swap_remove(index));
                }
                let snapshot = cohort.fragment_domain.lifecycle_snapshot();
                if roots.is_empty() {
                    prop_assert_eq!(snapshot.live_registrations, 0);
                    prop_assert_eq!(snapshot.retirements, 1);
                    prop_assert!(cohort.backing_probe.upgrade().is_none());
                } else {
                    prop_assert_eq!(snapshot.live_registrations, 1);
                    prop_assert_eq!(snapshot.retirements, 0);
                    prop_assert!(cohort.backing_probe.upgrade().is_some());
                }
            }

            roots.clear();
            prop_assert_eq!(cohort.fragment_domain.lifecycle_snapshot().retirements, 1);
            prop_assert_eq!(cohort.manifest_domain.conservation().retired_manifests, 1);
            prop_assert!(cohort.backing_probe.upgrade().is_none());
        }
    }
}
