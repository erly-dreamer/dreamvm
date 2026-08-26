//! Destination-owned activation of one portable module term image.

use core::fmt;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use erly_etf::{BigInt as EtfBigInt, NativeRecord, NewFun, Sign as EtfSign, Term as EtfTerm};
use erly_symbols::Atom;

use crate::binary_storage::BinaryStorage;
use crate::vm_identity::IdentityClassificationError;
use crate::{AtomIndex, Pid, Port, Ref, VmIdentityDomain, atom_registry};

use super::super::fragment_lifecycle::{
    ModuleLiteralImportPreparationRejection, ModuleLiteralManifestEntry,
    PreparedSharedModuleLiteralImport,
};
use super::super::persistent_map_store::{
    ModuleLiteralMapRepresentation, prepare_module_literal_fragment_map_schedule,
};
use super::super::{
    BINARY_WINDOW_INLINE, BINARY_WINDOW_LEASED, ExecutionWordError, FragmentBigIntSign,
    FragmentBuildRejection, FragmentNumericPayloadRejection, FragmentObjectShape,
    FragmentReferenceKind, FragmentResourcePayloadRejection, FragmentRootShape,
    FragmentShareRejection, FragmentStorageWord, FragmentStorageWordError, ObjectKind, SegmentId,
    SharedFragmentRoot, StructuralFragmentSealRejection, WordCount, WordOffset,
    execution_word_proof,
};
use super::SchedulerTermLease;

const FRAGMENT_SEGMENT: u32 = 1;
const FUN_METADATA_WORDS: usize = 14;

/// Destination atom authority used while activating a portable module image.
#[doc(hidden)]
pub trait ModuleLiteralAtomResolver {
    /// Caller-defined atom admission or lookup failure.
    type Error;

    /// Resolve one canonical atom into the exact destination registry.
    fn resolve(&mut self, atom: Atom) -> Result<AtomIndex, Self::Error>;
}

impl<Error, Resolve> ModuleLiteralAtomResolver for Resolve
where
    Resolve: FnMut(Atom) -> Result<AtomIndex, Error>,
{
    type Error = Error;

    fn resolve(&mut self, atom: Atom) -> Result<AtomIndex, Self::Error> {
        self(atom)
    }
}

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
#[derive(Clone)]
#[doc(hidden)]
#[must_use = "an activated module literal cohort must remain with its module generation"]
pub struct ActivatedModuleLiteralCohort {
    state: Arc<ActivatedModuleLiteralState>,
}

struct ActivatedModuleLiteralState {
    vm: VmIdentityDomain,
    roles: Box<[ActivatedModuleLiteralRole]>,
    roots: Box<[SharedFragmentRoot]>,
}

enum ActivatedModuleLiteralRole {
    Inline(ActivatedModuleLiteralInline),
    Fragment { root: usize },
    Hamt { root: usize, state_index: usize },
}

#[derive(Clone)]
/// One opaque value selected from an activated module generation.
///
/// Cloning retains the generation-qualified activation state. It exposes no
/// Fragment root, image ordinal, Store, packed word, or projection authority.
pub struct ActivatedModuleLiteralValue {
    state: Arc<ActivatedModuleLiteralState>,
    role: usize,
}

/// Consuming traversal of one complete activated module image.
///
/// The traversal exposes only opaque VM-qualified values in stable image
/// order. It never exposes the backing's role ordinal or root partition.
#[doc(hidden)]
pub struct ActivatedModuleLiteralValues {
    state: Arc<ActivatedModuleLiteralState>,
    next: usize,
}

pub(crate) enum PreparedModuleLiteralValueStorage {
    Inline(ActivatedModuleLiteralInline),
    Fragment(SharedFragmentRoot),
    Hamt {
        root: SharedFragmentRoot,
        state_index: usize,
    },
}

/// Move-only activated literal prepared for one same-VM process import.
#[doc(hidden)]
#[must_use = "a prepared module literal must install or retire"]
pub struct PreparedModuleLiteralValue {
    storage: PreparedModuleLiteralValueStorage,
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
}

/// Why an activated literal could not enter one destination transaction.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleLiteralValuePreparationRejection {
    SourceVmMismatch,
    InvalidRole,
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
    Nil,
}

impl ActivatedModuleLiteralCohort {
    /// Number of portable image entries, including inline values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.state.roles.len()
    }

    /// Whether this module carries no term image entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.state.roles.is_empty()
    }

    /// Whether this cohort was activated in the exact VM domain.
    #[must_use]
    pub fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.state.vm.same_vm(vm)
    }

    /// Bind one already validated inline small to this exact activation.
    #[doc(hidden)]
    pub fn activate_inline_small(
        &self,
        value: i64,
    ) -> Result<ActivatedModuleLiteralValue, ExecutionWordError> {
        super::super::ExecutionWord::small(value)?;
        Ok(ActivatedModuleLiteralValue::activate_inline(
            &self.state.vm,
            ActivatedModuleLiteralInline::Small(value),
        ))
    }

    /// Bind one exact-owner packed atom to this exact activation.
    #[doc(hidden)]
    pub fn activate_inline_atom(
        &self,
        atom: AtomIndex,
    ) -> Result<ActivatedModuleLiteralValue, ExecutionWordError> {
        super::super::ExecutionWord::atom(atom.index())?;
        Ok(ActivatedModuleLiteralValue::activate_inline(
            &self.state.vm,
            ActivatedModuleLiteralInline::Atom(atom),
        ))
    }

    /// Bind canonical nil to this exact activation.
    #[doc(hidden)]
    #[must_use]
    pub fn activate_inline_nil(&self) -> ActivatedModuleLiteralValue {
        ActivatedModuleLiteralValue::activate_inline(
            &self.state.vm,
            ActivatedModuleLiteralInline::Nil,
        )
    }

    /// Consume this cohort into its complete stable value traversal.
    ///
    /// The CodeServer-owned activated module wrapper pairs this traversal with
    /// the exact portable image loci. A caller cannot select by a raw ordinal.
    #[must_use]
    pub fn into_values(self) -> ActivatedModuleLiteralValues {
        ActivatedModuleLiteralValues {
            state: self.state,
            next: 0,
        }
    }
}

impl Iterator for ActivatedModuleLiteralValues {
    type Item = ActivatedModuleLiteralValue;

    fn next(&mut self) -> Option<Self::Item> {
        let role = self.next;
        self.state.roles.get(role)?;
        self.next = self.next.checked_add(1).expect("role count fits usize");
        Some(ActivatedModuleLiteralValue {
            state: Arc::clone(&self.state),
            role,
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.state.roles.len().saturating_sub(self.next);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for ActivatedModuleLiteralValues {}

impl ActivatedModuleLiteralValue {
    fn activate_inline(vm: &VmIdentityDomain, inline: ActivatedModuleLiteralInline) -> Self {
        Self {
            state: Arc::new(ActivatedModuleLiteralState {
                vm: vm.clone(),
                roles: Box::new([ActivatedModuleLiteralRole::Inline(inline)]),
                roots: Box::new([]),
            }),
            role: 0,
        }
    }

    /// Qualify this value for one exact destination VM before root scratch or
    /// Fragment transit begins.
    #[doc(hidden)]
    pub fn prepare_same_vm_module_literal_process_import(
        self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValue, ModuleLiteralValuePreparationRejection> {
        if !lease.belongs_to_vm(&self.state.vm) {
            return Err(ModuleLiteralValuePreparationRejection::SourceVmMismatch);
        }
        let role = self
            .state
            .roles
            .get(self.role)
            .ok_or(ModuleLiteralValuePreparationRejection::InvalidRole)?;
        let storage = match role {
            ActivatedModuleLiteralRole::Inline(value) => {
                PreparedModuleLiteralValueStorage::Inline(value.clone())
            }
            ActivatedModuleLiteralRole::Fragment { root } => self
                .state
                .roots
                .get(*root)
                .cloned()
                .map(PreparedModuleLiteralValueStorage::Fragment)
                .ok_or(ModuleLiteralValuePreparationRejection::InvalidRole)?,
            ActivatedModuleLiteralRole::Hamt { root, state_index } => self
                .state
                .roots
                .get(*root)
                .cloned()
                .map(|root| PreparedModuleLiteralValueStorage::Hamt {
                    root,
                    state_index: *state_index,
                })
                .ok_or(ModuleLiteralValuePreparationRejection::InvalidRole)?,
        };
        Ok(PreparedModuleLiteralValue { storage })
    }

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
    pub fn prepare_same_vm_process_module_literal_batch_import(
        values: Vec<Self>,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        struct SharedBuilder {
            state: Arc<ActivatedModuleLiteralState>,
            roots: Vec<(usize, SharedFragmentRoot, Option<usize>)>,
        }

        enum InputRole {
            Inline(ActivatedModuleLiteralInline),
            SharedRoot {
                root: usize,
                hamt_state: Option<usize>,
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
            let input = match value.state.roles.get(value.role) {
                Some(ActivatedModuleLiteralRole::Inline(inline)) => {
                    InputRole::Inline(inline.clone())
                }
                Some(ActivatedModuleLiteralRole::Fragment { root }) => InputRole::SharedRoot {
                    root: *root,
                    hamt_state: None,
                },
                Some(ActivatedModuleLiteralRole::Hamt { root, state_index }) => {
                    InputRole::SharedRoot {
                        root: *root,
                        hamt_state: Some(*state_index),
                    }
                }
                None => return Err(ModuleLiteralValueBatchPreparationRejection::InvalidRole),
            };
            match input {
                InputRole::Inline(inline) => {
                    roles.push(PreparedModuleLiteralValueBatchRole::Inline(inline));
                }
                InputRole::SharedRoot { root, hamt_state } => {
                    let source = shared
                        .iter()
                        .position(|candidate| Arc::ptr_eq(&candidate.state, &value.state));
                    let source = match source {
                        Some(source) => source,
                        None => {
                            shared.try_reserve(1).map_err(|_| {
                                ModuleLiteralValueBatchPreparationRejection::Storage
                            })?;
                            let source = shared.len();
                            shared.push(SharedBuilder {
                                state: Arc::clone(&value.state),
                                roots: Vec::new(),
                            });
                            source
                        }
                    };
                    let selected = shared[source]
                        .roots
                        .iter()
                        .position(|(candidate, _, _)| *candidate == root);
                    let selected = match selected {
                        Some(selected) => {
                            if shared[source].roots[selected].2 != hamt_state {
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
                            shared[source].roots.push((root, selected_root, hamt_state));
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
                    .map(|(_, root, hamt_state)| (root, hamt_state)),
            );
            let prepared = PreparedSharedModuleLiteralImport::prepare(selected.into_boxed_slice())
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
        })
    }
}

impl PreparedModuleLiteralValue {
    pub(crate) fn into_module_literal_storage(self) -> PreparedModuleLiteralValueStorage {
        self.storage
    }
}

impl PreparedModuleLiteralValueBatch {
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
    ManifestWord(FragmentResourcePayloadRejection),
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
    Map(&'image [(EtfTerm, EtfTerm)]),
    NativeRecord(&'image NativeRecord),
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
}

struct ModuleLiteralPlanner<'image, 'lease, Resolve> {
    lease: &'lease SchedulerTermLease,
    resolver: Resolve,
    atoms: HashMap<Atom, AtomIndex>,
    nodes: Vec<PlannedNode<'image>>,
    words: Vec<FragmentStorageWord>,
    starts: Vec<super::super::FragmentObjectStart>,
    roots: Vec<super::super::FragmentRootLocation>,
    roles: Vec<RootRole>,
    manifest: Vec<ModuleLiteralManifestEntry>,
    internal_root_by_locus: HashMap<InternalRootLocus, usize>,
}

impl<'image, 'lease, Resolve> ModuleLiteralPlanner<'image, 'lease, Resolve>
where
    Resolve: ModuleLiteralAtomResolver,
{
    fn new(lease: &'lease SchedulerTermLease, resolver: Resolve) -> Self {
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
        }
    }

    fn reserve_vec<T>(
        values: &mut Vec<T>,
        additional: usize,
    ) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        values
            .try_reserve(additional)
            .map_err(|_| ModuleLiteralActivationRejection::Allocation)
    }

    fn resolve_atoms(
        &mut self,
        inputs: &'image [ModuleLiteralInput<'image>],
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
            Source::Etf(EtfTerm::Map(pairs)) => self.add_node(NodeSource::Map(pairs)),
            Source::Etf(EtfTerm::NativeRecord(record)) => {
                self.add_node(NodeSource::NativeRecord(record))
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
        let (shape, span) = node_shape_span(&source)?;
        let offset = self.words.len();
        Self::reserve_vec(&mut self.words, span)?;
        self.words
            .resize(offset + span, execution_word_proof().fragment_nil());
        Self::reserve_vec(&mut self.starts, 1)?;
        let word_offset = WordOffset::new(
            u64::try_from(offset).map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
        )
        .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
        self.starts
            .push(execution_word_proof().fragment_object_start(word_offset, shape));
        Self::reserve_vec(&mut self.nodes, 1)?;
        self.nodes.push(PlannedNode { source, offset });
        let kind = if shape == FragmentObjectShape::Cons {
            FragmentReferenceKind::Cons
        } else {
            FragmentReferenceKind::Boxed
        };
        let word = execution_word_proof().fragment_local(kind, segment_id(), word_offset);
        Ok(PlannedValue::Node { word })
    }

    fn encode_nodes(&mut self) -> Result<(), ModuleLiteralActivationRejection<Resolve::Error>> {
        let mut index = 0;
        while index < self.nodes.len() {
            let source = core::mem::replace(&mut self.nodes[index].source, NodeSource::Done);
            let offset = self.nodes[index].offset;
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
                NodeSource::Map(pairs) => {
                    self.header(
                        offset,
                        ObjectKind::HamtMap,
                        pairs
                            .len()
                            .checked_mul(2)
                            .ok_or(ModuleLiteralActivationRejection::Capacity)?,
                    )?;
                    for (pair, (key, value)) in pairs.iter().enumerate() {
                        self.words[offset + 1 + pair * 2] = self.map_field(Source::Etf(key))?;
                        self.words[offset + 2 + pair * 2] = self.map_field(Source::Etf(value))?;
                    }
                }
                NodeSource::NativeRecord(record) => {
                    let field_count = record.fields.len();
                    self.header(
                        offset,
                        ObjectKind::NativeRecord,
                        3_usize
                            .checked_add(
                                field_count
                                    .checked_mul(2)
                                    .ok_or(ModuleLiteralActivationRejection::Capacity)?,
                            )
                            .ok_or(ModuleLiteralActivationRejection::Capacity)?,
                    )?;
                    self.words[offset + 1] = self.atom_fragment_word(&record.module)?;
                    self.words[offset + 2] = self.atom_fragment_word(&record.name)?;
                    self.words[offset + 3] =
                        execution_word_proof().fragment_bigint_limb(u64::from(record.is_exported));
                    for (field, (name, value)) in record.fields.iter().enumerate() {
                        self.words[offset + 4 + field] = self.atom_fragment_word(name)?;
                        self.words[offset + 4 + field_count + field] =
                            self.field_word(Source::Etf(value))?;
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
                        .fragment_external_identity_lease_id(lease_id)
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

    fn field_word(
        &mut self,
        source: Source<'image>,
    ) -> Result<FragmentStorageWord, ModuleLiteralActivationRejection<Resolve::Error>> {
        match self.plan_value(source)? {
            PlannedValue::Inline(InlineValue::Small(value)) => execution_word_proof()
                .fragment_small(value)
                .map_err(ModuleLiteralActivationRejection::Word),
            PlannedValue::Inline(InlineValue::Atom(atom)) => self.atom_fragment_word(atom),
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
                    .fragment_resource_lease_id(lease_id)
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

    fn finish(
        mut self,
        inputs: &'image [ModuleLiteralInput<'image>],
    ) -> Result<ActivatedModuleLiteralCohort, ModuleLiteralActivationRejection<Resolve::Error>>
    {
        self.resolve_atoms(inputs)?;
        Self::reserve_vec(&mut self.roles, inputs.len())?;
        for input in inputs {
            match input.storage {
                ModuleLiteralInputStorage::Etf(term) => self.plan_root(Source::Etf(term))?,
                ModuleLiteralInputStorage::LocalFun(fun) => {
                    self.plan_root(Source::LocalFun(fun))?
                }
            }
        }
        let public_root_count = self.roots.len();
        self.encode_nodes()?;
        if self.roots.is_empty() {
            debug_assert!(self.manifest.is_empty());
            let mut roles = empty_exact_vec(self.roles.len())?;
            for role in self.roles {
                match role {
                    RootRole::Inline(value) => {
                        roles.push(ActivatedModuleLiteralRole::Inline(value))
                    }
                    RootRole::Fragment(_) => {
                        return Err(ModuleLiteralActivationRejection::RootArity);
                    }
                }
            }
            return Ok(ActivatedModuleLiteralCohort {
                state: Arc::new(ActivatedModuleLiteralState {
                    vm: self.lease.state.vm.clone(),
                    roles: roles.into_boxed_slice(),
                    roots: Box::new([]),
                }),
            });
        }
        let published_words = WordCount::new(
            u64::try_from(self.words.len())
                .map_err(|_| ModuleLiteralActivationRejection::Capacity)?,
        )
        .map_err(|_| ModuleLiteralActivationRejection::Capacity)?;
        let manifest = exact_boxed(self.manifest)?;
        let roots = exact_vec(self.roots)?;
        let segment = execution_word_proof().structural_fragment_segment(
            segment_id(),
            published_words,
            self.words,
            self.starts,
        );
        let mut segments = empty_exact_vec(1)?;
        segments.push(segment);
        let candidate = execution_word_proof().fragment_storage_seal_candidate(segments, roots);
        let (proof, _) = candidate
            .seal()
            .map_err(|error| ModuleLiteralActivationRejection::Structural(error.reason()))?
            .into_parts();
        let building = self
            .lease
            .build_module_literal_fragment(proof, manifest)
            .map_err(ModuleLiteralActivationRejection::Fragment)?;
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
        )?;
        let fragment = match lineage {
            Some(lineage) => building
                .retain_module_literal_map_lineage(lineage)
                .and_then(super::super::LocalFragmentBuilding::seal),
            None => building.seal(),
        }
        .map_err(ModuleLiteralActivationRejection::Fragment)?;
        drop(schedule);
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
        Ok(ActivatedModuleLiteralCohort {
            state: Arc::new(ActivatedModuleLiteralState {
                vm: self.lease.state.vm.clone(),
                roles,
                roots,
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
        NodeSource::Map(pairs) => (
            FragmentObjectShape::HamtMap,
            pairs
                .len()
                .checked_mul(2)
                .and_then(|fields| fields.checked_add(1)),
        ),
        NodeSource::NativeRecord(record) => (
            FragmentObjectShape::NativeRecord,
            record
                .fields
                .len()
                .checked_mul(2)
                .and_then(|fields| fields.checked_add(4)),
        ),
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
        .filter(|value| (-(1_i64 << 60)..=(1_i64 << 60) - 1).contains(value))
}

fn activated_roles<Error>(
    roles: Vec<RootRole>,
    building: &super::super::LocalFragmentBuilding,
    lineage: Option<&super::super::persistent_map_store::ModuleLiteralMapLineage>,
    public_root_count: usize,
) -> Result<Box<[ActivatedModuleLiteralRole]>, ModuleLiteralActivationRejection<Error>> {
    let mut values = empty_exact_vec(roles.len())?;
    for role in roles {
        values.push(match role {
            RootRole::Inline(value) => ActivatedModuleLiteralRole::Inline(value),
            RootRole::Fragment(root) => {
                if root >= public_root_count {
                    return Err(ModuleLiteralActivationRejection::RootArity);
                }
                let resolved = building
                    .module_literal_resolve_root(root)
                    .map_err(|_| ModuleLiteralActivationRejection::RootArity)?;
                match lineage.and_then(|lineage| lineage.representation(resolved)) {
                    Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }) => {
                        ActivatedModuleLiteralRole::Hamt { root, state_index }
                    }
                    Some(ModuleLiteralMapRepresentation::Flat { .. }) | None => {
                        ActivatedModuleLiteralRole::Fragment { root }
                    }
                }
            }
        });
    }
    Ok(values.into_boxed_slice())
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

impl SchedulerTermLease {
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
        resolve_atom: Resolve,
    ) -> Result<ActivatedModuleLiteralCohort, ModuleLiteralActivationRejection<Resolve::Error>>
    where
        Resolve: ModuleLiteralAtomResolver,
    {
        ModuleLiteralPlanner::new(self, resolve_atom).finish(inputs)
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
            .activate_module_literal_image(&inputs, |atom| {
                resolutions += 1;
                resolve_atom(atom)
            })
            .unwrap();
        assert_eq!(resolutions, 1);
        assert_eq!(cohort.len(), 4);
        assert!(cohort.belongs_to_vm(&lease.state.vm));
        let mut values = cohort.into_values();
        assert_eq!(values.len(), 4);
        assert!(values.next().is_some());
        assert_eq!(values.len(), 3);
        assert_eq!(lease.fragment_lifecycle_snapshot_for_test(), before);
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
            .activate_module_literal_image(&inputs, resolve_atom)
            .unwrap();
        let live = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(live.live_registrations, before.live_registrations + 1);
        assert_eq!(
            live.live_manifest_retained_binary_bytes,
            before.live_manifest_retained_binary_bytes + 65
        );
        let retained = cohort.into_values().next().unwrap();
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
            lease.activate_module_literal_image(&inputs, resolve_atom),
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
                resolve_atom,
            )
            .unwrap();
        assert_eq!(cohort.state.roots.len(), 2);
        assert!(matches!(
            cohort.state.roles[0],
            ActivatedModuleLiteralRole::Fragment { root: 0 }
        ));
        assert!(matches!(
            cohort.state.roles[1],
            ActivatedModuleLiteralRole::Hamt {
                root: 1,
                state_index: 0
            }
        ));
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
            lease.activate_module_literal_image(&inputs, |_atom| {
                Ok::<_, Infallible>(other.clone())
            }),
            Err(ModuleLiteralActivationRejection::AtomIdentity)
        ));
        assert_eq!(lease.fragment_lifecycle_snapshot_for_test(), before);
    }
}
