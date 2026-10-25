//! Consuming semantic projection for one immutable owned term.

use std::sync::Arc;

use erly_symbols::Atom;

use crate::vm_identity::LocalIdentityMaterialization;
use crate::{BinaryRefcInfo, FunKind, MagicPayload, MagicReferenceSaveError, Pid, Port, Ref};

use super::fragment_lifecycle::{B5ExternalIdentityHandoff, OwnedTermStorage, SharedFragmentRoot};
use super::persistent_map::PersistentMapPairRoot;
use super::persistent_map_store::{
    PersistentMapSnapshotCheckpoint, PersistentMapSnapshotDirection, PersistentMapSnapshotImport,
    PersistentMapSnapshotRole, PersistentMapSnapshotSelection, PersistentMapStore,
    PersistentNestedStoreEdge,
};
use super::structural_fragment::{
    FragmentBackingV1, FragmentBigIntSign, FragmentObjectShape, FragmentProjectionRejection,
    ResolvedFragmentRoot,
};
use super::{
    DecodedFragmentStorageWord, FragmentReferenceKind, FragmentStorageWord, ObjectKind, OwnedTerm,
    PortableImmediate,
};

/// One serialization-complete semantic event from a consumed [`OwnedTerm`].
///
/// Events carry values and container metadata only. They never expose an
/// execution word, Fragment coordinate, manifest, RegionSet owner, or retained
/// storage capability.
#[doc(hidden)]
pub enum OwnedTermVisitEvent {
    /// Canonical signed i60 integer.
    Small(i64),
    /// Canonical atom identity.
    Atom(Atom),
    /// Empty list.
    Nil,
    /// Canonical finite float.
    Float(f64),
    /// Signed-magnitude bignum in little-endian 64-bit limbs.
    BigInt {
        /// Magnitude sign.
        sign: FragmentBigIntSign,
        /// Least-significant limb first.
        limbs: Box<[u64]>,
    },
    /// Exact reference identity.
    Reference(Ref),
    /// Exact port identity.
    Port(Port),
    /// Exact process identity.
    Pid(Pid),
    /// Canonical binary or partial-bitstring value.
    Binary {
        /// Canonical bytes, with unused tail bits cleared.
        bytes: Vec<u8>,
        /// Zero for a whole-byte binary, otherwise `1..=7` significant bits
        /// in the final byte.
        tail_bits: u8,
    },
    /// Begin one tuple container.
    BeginTuple {
        /// Exact field count.
        arity: usize,
    },
    /// Begin one cons cell. Exactly two child values follow.
    BeginCons,
    /// Begin one map. Key/value pairs follow in source map iteration order.
    BeginMap {
        /// Exact key/value pair count.
        pair_count: usize,
    },
    /// Begin one fun environment.
    BeginFun(OwnedTermFunHeader),
    /// Begin one native-record value sequence.
    BeginNativeRecord(OwnedTermNativeRecordHeader),
    /// End the most recently begun container.
    End,
}

/// Complete semantic metadata for one owned fun.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OwnedTermFunHeader {
    /// Local closure or external export.
    pub kind: FunKind,
    /// Defining module.
    pub module: Atom,
    /// Function name retained by the VM representation.
    pub function: Atom,
    /// Declared arity.
    pub arity: u32,
    /// Loader-local label.
    pub fun_label: u32,
    /// ETF fun index.
    pub index: u32,
    /// Legacy fun index.
    pub old_index: i32,
    /// Legacy uniq value.
    pub old_uniq: u32,
    /// OTP MD5 uniq for a local closure.
    pub new_uniq: Option<[u8; 16]>,
    /// Creator for a local closure.
    pub creator: Option<Pid>,
    /// Exact environment value count.
    pub env_len: usize,
}

/// Complete semantic metadata for one owned native record.
#[doc(hidden)]
pub struct OwnedTermNativeRecordHeader {
    /// Defining module.
    pub module: Atom,
    /// Record name.
    pub name: Atom,
    /// Whether the record is exported.
    pub is_exported: bool,
    /// Definition-order field names.
    pub field_names: Box<[Atom]>,
}

/// Destination-owned consumer of one closed semantic event stream.
#[doc(hidden)]
pub trait OwnedTermVisitor {
    /// Consumer-specific failure.
    type Error;

    /// Consume one event before the source advances.
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error>;
}

/// Why one consumed owned term could not produce a complete semantic stream.
#[doc(hidden)]
pub enum OwnedTermVisitFailure<VisitorError> {
    /// Visitor-selected failure.
    Visitor(VisitorError),
    /// Transient semantic workspace could not be reserved.
    Storage,
    /// The retained immutable graph failed its sealed projection contract.
    Projection,
    /// A Rust resource has no portable BEAM representation.
    Resource,
    /// An internal-only term family reached an owned public value.
    PrivateTerm,
    /// A MagicRef could not publish its weak recovery association.
    MagicReferenceSave(MagicReferenceSaveError),
}

/// One reduction-sized semantic event from an immutable owned term.
///
/// Unlike [`OwnedTermVisitEvent`], large scalar payloads are split into
/// bounded chunks. Compound children and map associations are also advanced
/// one edge at a time by [`OwnedTermVisitCursor`]. Ordinary purposes are
/// serialization-complete; diagnostic purposes also observe opaque Resource
/// leaves and may omit binary content. Events expose no execution word,
/// Fragment locus, manifest, RegionSet owner, or retained storage capability.
#[doc(hidden)]
pub enum OwnedTermBoundedVisitEvent {
    /// Opaque retained Resource leaf, emitted only by diagnostic purposes.
    /// Carries no identity, payload, close operation or storage capability.
    Resource,
    /// Canonical signed i60 integer.
    Small(i64),
    /// Canonical atom identity.
    Atom(Atom),
    /// Empty list.
    Nil,
    /// Canonical finite float.
    Float(f64),
    /// Begin one signed-magnitude bignum.
    BeginBigInt {
        /// Magnitude sign.
        sign: FragmentBigIntSign,
        /// Exact little-endian limb count.
        limb_count: usize,
    },
    /// One little-endian bignum limb.
    BigIntLimb(u64),
    /// Finish the current bignum.
    EndBigInt,
    /// Exact reference identity.
    Reference(Ref),
    /// Exact port identity.
    Port(Port),
    /// Exact process identity.
    Pid(Pid),
    /// Begin one canonical binary or partial bitstring.
    BeginBinary {
        /// Exact number of significant bits.
        bit_len: u64,
        /// Retained allocation descriptor for one off-heap-modelled binary
        /// occurrence. Inline binaries carry no descriptor.
        refc_info: Option<BinaryRefcInfo>,
    },
    /// One most-significant-bit-first scalar chunk.
    BinaryChunk {
        /// Chunk bits in the high bits of this word.
        bits: u64,
        /// Number of significant bits in `bits`.
        width: u8,
    },
    /// Finish the current binary or partial bitstring.
    EndBinary,
    /// Begin one tuple container.
    BeginTuple {
        /// Exact field count.
        arity: usize,
    },
    /// Begin one cons cell. Exactly two child values follow.
    BeginCons,
    /// Begin one map. Exactly two child values follow per association.
    BeginMap {
        /// Exact key/value pair count.
        pair_count: usize,
    },
    /// Begin one fun environment.
    BeginFun(OwnedTermFunHeader),
    /// Begin one native-record value sequence.
    BeginNativeRecord {
        /// Defining module.
        module: Atom,
        /// Record name.
        name: Atom,
        /// Whether the record is exported.
        is_exported: bool,
        /// Exact definition-order field count.
        field_count: usize,
    },
    /// One definition-order native-record field name and its runtime table
    /// index.
    NativeRecordField {
        /// Canonical field identity.
        atom: Atom,
        /// Process-wide atom-table index that fixes OTP's value order.
        atom_table_index: u32,
    },
    /// Announce the atom-table index of the next native-record value.
    NativeRecordValue {
        /// Process-wide atom-table index of the selected field.
        atom_table_index: u32,
    },
    /// End the most recently begun compound container.
    End,
}

/// Canonical owner of one node in a bounded detached graph observation.
/// Persistent maps retain one opaque immutable Store edge until a scheduler
/// lease publishes its constant-size Fragment wrapper.
#[derive(Clone)]
#[doc(hidden)]
pub struct OwnedTermNodeSource(OwnedTermNodeSourceStorage);

#[derive(Clone)]
enum OwnedTermNodeSourceStorage {
    Owned(OwnedTerm),
    Store(Arc<PersistentMapStore>),
}

/// Why a retained detached node could not publish its canonical owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OwnedTermNodePublicationRejection {
    /// Host or Fragment storage could not be reserved.
    Storage,
    /// The exact Store edge failed VM, storage, or publication validation.
    Projection,
}

impl OwnedTermNodeSource {
    /// Retain this exact node as an owned value without creating a Fragment
    /// wrapper for a persistent Store root.
    #[doc(hidden)]
    pub fn retain_owned_term(&self) -> OwnedTerm {
        match &self.0 {
            OwnedTermNodeSourceStorage::Owned(owned) => owned.clone(),
            OwnedTermNodeSourceStorage::Store(store) => OwnedTerm {
                storage: OwnedTermStorage::PersistentMap(
                    super::persistent_map_store::PersistentNestedStoreEdge::from_shared(
                        Arc::clone(store),
                    ),
                ),
            },
        }
    }

    /// Publish one canonical node without traversing its descendants.
    /// Store nodes use the existing audited opaque-map Fragment wrapper.
    ///
    /// # Errors
    ///
    /// Returns `Storage` if wrapper storage cannot be admitted, or `Projection`
    /// if the retained Store fails its VM, lineage, or publication checks.
    pub fn publish_owned(
        &self,
        lease: &super::SchedulerTermLease,
    ) -> Result<OwnedTerm, OwnedTermNodePublicationRejection> {
        let store = match &self.0 {
            OwnedTermNodeSourceStorage::Owned(owned) => return Ok(owned.clone()),
            OwnedTermNodeSourceStorage::Store(store) => store,
        };
        if !lease.belongs_to_vm(store.vm_domain()) {
            return Err(OwnedTermNodePublicationRejection::Projection);
        }
        let edge =
            super::persistent_map_store::PersistentNestedStoreEdge::from_shared(Arc::clone(store));
        let (fragment, _) = super::region_set::seal_nested_store_owned_fragment(lease, &edge)
            .map_err(|rejection| match rejection {
                super::RegionSetFragmentDetachRejection::AllocationFailure => {
                    OwnedTermNodePublicationRejection::Storage
                }
                _ => OwnedTermNodePublicationRejection::Projection,
            })?;
        fragment
            .into_detached_root(0)
            .map_err(|_| OwnedTermNodePublicationRejection::Projection)?
            .into_owned()
            .map_err(|_| OwnedTermNodePublicationRejection::Projection)
    }
}

/// Destination-owned consumer of one bounded semantic event.
#[doc(hidden)]
pub trait OwnedTermBoundedVisitor {
    /// Consumer-specific failure.
    type Error;

    /// Consume one bounded event before the source advances.
    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error>;

    /// Consume an event and optionally prune the subtree that it begins.
    ///
    /// The cursor has already reserved and checked the immediate child work
    /// before this callback. Pruning drops only those pending traversal edges;
    /// the visitor must retain the qualified node first when it needs the
    /// original value. Existing visitors continue with the default behavior.
    #[doc(hidden)]
    fn visit_with_control(
        &mut self,
        event: OwnedTermBoundedVisitEvent,
    ) -> Result<OwnedTermVisitControl, Self::Error> {
        self.visit(event)?;
        Ok(OwnedTermVisitControl::Continue)
    }

    /// Whether this consumer retains exact immutable binary backing ranges.
    fn wants_retained_binary(&self) -> bool {
        false
    }

    /// Select retention using the original qualified binary geometry.
    ///
    /// These scalars come from the same Fragment observation before retained
    /// range normalization. Declining preserves ordinary bounded binary events
    /// without preparing a normalized range. The default preserves existing
    /// consumers' retention opt-in.
    fn wants_retained_binary_with_source_geometry(
        &self,
        _byte_aligned: bool,
        _bit_len: u64,
    ) -> bool {
        self.wants_retained_binary()
    }

    /// Consume one retained binary leaf instead of ordinary binary events.
    /// The default keeps the balanced ordinary semantic event stream.
    fn retain_binary(&mut self, _range: crate::RetainedBinaryRange) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// Consume a retained binary with its original qualified bit alignment.
    /// Normalized retained bytes alone cannot distinguish a copied unaligned
    /// source window from an aligned source. This scalar is observed from the
    /// same validated Fragment projection before range normalization.
    /// The default preserves the ordinary retained-binary consumer contract.
    fn retain_binary_with_source_alignment(
        &mut self,
        range: crate::RetainedBinaryRange,
        _byte_aligned: bool,
    ) -> Result<bool, Self::Error> {
        self.retain_binary(range)
    }

    /// Whether this consumer retains canonical owners for syntax nodes.
    /// The default avoids extra root handles for serialization consumers.
    fn retain_owned_nodes(&self) -> bool {
        false
    }

    /// Retain the canonical source of the next syntax node. Nested Store maps
    /// retain one opaque immutable edge for later constant-size publication.
    /// This hook never lends an execution word. A consumer replaces a pending
    /// source when capacity refusal replays the same not-yet-emitted node.
    fn visit_owned_node(&mut self, _node: OwnedTermNodeSource) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Whether one checked cursor event should descend into its current subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OwnedTermVisitControl {
    /// Continue the ordinary event stream.
    Continue,
    /// Drop the not-yet-visited descendants of the current node.
    SkipCurrentSubtree,
}

/// Progress from one work-bounded owned-term projection continuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OwnedTermVisitCursorProgress {
    /// More source work remains.
    Pending {
        /// Exact work units consumed during this continuation.
        work_charged: usize,
    },
    /// The unchanged current task requires a larger host-only work stack.
    NeedCapacity {
        /// Exact work units consumed before capacity was requested.
        work_charged: usize,
        /// Required total work-stack capacity.
        required: usize,
    },
    /// The balanced semantic stream is complete.
    Ready {
        /// Exact work units consumed during this continuation.
        work_charged: usize,
    },
}

/// Why a bounded owned-term projection could not continue.
#[derive(Debug)]
#[doc(hidden)]
pub enum OwnedTermVisitCursorRejection<VisitorError> {
    /// The caller supplied no work budget.
    EmptyWorkBudget,
    /// The destination rejected one event.
    Visitor(VisitorError),
    /// Host-only work storage could not grow.
    Storage,
    /// The retained immutable graph failed its sealed projection contract.
    Projection,
    /// A Rust resource has no portable BEAM representation.
    Resource,
    /// An internal-only term family reached an owned public value.
    PrivateTerm,
    /// A MagicRef could not publish its weak recovery association.
    MagicReferenceSave(MagicReferenceSaveError),
    /// A completed or failed cursor was resumed.
    Terminal,
}

/// One terminal cursor rejection plus work already consumed.
#[derive(Debug)]
#[doc(hidden)]
pub struct OwnedTermVisitCursorFailure<VisitorError> {
    /// Typed rejection.
    pub rejection: OwnedTermVisitCursorRejection<VisitorError>,
    /// Exact work consumed before the rejection.
    pub work_charged: usize,
}

/// Why host-only cursor capacity could not be prepared between resumptions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OwnedTermVisitCursorCapacityRejection {
    /// Requested capacity is below the live work-stack length.
    CapacityShrink,
    /// Host allocation failed.
    Storage,
    /// The cursor has already completed or failed.
    Terminal,
}

/// One deferred, one-shot MagicRef recovery publication.
///
/// Bounded encoders retain this token until the complete destination frame is
/// admitted. Publishing it earlier would make a later capacity or transport
/// retry replay the recovery hook.
#[doc(hidden)]
pub struct DeferredMagicReferenceSave {
    reference: Ref,
    payload: MagicPayload,
}

impl DeferredMagicReferenceSave {
    /// Publish the weak recovery association exactly once.
    ///
    /// # Errors
    ///
    /// Returns `IdentityMismatch` or `IdentityCollision` when the recovery
    /// hook rejects the reference association.
    pub fn publish(self) -> Result<(), MagicReferenceSaveError> {
        self.payload.save_reference(&self.reference)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnedTermRolePathStep {
    TupleField(usize),
    ConsHead,
    ConsTail,
    MapKey(usize),
    MapValue(usize),
    FunEnv(usize),
    NativeRecordField(usize),
}

/// Opaque root-relative semantic path retained during one owned-term visit.
///
/// The path contains semantic child ordinals only. It exposes no Fragment
/// coordinate, execution word, root ID, or storage owner. A later consuming
/// selection validates every step against the exact source graph.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct OwnedTermRolePath {
    steps: Box<[OwnedTermRolePathStep]>,
}

/// Why a semantic role path could not be extended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OwnedTermRolePathRejection {
    /// Exact host-only path storage could not be allocated.
    Storage,
}

impl OwnedTermRolePath {
    /// Select the exact source root.
    #[must_use]
    pub fn root() -> Self {
        Self {
            steps: Box::new([]),
        }
    }

    /// Copy one exact semantic path with fallible host-storage admission.
    ///
    /// # Errors
    ///
    /// Returns `Storage` before publishing a path if its storage is refused.
    pub fn try_clone(&self) -> Result<Self, OwnedTermRolePathRejection> {
        let mut steps = Vec::new();
        steps
            .try_reserve_exact(self.steps.len())
            .map_err(|_| OwnedTermRolePathRejection::Storage)?;
        if steps.capacity() != self.steps.len() {
            return Err(OwnedTermRolePathRejection::Storage);
        }
        steps.extend(self.steps.iter().copied());
        Ok(Self {
            steps: steps.into_boxed_slice(),
        })
    }

    fn child(&self, step: OwnedTermRolePathStep) -> Result<Self, OwnedTermRolePathRejection> {
        let required = self
            .steps
            .len()
            .checked_add(1)
            .ok_or(OwnedTermRolePathRejection::Storage)?;
        let mut steps = Vec::new();
        steps
            .try_reserve_exact(required)
            .map_err(|_| OwnedTermRolePathRejection::Storage)?;
        if steps.capacity() != required {
            return Err(OwnedTermRolePathRejection::Storage);
        }
        steps.extend(self.steps.iter().copied());
        steps.push(step);
        Ok(Self {
            steps: steps.into_boxed_slice(),
        })
    }

    /// Select one tuple field below this path.
    ///
    /// # Errors
    ///
    /// Returns `Storage` if the enlarged path cannot be allocated or counted.
    /// Semantic child validation occurs when the path is selected from its source.
    pub fn tuple_field(&self, index: usize) -> Result<Self, OwnedTermRolePathRejection> {
        self.child(OwnedTermRolePathStep::TupleField(index))
    }

    /// Select the head of one cons cell below this path.
    ///
    /// # Errors
    ///
    /// Returns `Storage` if the enlarged path cannot be allocated or counted.
    /// Semantic child validation occurs when the path is selected from its source.
    pub fn cons_head(&self) -> Result<Self, OwnedTermRolePathRejection> {
        self.child(OwnedTermRolePathStep::ConsHead)
    }

    /// Select the tail of one cons cell below this path.
    ///
    /// # Errors
    ///
    /// Returns `Storage` if the enlarged path cannot be allocated or counted.
    /// Semantic child validation occurs when the path is selected from its source.
    pub fn cons_tail(&self) -> Result<Self, OwnedTermRolePathRejection> {
        self.child(OwnedTermRolePathStep::ConsTail)
    }

    /// Select one canonical map key below this path.
    ///
    /// # Errors
    ///
    /// Returns `Storage` if the enlarged path cannot be allocated or counted.
    /// Semantic child validation occurs when the path is selected from its source.
    pub fn map_key(&self, index: usize) -> Result<Self, OwnedTermRolePathRejection> {
        self.child(OwnedTermRolePathStep::MapKey(index))
    }

    /// Select one canonical map value below this path.
    ///
    /// # Errors
    ///
    /// Returns `Storage` if the enlarged path cannot be allocated or counted.
    /// Semantic child validation occurs when the path is selected from its source.
    pub fn map_value(&self, index: usize) -> Result<Self, OwnedTermRolePathRejection> {
        self.child(OwnedTermRolePathStep::MapValue(index))
    }

    /// Select one fun environment value below this path.
    ///
    /// # Errors
    ///
    /// Returns `Storage` if the enlarged path cannot be allocated or counted.
    /// Semantic child validation occurs when the path is selected from its source.
    pub fn fun_env(&self, index: usize) -> Result<Self, OwnedTermRolePathRejection> {
        self.child(OwnedTermRolePathStep::FunEnv(index))
    }

    /// Select one native-record field value below this path.
    ///
    /// # Errors
    ///
    /// Returns `Storage` if the enlarged path cannot be allocated or counted.
    /// Semantic child validation occurs when the path is selected from its source.
    pub fn native_record_field(&self, index: usize) -> Result<Self, OwnedTermRolePathRejection> {
        self.child(OwnedTermRolePathStep::NativeRecordField(index))
    }
}

/// Typed rejection from one exact-source semantic role selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OwnedTermRoleSelectionRejection {
    /// The ordered role batch was empty.
    Empty,
    /// Exact host-only result storage could not be allocated.
    Storage,
    /// A child ordinal did not match the source's semantic shape.
    InvalidPath,
    /// The path continued through a nested Store-backed HAMT map.
    CrossBacking,
    /// The retained immutable source failed its sealed projection contract.
    Projection,
}

/// Exact source and path batch recovered from a rejected role selection.
#[derive(Debug)]
#[doc(hidden)]
pub struct OwnedTermRoleSelectionFailure {
    /// Exact caller-supplied source.
    pub source: OwnedTerm,
    /// Exact caller-supplied ordered paths.
    pub paths: Box<[OwnedTermRolePath]>,
    /// Typed rejection.
    pub rejection: OwnedTermRoleSelectionRejection,
}

/// Allocation-complete ordered same-backing role selection.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "selected owned roles must be consumed or retired"]
pub struct OwnedTermRoleSelection {
    roles: Box<[OwnedTerm]>,
}

impl OwnedTermRoleSelection {
    /// Exact role count.
    #[must_use]
    pub fn len(&self) -> usize {
        self.roles.len()
    }

    /// Whether the selection contains no roles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roles.is_empty()
    }

    /// Consume the roles in caller path order without allocation.
    #[must_use]
    pub fn into_roles(self) -> Vec<OwnedTerm> {
        self.roles.into_vec()
    }
}

enum PortableNode {
    Inline(PortableImmediate),
    Fragment {
        owner: SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
    },
    Store(Arc<PersistentMapStore>),
}

#[derive(Clone, Copy)]
enum FragmentHamtFrameKind {
    Head,
    Bitmap,
    Collision,
    Leaf,
}

#[derive(Clone, Copy)]
struct FragmentHamtFrame {
    root: ResolvedFragmentRoot,
    kind: FragmentHamtFrameKind,
    next: usize,
}

/// Semantic iteration over sealed typed HAMT nodes. Private links remain
/// private throughout traversal; only leaf key and value fields become terms.
struct FragmentHamtPairs {
    frames: [Option<FragmentHamtFrame>; 18],
    depth: usize,
    pair_count: usize,
    emitted: usize,
}

impl FragmentHamtPairs {
    fn new(
        backing: &FragmentBackingV1,
        head: ResolvedFragmentRoot,
    ) -> Result<Self, FragmentProjectionRejection> {
        if head.shape() != FragmentObjectShape::HamtMap
            || backing.is_private_map_allocation(head)?
        {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        let words = backing.detach_object_words(head)?;
        let Some(DecodedFragmentStorageWord::Header(header)) =
            words.first().and_then(|word| word.decode().ok())
        else {
            return Err(FragmentProjectionRejection::MalformedObject);
        };
        let bitmap = words
            .get(1)
            .and_then(|word| u16::try_from(word.scalar_payload_bits()).ok())
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        let pair_count = words
            .get(2)
            .and_then(|word| usize::try_from(word.scalar_payload_bits()).ok())
            .ok_or(FragmentProjectionRejection::MalformedObject)?;
        if header.kind() != ObjectKind::HamtMap
            || pair_count == 0
            || usize::try_from(header.payload_words()).ok() != Some(words.len() - 1)
            || words.len() != bitmap.count_ones() as usize + 3
        {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        let mut frames = [None; 18];
        frames[0] = Some(FragmentHamtFrame {
            root: head,
            kind: FragmentHamtFrameKind::Head,
            next: 3,
        });
        Ok(Self {
            frames,
            depth: 1,
            pair_count,
            emitted: 0,
        })
    }

    fn pair_count(&self) -> usize {
        self.pair_count
    }

    fn next_pair(
        &mut self,
        backing: &FragmentBackingV1,
    ) -> Result<Option<(FragmentStorageWord, FragmentStorageWord)>, FragmentProjectionRejection>
    {
        while self.depth != 0 {
            let frame = self.frames[self.depth - 1]
                .as_mut()
                .ok_or(FragmentProjectionRejection::MalformedObject)?;
            let words = backing.detach_object_words(frame.root)?;
            if matches!(frame.kind, FragmentHamtFrameKind::Leaf) {
                self.depth -= 1;
                self.frames[self.depth] = None;
                if words.len() != 2 || self.emitted >= self.pair_count {
                    return Err(FragmentProjectionRejection::MalformedObject);
                }
                for word in words {
                    match word
                        .decode()
                        .map_err(|_| FragmentProjectionRejection::MalformedObject)?
                    {
                        DecodedFragmentStorageWord::Small(_)
                        | DecodedFragmentStorageWord::Atom(_)
                        | DecodedFragmentStorageWord::Nil
                        | DecodedFragmentStorageWord::EmptyTuple => {}
                        DecodedFragmentStorageWord::Local(reference) => {
                            let value = backing.resolve_reference(reference)?;
                            if backing.is_private_map_allocation(value)? {
                                return Err(FragmentProjectionRejection::MalformedObject);
                            }
                        }
                        DecodedFragmentStorageWord::Header(_) => {
                            return Err(FragmentProjectionRejection::MalformedObject);
                        }
                    }
                }
                self.emitted += 1;
                return Ok(Some((words[0], words[1])));
            }
            if frame.next == words.len() {
                self.depth -= 1;
                self.frames[self.depth] = None;
                continue;
            }
            let word = *words
                .get(frame.next)
                .ok_or(FragmentProjectionRejection::MalformedObject)?;
            frame.next += 1;
            let DecodedFragmentStorageWord::Local(reference) = word
                .decode()
                .map_err(|_| FragmentProjectionRejection::MalformedObject)?
            else {
                return Err(FragmentProjectionRejection::MalformedObject);
            };
            let child = backing.resolve_reference(reference)?;
            if !backing.is_private_map_allocation(child)? {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            let child_words = backing.detach_object_words(child)?;
            let kind = match child.shape() {
                FragmentObjectShape::Cons if reference.kind() == FragmentReferenceKind::Cons => {
                    if child_words.len() != 2 {
                        return Err(FragmentProjectionRejection::MalformedObject);
                    }
                    FragmentHamtFrameKind::Leaf
                }
                FragmentObjectShape::Tuple if reference.kind() == FragmentReferenceKind::Boxed => {
                    let Some(DecodedFragmentStorageWord::Header(header)) =
                        child_words.first().and_then(|word| word.decode().ok())
                    else {
                        return Err(FragmentProjectionRejection::MalformedObject);
                    };
                    if header.kind() != ObjectKind::Tuple
                        || child_words.len() < 3
                        || usize::try_from(header.payload_words()).ok()
                            != Some(child_words.len() - 1)
                    {
                        return Err(FragmentProjectionRejection::MalformedObject);
                    }
                    FragmentHamtFrameKind::Collision
                }
                FragmentObjectShape::HamtMap
                    if reference.kind() == FragmentReferenceKind::Boxed =>
                {
                    let Some(DecodedFragmentStorageWord::Header(header)) =
                        child_words.first().and_then(|word| word.decode().ok())
                    else {
                        return Err(FragmentProjectionRejection::MalformedObject);
                    };
                    let bitmap = child_words
                        .get(1)
                        .and_then(|word| u16::try_from(word.scalar_payload_bits()).ok())
                        .ok_or(FragmentProjectionRejection::MalformedObject)?;
                    if header.kind() != ObjectKind::HamtMap
                        || usize::try_from(header.payload_words()).ok()
                            != Some(child_words.len() - 1)
                        || child_words.len() != bitmap.count_ones() as usize + 2
                    {
                        return Err(FragmentProjectionRejection::MalformedObject);
                    }
                    FragmentHamtFrameKind::Bitmap
                }
                _ => return Err(FragmentProjectionRejection::MalformedObject),
            };
            if matches!(frame.kind, FragmentHamtFrameKind::Collision)
                && !matches!(kind, FragmentHamtFrameKind::Leaf)
            {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            if self.depth == self.frames.len() {
                return Err(FragmentProjectionRejection::MalformedObject);
            }
            self.frames[self.depth] = Some(FragmentHamtFrame {
                root: child,
                kind,
                next: match kind {
                    FragmentHamtFrameKind::Head => 3,
                    FragmentHamtFrameKind::Bitmap => 2,
                    FragmentHamtFrameKind::Collision => 1,
                    FragmentHamtFrameKind::Leaf => 0,
                },
            });
            self.depth += 1;
        }
        if self.emitted != self.pair_count {
            return Err(FragmentProjectionRejection::MalformedObject);
        }
        Ok(None)
    }
}

enum VisitWork {
    Node(PortableNode),
    End,
}

enum BoundedVisitWork {
    Node(PortableNode),
    FragmentChildren {
        owner: SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
        next: usize,
        count: usize,
    },
    FragmentMapPairs {
        owner: SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
        next: usize,
        count: usize,
    },
    FragmentHamtPairs {
        owner: SharedFragmentRoot,
        cursor: FragmentHamtPairs,
    },
    StoreMapPairs {
        store: Arc<PersistentMapStore>,
        checkpoint: PersistentMapSnapshotCheckpoint,
    },
    BigIntLimbs {
        owner: SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
        next: usize,
        count: usize,
    },
    BinaryChunks {
        owner: SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
        next_bit: u64,
        bit_len: u64,
    },
    NativeRecordFields {
        owner: SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
        next: usize,
        count: usize,
    },
    NativeRecordValues {
        owner: SharedFragmentRoot,
        resolved: ResolvedFragmentRoot,
        remaining: usize,
        scan: usize,
        count: usize,
        after: Option<(u32, usize)>,
        best: Option<(u32, usize)>,
    },
    EndBigInt,
    EndBinary,
    End,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnedTermVisitPurpose {
    Serialization,
    TypedDecode,
    Diagnostic,
    MemoryMeasurement,
}

/// Opaque source-retaining cursor for one bounded semantic projection.
///
/// The cursor owns the sole caller-supplied [`OwnedTerm`] throughout every
/// pending, capacity, ready, and failure outcome. Internal root clones are
/// transient traversal edges only. [`Self::into_source`] returns the exact
/// retained source after a terminal outcome.
#[doc(hidden)]
pub struct OwnedTermVisitCursor {
    source: OwnedTerm,
    work: Vec<BoundedVisitWork>,
    deferred_magic: Option<Vec<DeferredMagicReferenceSave>>,
    current_node: Option<PendingOwnedTermNode>,
    purpose: OwnedTermVisitPurpose,
    native_record_atom_index_order: bool,
    started: bool,
    terminal: bool,
}

#[derive(Clone, Copy)]
struct PendingOwnedTermNode {
    work_len: usize,
    deferred_magic_len: Option<usize>,
}

fn bounded_event_is_term_root(event: &OwnedTermBoundedVisitEvent) -> bool {
    matches!(
        event,
        OwnedTermBoundedVisitEvent::Resource
            | OwnedTermBoundedVisitEvent::Small(_)
            | OwnedTermBoundedVisitEvent::Atom(_)
            | OwnedTermBoundedVisitEvent::Nil
            | OwnedTermBoundedVisitEvent::Float(_)
            | OwnedTermBoundedVisitEvent::Reference(_)
            | OwnedTermBoundedVisitEvent::Port(_)
            | OwnedTermBoundedVisitEvent::Pid(_)
            | OwnedTermBoundedVisitEvent::BeginBinary { .. }
            | OwnedTermBoundedVisitEvent::BeginTuple { .. }
            | OwnedTermBoundedVisitEvent::BeginCons
            | OwnedTermBoundedVisitEvent::BeginMap { .. }
            | OwnedTermBoundedVisitEvent::BeginFun(_)
            | OwnedTermBoundedVisitEvent::BeginNativeRecord { .. }
            | OwnedTermBoundedVisitEvent::BeginBigInt { .. }
    )
}

fn projection<VisitorError>(_: impl Sized) -> OwnedTermVisitFailure<VisitorError> {
    OwnedTermVisitFailure::Projection
}

fn emit<V: OwnedTermVisitor>(
    visitor: &mut V,
    event: OwnedTermVisitEvent,
) -> Result<(), OwnedTermVisitFailure<V::Error>> {
    visitor.visit(event).map_err(OwnedTermVisitFailure::Visitor)
}

fn inline_event(value: PortableImmediate) -> OwnedTermVisitEvent {
    if let Some(small) = value.as_small() {
        OwnedTermVisitEvent::Small(small)
    } else if let Some(atom) = value.as_atom() {
        OwnedTermVisitEvent::Atom(atom.clone())
    } else if value.is_empty_tuple() {
        OwnedTermVisitEvent::BeginTuple { arity: 0 }
    } else {
        debug_assert!(value.is_nil());
        OwnedTermVisitEvent::Nil
    }
}

fn node_from_word<VisitorError>(
    owner: &SharedFragmentRoot,
    backing: &super::FragmentBackingV1,
    word: FragmentStorageWord,
) -> Result<PortableNode, OwnedTermVisitFailure<VisitorError>> {
    match word.decode().map_err(projection)? {
        DecodedFragmentStorageWord::Small(value) => PortableImmediate::small(value)
            .map(PortableNode::Inline)
            .map_err(projection),
        DecodedFragmentStorageWord::Atom(index) => {
            let atom = crate::atom_registry::resolve(index)
                .ok_or(OwnedTermVisitFailure::Projection)?
                .atom_index()
                .atom()
                .clone();
            Ok(PortableNode::Inline(PortableImmediate::atom(atom)))
        }
        DecodedFragmentStorageWord::EmptyTuple => {
            Ok(PortableNode::Inline(PortableImmediate::empty_tuple()))
        }
        DecodedFragmentStorageWord::Nil => Ok(PortableNode::Inline(PortableImmediate::nil())),
        DecodedFragmentStorageWord::Local(reference) => {
            let resolved = backing.resolve_reference(reference).map_err(projection)?;
            if backing
                .is_private_map_allocation(resolved)
                .map_err(projection)?
            {
                return Err(OwnedTermVisitFailure::PrivateTerm);
            }
            Ok(PortableNode::Fragment {
                owner: owner.clone(),
                resolved,
            })
        }
        DecodedFragmentStorageWord::Header(_) => Err(OwnedTermVisitFailure::Projection),
    }
}

fn map_pair_node<VisitorError>(
    root: PersistentMapPairRoot,
) -> Result<PortableNode, OwnedTermVisitFailure<VisitorError>> {
    Ok(match root {
        PersistentMapPairRoot::Inline(value) => PortableNode::Inline(value),
        PersistentMapPairRoot::Fragment(root) => {
            let resolved = root.resolve().map_err(projection)?;
            PortableNode::Fragment {
                owner: root,
                resolved,
            }
        }
        PersistentMapPairRoot::NestedMap(edge) => PortableNode::Store(edge.into_map_pair_store()),
    })
}

enum SelectedOwnedTermRole {
    Root,
    Inline(PortableImmediate),
    Fragment(SharedFragmentRoot),
    Store(PersistentNestedStoreEdge),
}

fn role_projection_rejection<VisitorError>(
    rejection: OwnedTermVisitFailure<VisitorError>,
) -> OwnedTermRoleSelectionRejection {
    match rejection {
        OwnedTermVisitFailure::Storage => OwnedTermRoleSelectionRejection::Storage,
        OwnedTermVisitFailure::Projection
        | OwnedTermVisitFailure::Resource
        | OwnedTermVisitFailure::PrivateTerm
        | OwnedTermVisitFailure::MagicReferenceSave(_) => {
            OwnedTermRoleSelectionRejection::Projection
        }
        OwnedTermVisitFailure::Visitor(_) => OwnedTermRoleSelectionRejection::Projection,
    }
}

fn terminal_owned_term_role(
    node: PortableNode,
) -> Result<SelectedOwnedTermRole, OwnedTermRoleSelectionRejection> {
    match node {
        PortableNode::Inline(value) => Ok(SelectedOwnedTermRole::Inline(value)),
        PortableNode::Fragment { owner, resolved }
            if resolved.shape() == FragmentObjectShape::HamtMap =>
        {
            let store = owner
                .clone_persistent_map_for_portable(resolved)
                .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?;
            match store {
                Some(store) => Ok(SelectedOwnedTermRole::Store(
                    PersistentNestedStoreEdge::from_shared(store),
                )),
                None => Ok(SelectedOwnedTermRole::Fragment(owner)),
            }
        }
        PortableNode::Fragment { owner, .. } => Ok(SelectedOwnedTermRole::Fragment(owner)),
        PortableNode::Store(store) => Ok(SelectedOwnedTermRole::Store(
            PersistentNestedStoreEdge::from_shared(store),
        )),
    }
}

fn select_owned_term_role(
    source: &OwnedTerm,
    path: &OwnedTermRolePath,
) -> Result<SelectedOwnedTermRole, OwnedTermRoleSelectionRejection> {
    if path.steps.is_empty() {
        return Ok(SelectedOwnedTermRole::Root);
    }
    let root = source
        .storage
        .fragment_root()
        .ok_or(OwnedTermRoleSelectionRejection::InvalidPath)?;
    let mut current = PortableNode::Fragment {
        owner: root.clone(),
        resolved: root
            .resolve()
            .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?,
    };

    for step in path.steps.iter().copied() {
        let PortableNode::Fragment { owner, resolved } = current else {
            return Err(match current {
                PortableNode::Store(_) => OwnedTermRoleSelectionRejection::CrossBacking,
                PortableNode::Inline(_) | PortableNode::Fragment { .. } => {
                    OwnedTermRoleSelectionRejection::InvalidPath
                }
            });
        };
        current = {
            let (backing, projected) = owner
                .projection()
                .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?;
            if projected != resolved {
                return Err(OwnedTermRoleSelectionRejection::Projection);
            }
            let word = match step {
                OwnedTermRolePathStep::TupleField(index) => {
                    if resolved.shape() != FragmentObjectShape::Tuple {
                        return Err(OwnedTermRoleSelectionRejection::InvalidPath);
                    }
                    backing
                        .object_fields(resolved)
                        .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?
                        .get(index)
                        .copied()
                        .ok_or(OwnedTermRoleSelectionRejection::InvalidPath)?
                }
                OwnedTermRolePathStep::ConsHead | OwnedTermRolePathStep::ConsTail => {
                    if resolved.shape() != FragmentObjectShape::Cons {
                        return Err(OwnedTermRoleSelectionRejection::InvalidPath);
                    }
                    let fields = backing
                        .object_fields(resolved)
                        .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?;
                    let [head, tail] = fields else {
                        return Err(OwnedTermRoleSelectionRejection::Projection);
                    };
                    match step {
                        OwnedTermRolePathStep::ConsHead => *head,
                        OwnedTermRolePathStep::ConsTail => *tail,
                        _ => unreachable!(),
                    }
                }
                OwnedTermRolePathStep::MapKey(index) | OwnedTermRolePathStep::MapValue(index) => {
                    let (key, value) = match resolved.shape() {
                        FragmentObjectShape::FlatMap => backing
                            .structural_map_projection(resolved)
                            .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?
                            .pair(index)
                            .ok_or(OwnedTermRoleSelectionRejection::InvalidPath)?,
                        FragmentObjectShape::HamtMap => {
                            if owner
                                .clone_persistent_map_for_portable(resolved)
                                .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?
                                .is_some()
                            {
                                return Err(OwnedTermRoleSelectionRejection::CrossBacking);
                            }
                            let mut cursor = FragmentHamtPairs::new(backing, resolved)
                                .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?;
                            if index >= cursor.pair_count() {
                                return Err(OwnedTermRoleSelectionRejection::InvalidPath);
                            }
                            let mut pair = None;
                            for _ in 0..=index {
                                pair = cursor
                                    .next_pair(backing)
                                    .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?;
                            }
                            pair.ok_or(OwnedTermRoleSelectionRejection::Projection)?
                        }
                        _ => return Err(OwnedTermRoleSelectionRejection::InvalidPath),
                    };
                    match step {
                        OwnedTermRolePathStep::MapKey(_) => key,
                        OwnedTermRolePathStep::MapValue(_) => value,
                        _ => unreachable!(),
                    }
                }
                OwnedTermRolePathStep::FunEnv(index) => {
                    if resolved.shape() != FragmentObjectShape::Fun {
                        return Err(OwnedTermRoleSelectionRejection::InvalidPath);
                    }
                    backing
                        .fun_projection(resolved)
                        .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?
                        .env
                        .get(index)
                        .copied()
                        .ok_or(OwnedTermRoleSelectionRejection::InvalidPath)?
                }
                OwnedTermRolePathStep::NativeRecordField(index) => {
                    if resolved.shape() != FragmentObjectShape::NativeRecord {
                        return Err(OwnedTermRoleSelectionRejection::InvalidPath);
                    }
                    backing
                        .native_record_projection(resolved)
                        .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?
                        .values
                        .get(index)
                        .copied()
                        .ok_or(OwnedTermRoleSelectionRejection::InvalidPath)?
                }
            };
            match node_from_word::<()>(&owner, backing, word).map_err(role_projection_rejection)? {
                PortableNode::Fragment { owner, resolved } => PortableNode::Fragment {
                    owner: owner
                        .select_internal_root(resolved)
                        .map_err(|_| OwnedTermRoleSelectionRejection::Projection)?,
                    resolved,
                },
                node => node,
            }
        };
    }

    terminal_owned_term_role(current)
}

fn binary_bytes<VisitorError>(
    view: super::fragment_lifecycle::JoinedFragmentBinarySemanticView<'_>,
) -> Result<(Vec<u8>, u8), OwnedTermVisitFailure<VisitorError>> {
    let bit_len = view.bit_len();
    let byte_len =
        usize::try_from(bit_len.div_ceil(8)).map_err(|_| OwnedTermVisitFailure::Storage)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len)
        .map_err(|_| OwnedTermVisitFailure::Storage)?;
    bytes.resize(byte_len, 0);
    let mut start = 0_u64;
    while start < bit_len {
        let (bits, width) = view
            .chunk_bits(start)
            .ok_or(OwnedTermVisitFailure::Projection)?;
        let chunk = bits.to_be_bytes();
        let count = usize::from(width).div_ceil(8);
        let offset = usize::try_from(start / 8).map_err(|_| OwnedTermVisitFailure::Storage)?;
        bytes
            .get_mut(offset..offset + count)
            .ok_or(OwnedTermVisitFailure::Projection)?
            .copy_from_slice(&chunk[..count]);
        start = start
            .checked_add(u64::from(width))
            .ok_or(OwnedTermVisitFailure::Projection)?;
    }
    let tail_bits = u8::try_from(bit_len % 8).expect("the remainder is below eight");
    Ok((bytes, tail_bits))
}

impl OwnedTermVisitCursor {
    /// Retain one owned source without projecting it or allocating work
    /// storage.
    #[must_use]
    pub fn new(source: OwnedTerm) -> Self {
        Self {
            source,
            work: Vec::new(),
            deferred_magic: None,
            current_node: None,
            purpose: OwnedTermVisitPurpose::Serialization,
            native_record_atom_index_order: false,
            started: false,
            terminal: false,
        }
    }

    /// Retain MagicRef recovery publications until the caller commits them.
    #[must_use]
    pub fn new_with_deferred_magic(source: OwnedTerm) -> Self {
        Self {
            source,
            work: Vec::new(),
            deferred_magic: Some(Vec::new()),
            current_node: None,
            purpose: OwnedTermVisitPurpose::Serialization,
            native_record_atom_index_order: false,
            started: false,
            terminal: false,
        }
    }

    /// Retain one owned source for side-effect-free diagnostic observation.
    ///
    /// MagicRef nodes remain ordinary reference leaves, but their weak
    /// recovery hooks are neither published nor retained because observation
    /// does not export the identity into another owner. Binary nodes emit
    /// their owner descriptor and balanced boundary without scanning content
    /// chunks. Resource leaves validate their manifest owner and emit an
    /// opaque event without cloning or closing the retained handle.
    #[must_use]
    pub fn new_for_diagnostic_observation(source: OwnedTerm) -> Self {
        Self {
            source,
            work: Vec::new(),
            deferred_magic: None,
            current_node: None,
            purpose: OwnedTermVisitPurpose::Diagnostic,
            native_record_atom_index_order: false,
            started: false,
            terminal: false,
        }
    }

    /// Retain one source for typed decoding, including qualified resources.
    ///
    /// Unlike portable serialization, typed decoding may emit a Resource
    /// leaf. MagicRef identities retain the ordinary serialization recovery
    /// behavior because a decoded identity may be encoded again later.
    #[must_use]
    pub fn new_for_typed_decode(source: OwnedTerm) -> Self {
        Self {
            purpose: OwnedTermVisitPurpose::TypedDecode,
            deferred_magic: Some(Vec::new()),
            ..Self::new(source)
        }
    }

    /// Observe retained leaves without publishing MagicRef recovery hooks.
    ///
    /// Unlike ownership-only diagnostics, measurement still advances binary
    /// content chunks with the ordinary bounded work charges.
    #[must_use]
    pub fn new_for_memory_measurement(source: OwnedTerm) -> Self {
        Self {
            purpose: OwnedTermVisitPurpose::MemoryMeasurement,
            ..Self::new(source)
        }
    }

    /// Retain one source for portable hashing in OTP native-record value
    /// order.
    ///
    /// Ordinary serialization cursors keep definition-order children. This
    /// purpose cursor emits native-record value announcements and children in
    /// ascending atom-table-index order, retaining definition ordinals for
    /// equal-index occurrences, without buffering source terms.
    #[must_use]
    pub(crate) fn new_for_portable_hash(source: OwnedTerm) -> Self {
        Self {
            source,
            work: Vec::new(),
            deferred_magic: None,
            current_node: None,
            purpose: OwnedTermVisitPurpose::Serialization,
            native_record_atom_index_order: true,
            started: false,
            terminal: false,
        }
    }

    /// Grow the host-only work stack between source-read continuations.
    ///
    /// This method never projects or borrows the retained term graph.
    ///
    /// # Errors
    ///
    /// Returns `Terminal` after cursor completion or failure, `CapacityShrink`
    /// when required capacity is below live work, or `Storage` on allocation failure.
    pub fn reserve_work_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), OwnedTermVisitCursorCapacityRejection> {
        if self.terminal {
            return Err(OwnedTermVisitCursorCapacityRejection::Terminal);
        }
        if required < self.work.len() {
            return Err(OwnedTermVisitCursorCapacityRejection::CapacityShrink);
        }
        if self.work.capacity() >= required {
            return Ok(());
        }
        self.work
            .try_reserve_exact(required - self.work.len())
            .map_err(|_| OwnedTermVisitCursorCapacityRejection::Storage)
    }

    /// Discard descendants and deferred identity publication for the exact
    /// term most recently emitted by this cursor.
    ///
    /// This lets a pull consumer inspect one event before deciding to skip
    /// its value. It does not advance the source cursor or visit descendants.
    #[doc(hidden)]
    pub fn discard_current_node_subtree(&mut self) -> bool {
        let Some(current) = self.current_node.take() else {
            return false;
        };
        self.work.truncate(current.work_len);
        if let (Some(deferred), Some(len)) =
            (self.deferred_magic.as_mut(), current.deferred_magic_len)
        {
            deferred.truncate(len);
        }
        true
    }

    /// Recover the exact retained source after completion or rejection.
    pub fn into_source(self) -> OwnedTerm {
        self.source
    }

    /// Borrow the exact retained source for a purpose-specific root probe.
    #[doc(hidden)]
    pub fn source(&self) -> &OwnedTerm {
        &self.source
    }

    /// Recover the exact source and every unpublished MagicRef save token.
    ///
    /// The returned tokens have not called their hooks. The caller publishes
    /// them only after all other fallible frame preparation and admission.
    pub fn into_source_and_deferred_magic(self) -> (OwnedTerm, Vec<DeferredMagicReferenceSave>) {
        (self.source, self.deferred_magic.unwrap_or_default())
    }

    /// Advance one serialization-complete projection under a positive work
    /// budget.
    ///
    /// Every emitted scalar chunk, compound edge, persistent-map cursor step,
    /// and internal representation redirect charges one work unit. A capacity
    /// outcome leaves the current task unchanged. A failure is terminal but
    /// preserves the exact source for [`Self::into_source`].
    ///
    /// # Errors
    ///
    /// Returns the visitor failure or a source projection, storage, or bounded
    /// representation rejection. Failure retains its work charge and exact source.
    ///
    /// # Panics
    ///
    /// Panics if a compound source has lost its retained Fragment root.
    pub fn resume<V: OwnedTermBoundedVisitor>(
        &mut self,
        visitor: &mut V,
        work_budget: usize,
    ) -> Result<OwnedTermVisitCursorProgress, OwnedTermVisitCursorFailure<V::Error>> {
        macro_rules! fail {
            ($rejection:expr, $charged:expr) => {{
                self.terminal = true;
                return Err(OwnedTermVisitCursorFailure {
                    rejection: $rejection,
                    work_charged: $charged,
                });
            }};
        }
        macro_rules! require_slots {
            ($required:expr, $restore:expr, $charged:expr) => {{
                let required = $required;
                if self.work.capacity() < required {
                    self.work.push($restore);
                    return Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                        work_charged: $charged,
                        required,
                    });
                }
            }};
        }

        if self.terminal {
            return Err(OwnedTermVisitCursorFailure {
                rejection: OwnedTermVisitCursorRejection::Terminal,
                work_charged: 0,
            });
        }
        self.current_node = None;
        if work_budget == 0 {
            fail!(OwnedTermVisitCursorRejection::EmptyWorkBudget, 0);
        }
        if !self.started {
            if self.work.capacity() < 1 {
                return Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                    work_charged: 0,
                    required: 1,
                });
            }
            let first = match &self.source.storage {
                OwnedTermStorage::Inline(value) => PortableNode::Inline(value.clone()),
                OwnedTermStorage::FragmentRoot(_) | OwnedTermStorage::PersistentTermValue(_) => {
                    let owner = self
                        .source
                        .storage
                        .fragment_root()
                        .expect("a compound value retains its original physical root")
                        .clone();
                    let resolved = match owner.resolve() {
                        Ok(resolved) => resolved,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, 0),
                    };
                    PortableNode::Fragment { owner, resolved }
                }
                OwnedTermStorage::PersistentMap(edge) => {
                    PortableNode::Store(edge.clone_for_root().into_map_pair_store())
                }
            };
            self.work.push(BoundedVisitWork::Node(first));
            self.started = true;
        }

        let mut work_charged = 0;
        while work_charged < work_budget {
            let Some(task) = self.work.pop() else {
                self.terminal = true;
                return Ok(OwnedTermVisitCursorProgress::Ready { work_charged });
            };
            let subtree_base = self.work.len();
            let event_magic_base = self.deferred_magic.as_ref().map(Vec::len);
            macro_rules! emit {
                ($event:expr, $charged:ident) => {{
                    let event = $event;
                    let is_term_root = bounded_event_is_term_root(&event);
                    match visitor.visit_with_control(event) {
                        Ok(OwnedTermVisitControl::Continue) => {}
                        Ok(OwnedTermVisitControl::SkipCurrentSubtree) => {
                            self.work.truncate(subtree_base);
                            if is_term_root && !visitor.retain_owned_nodes() {
                                if let (Some(deferred), Some(len)) =
                                    (self.deferred_magic.as_mut(), event_magic_base)
                                {
                                    deferred.truncate(len);
                                }
                            }
                        }
                        Err(error) => {
                            fail!(OwnedTermVisitCursorRejection::Visitor(error), $charged);
                        }
                    }
                    self.current_node = is_term_root.then_some(PendingOwnedTermNode {
                        work_len: subtree_base,
                        deferred_magic_len: event_magic_base,
                    });
                    $charged += 1;
                }};
            }
            match task {
                BoundedVisitWork::End => {
                    emit!(OwnedTermBoundedVisitEvent::End, work_charged);
                }
                BoundedVisitWork::EndBigInt => {
                    emit!(OwnedTermBoundedVisitEvent::EndBigInt, work_charged);
                }
                BoundedVisitWork::EndBinary => {
                    emit!(OwnedTermBoundedVisitEvent::EndBinary, work_charged);
                }
                BoundedVisitWork::Node(PortableNode::Inline(value)) => {
                    if visitor.retain_owned_nodes() {
                        let owned = OwnedTerm {
                            storage: OwnedTermStorage::Inline(value.clone()),
                        };
                        if let Err(error) = visitor.visit_owned_node(OwnedTermNodeSource(
                            OwnedTermNodeSourceStorage::Owned(owned),
                        )) {
                            fail!(OwnedTermVisitCursorRejection::Visitor(error), work_charged);
                        }
                    }
                    let event = if let Some(small) = value.as_small() {
                        OwnedTermBoundedVisitEvent::Small(small)
                    } else if let Some(atom) = value.as_atom() {
                        OwnedTermBoundedVisitEvent::Atom(atom.clone())
                    } else if value.is_empty_tuple() {
                        require_slots!(
                            self.work.len() + 1,
                            BoundedVisitWork::Node(PortableNode::Inline(value)),
                            work_charged
                        );
                        self.work.push(BoundedVisitWork::End);
                        OwnedTermBoundedVisitEvent::BeginTuple { arity: 0 }
                    } else {
                        debug_assert!(value.is_nil());
                        OwnedTermBoundedVisitEvent::Nil
                    };
                    emit!(event, work_charged);
                }
                BoundedVisitWork::Node(PortableNode::Store(store)) => {
                    if visitor.retain_owned_nodes() {
                        let owned = OwnedTermNodeSource(OwnedTermNodeSourceStorage::Store(
                            Arc::clone(&store),
                        ));
                        if let Err(error) = visitor.visit_owned_node(owned) {
                            fail!(OwnedTermVisitCursorRejection::Visitor(error), work_charged);
                        }
                    }
                    let pair_count = store.len();
                    let additional = 1 + usize::from(pair_count != 0);
                    require_slots!(
                        self.work.len() + additional,
                        BoundedVisitWork::Node(PortableNode::Store(store.clone())),
                        work_charged
                    );
                    self.work.push(BoundedVisitWork::End);
                    if pair_count != 0 {
                        self.work.push(BoundedVisitWork::StoreMapPairs {
                            store,
                            checkpoint: PersistentMapSnapshotCheckpoint::Initial,
                        });
                    }
                    emit!(
                        OwnedTermBoundedVisitEvent::BeginMap { pair_count },
                        work_charged
                    );
                }
                BoundedVisitWork::Node(PortableNode::Fragment { owner, resolved }) => {
                    if visitor.retain_owned_nodes() {
                        let root = match owner.select_internal_root(resolved) {
                            Ok(root) => root,
                            Err(_) => {
                                fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                            }
                        };
                        let owned = OwnedTerm {
                            storage: OwnedTermStorage::FragmentRoot(root),
                        };
                        if let Err(error) = visitor.visit_owned_node(OwnedTermNodeSource(
                            OwnedTermNodeSourceStorage::Owned(owned),
                        )) {
                            fail!(OwnedTermVisitCursorRejection::Visitor(error), work_charged);
                        }
                    }
                    let (backing, _) = match owner.projection() {
                        Ok(projection) => projection,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    match resolved.shape() {
                        FragmentObjectShape::Tuple => {
                            let count = match backing.object_fields(resolved) {
                                Ok(fields) => fields.len(),
                                Err(_) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            };
                            let additional = 1 + usize::from(count != 0);
                            require_slots!(
                                self.work.len() + additional,
                                BoundedVisitWork::Node(PortableNode::Fragment { owner, resolved }),
                                work_charged
                            );
                            self.work.push(BoundedVisitWork::End);
                            if count != 0 {
                                self.work.push(BoundedVisitWork::FragmentChildren {
                                    owner,
                                    resolved,
                                    next: 0,
                                    count,
                                });
                            }
                            emit!(
                                OwnedTermBoundedVisitEvent::BeginTuple { arity: count },
                                work_charged
                            );
                        }
                        FragmentObjectShape::Cons => {
                            let valid = matches!(backing.object_fields(resolved), Ok([_, _]));
                            if !valid {
                                fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                            }
                            require_slots!(
                                self.work.len() + 2,
                                BoundedVisitWork::Node(PortableNode::Fragment {
                                    owner: owner.clone(),
                                    resolved,
                                }),
                                work_charged
                            );
                            self.work.push(BoundedVisitWork::End);
                            self.work.push(BoundedVisitWork::FragmentChildren {
                                owner,
                                resolved,
                                next: 0,
                                count: 2,
                            });
                            emit!(OwnedTermBoundedVisitEvent::BeginCons, work_charged);
                        }
                        FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                            match backing.numeric_projection(resolved) {
                                Ok(super::structural_fragment::FragmentNumericProjection::FloatBits(
                                    bits,
                                )) => emit!(
                                    OwnedTermBoundedVisitEvent::Float(f64::from_bits(bits)),
                                    work_charged
                                ),
                                Ok(super::structural_fragment::FragmentNumericProjection::BigInt {
                                    sign,
                                    limbs,
                                }) => {
                                    let count = limbs.len();
                                    let additional = 1 + usize::from(count != 0);
                                    require_slots!(
                                        self.work.len() + additional,
                                        BoundedVisitWork::Node(PortableNode::Fragment {
                                            owner: owner.clone(),
                                            resolved,
                                        }),
                                        work_charged
                                    );
                                    self.work.push(BoundedVisitWork::EndBigInt);
                                    if count != 0 {
                                        self.work.push(BoundedVisitWork::BigIntLimbs {
                                            owner,
                                            resolved,
                                            next: 0,
                                            count,
                                        });
                                    }
                                    emit!(
                                        OwnedTermBoundedVisitEvent::BeginBigInt {
                                            sign,
                                            limb_count: count,
                                        },
                                        work_charged
                                    );
                                }
                                Err(_) => fail!(
                                    OwnedTermVisitCursorRejection::Projection,
                                    work_charged
                                ),
                            }
                        }
                        shape @ (FragmentObjectShape::Ref
                        | FragmentObjectShape::Port
                        | FragmentObjectShape::Pid) => {
                            let identity = if let Some(external) = match owner
                                .clone_external_identity_for_portable(resolved)
                            {
                                Ok(value) => value,
                                Err(_) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            } {
                                match external {
                                    B5ExternalIdentityHandoff::Ref(value) => {
                                        OwnedTermBoundedVisitEvent::Reference(value)
                                    }
                                    B5ExternalIdentityHandoff::Port(value) => {
                                        OwnedTermBoundedVisitEvent::Port(value)
                                    }
                                    B5ExternalIdentityHandoff::Pid(value) => {
                                        OwnedTermBoundedVisitEvent::Pid(value)
                                    }
                                }
                            } else {
                                match match backing.identity_projection(resolved) {
                                    Ok(value) => value,
                                    Err(_) => fail!(
                                        OwnedTermVisitCursorRejection::Projection,
                                        work_charged
                                    ),
                                }
                                .materialize(owner.vm())
                                {
                                    LocalIdentityMaterialization::Ref(value) => {
                                        OwnedTermBoundedVisitEvent::Reference(value)
                                    }
                                    LocalIdentityMaterialization::Port(value) => {
                                        OwnedTermBoundedVisitEvent::Port(value)
                                    }
                                    LocalIdentityMaterialization::Pid(value) => {
                                        OwnedTermBoundedVisitEvent::Pid(value)
                                    }
                                }
                            };
                            let correct = matches!(
                                (&identity, shape),
                                (
                                    OwnedTermBoundedVisitEvent::Reference(_),
                                    FragmentObjectShape::Ref
                                ) | (
                                    OwnedTermBoundedVisitEvent::Port(_),
                                    FragmentObjectShape::Port
                                ) | (OwnedTermBoundedVisitEvent::Pid(_), FragmentObjectShape::Pid)
                            );
                            if !correct {
                                fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                            }
                            emit!(identity, work_charged);
                        }
                        FragmentObjectShape::MagicRef => {
                            let magic = match owner.joined_magic_projection(resolved) {
                                Ok(value) => value,
                                Err(_) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            };
                            if !matches!(
                                self.purpose,
                                OwnedTermVisitPurpose::Serialization
                                    | OwnedTermVisitPurpose::TypedDecode
                            ) {
                                // An observation does not publish this identity
                                // into another owner, so no recovery edge is due.
                            } else if let Some(deferred) = self.deferred_magic.as_mut() {
                                if deferred.try_reserve(1).is_err() {
                                    fail!(OwnedTermVisitCursorRejection::Storage, work_charged);
                                }
                                deferred.push(DeferredMagicReferenceSave {
                                    reference: magic.identity.clone(),
                                    payload: magic.payload.clone(),
                                });
                            } else if let Err(error) = magic.payload.save_reference(magic.identity)
                            {
                                fail!(
                                    OwnedTermVisitCursorRejection::MagicReferenceSave(error),
                                    work_charged
                                );
                            }
                            emit!(
                                OwnedTermBoundedVisitEvent::Reference(magic.identity.clone()),
                                work_charged
                            );
                        }
                        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                            let (bit_len, refc_info, byte_aligned) = match owner
                                .joined_binary_observation(resolved)
                            {
                                Ok(observation) => observation,
                                Err(_) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            };
                            // The ETS binary diagnostic observes ownership,
                            // not contents. Preserve the balanced binary event
                            // boundary but do not walk every byte chunk merely
                            // to report one lease descriptor.
                            let visit_chunks =
                                bit_len != 0 && self.purpose != OwnedTermVisitPurpose::Diagnostic;
                            let additional = 1 + usize::from(visit_chunks);
                            require_slots!(
                                self.work.len() + additional,
                                BoundedVisitWork::Node(PortableNode::Fragment {
                                    owner: owner.clone(),
                                    resolved,
                                }),
                                work_charged
                            );
                            if visitor
                                .wants_retained_binary_with_source_geometry(byte_aligned, bit_len)
                            {
                                let range = match owner.retained_binary_range(resolved) {
                                    Ok(range) => range,
                                    Err(
                                        super::RegionSetTermBuildRejection::Allocation
                                        | super::RegionSetTermBuildRejection::Capacity,
                                    ) => {
                                        fail!(OwnedTermVisitCursorRejection::Storage, work_charged)
                                    }
                                    Err(_) => fail!(
                                        OwnedTermVisitCursorRejection::Projection,
                                        work_charged
                                    ),
                                };
                                match visitor
                                    .retain_binary_with_source_alignment(range, byte_aligned)
                                {
                                    Ok(true) => {
                                        work_charged += 1;
                                        continue;
                                    }
                                    Ok(false) => {}
                                    Err(error) => fail!(
                                        OwnedTermVisitCursorRejection::Visitor(error),
                                        work_charged
                                    ),
                                }
                            }
                            self.work.push(BoundedVisitWork::EndBinary);
                            if visit_chunks {
                                self.work.push(BoundedVisitWork::BinaryChunks {
                                    owner,
                                    resolved,
                                    next_bit: 0,
                                    bit_len,
                                });
                            }
                            emit!(
                                OwnedTermBoundedVisitEvent::BeginBinary { bit_len, refc_info },
                                work_charged
                            );
                        }
                        FragmentObjectShape::Fun => {
                            let fun = match backing.fun_projection(resolved) {
                                Ok(fun) => fun,
                                Err(_) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            };
                            let creator = match fun
                                .creator
                                .map(|payload| match payload.materialize(owner.vm()) {
                                    LocalIdentityMaterialization::Pid(pid) => Ok(pid),
                                    LocalIdentityMaterialization::Ref(_)
                                    | LocalIdentityMaterialization::Port(_) => Err(()),
                                })
                                .transpose()
                            {
                                Ok(creator) => creator,
                                Err(()) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            };
                            let count = fun.env.len();
                            let additional = 1 + usize::from(count != 0);
                            require_slots!(
                                self.work.len() + additional,
                                BoundedVisitWork::Node(PortableNode::Fragment {
                                    owner: owner.clone(),
                                    resolved,
                                }),
                                work_charged
                            );
                            let event = OwnedTermBoundedVisitEvent::BeginFun(OwnedTermFunHeader {
                                kind: fun.carrier.kind(),
                                module: fun.module.atom().clone(),
                                function: fun.function.atom().clone(),
                                arity: fun.arity,
                                fun_label: fun.fun_label,
                                index: fun.index,
                                old_index: fun.old_index,
                                old_uniq: fun.old_uniq,
                                new_uniq: fun.new_uniq,
                                creator,
                                env_len: count,
                            });
                            self.work.push(BoundedVisitWork::End);
                            if count != 0 {
                                self.work.push(BoundedVisitWork::FragmentChildren {
                                    owner,
                                    resolved,
                                    next: 0,
                                    count,
                                });
                            }
                            emit!(event, work_charged);
                        }
                        FragmentObjectShape::NativeRecord => {
                            let record = match backing.native_record_projection(resolved) {
                                Ok(record) => record,
                                Err(_) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            };
                            let count = record.field_count();
                            let additional = 1 + usize::from(count != 0)
                                * (1 + usize::from(self.native_record_atom_index_order));
                            require_slots!(
                                self.work.len() + additional,
                                BoundedVisitWork::Node(PortableNode::Fragment {
                                    owner: owner.clone(),
                                    resolved,
                                }),
                                work_charged
                            );
                            let event = OwnedTermBoundedVisitEvent::BeginNativeRecord {
                                module: record.module.atom().clone(),
                                name: record.name.atom().clone(),
                                is_exported: record.is_exported,
                                field_count: count,
                            };
                            self.work.push(BoundedVisitWork::End);
                            if count != 0 {
                                if self.native_record_atom_index_order {
                                    self.work.push(BoundedVisitWork::NativeRecordValues {
                                        owner: owner.clone(),
                                        resolved,
                                        remaining: count,
                                        scan: 0,
                                        count,
                                        after: None,
                                        best: None,
                                    });
                                } else {
                                    self.work.push(BoundedVisitWork::FragmentChildren {
                                        owner: owner.clone(),
                                        resolved,
                                        next: 0,
                                        count,
                                    });
                                }
                                self.work.push(BoundedVisitWork::NativeRecordFields {
                                    owner,
                                    resolved,
                                    next: 0,
                                    count,
                                });
                            }
                            emit!(event, work_charged);
                        }
                        FragmentObjectShape::FlatMap => {
                            let count = match backing.structural_map_projection(resolved) {
                                Ok(map) => map.pair_count(),
                                Err(_) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            };
                            let additional = 1 + usize::from(count != 0);
                            require_slots!(
                                self.work.len() + additional,
                                BoundedVisitWork::Node(PortableNode::Fragment {
                                    owner: owner.clone(),
                                    resolved,
                                }),
                                work_charged
                            );
                            self.work.push(BoundedVisitWork::End);
                            if count != 0 {
                                self.work.push(BoundedVisitWork::FragmentMapPairs {
                                    owner,
                                    resolved,
                                    next: 0,
                                    count,
                                });
                            }
                            emit!(
                                OwnedTermBoundedVisitEvent::BeginMap { pair_count: count },
                                work_charged
                            );
                        }
                        FragmentObjectShape::HamtMap => {
                            let store = match owner.clone_persistent_map_for_portable(resolved) {
                                Ok(store) => store,
                                Err(_) => {
                                    fail!(OwnedTermVisitCursorRejection::Projection, work_charged)
                                }
                            };
                            if let Some(store) = store {
                                require_slots!(
                                    self.work.len() + 1,
                                    BoundedVisitWork::Node(PortableNode::Fragment {
                                        owner: owner.clone(),
                                        resolved,
                                    }),
                                    work_charged
                                );
                                self.work
                                    .push(BoundedVisitWork::Node(PortableNode::Store(store)));
                                work_charged += 1;
                            } else {
                                let cursor = match FragmentHamtPairs::new(backing, resolved) {
                                    Ok(cursor) => cursor,
                                    Err(_) => fail!(
                                        OwnedTermVisitCursorRejection::Projection,
                                        work_charged
                                    ),
                                };
                                let count = cursor.pair_count();
                                let additional = 2;
                                require_slots!(
                                    self.work.len() + additional,
                                    BoundedVisitWork::Node(PortableNode::Fragment {
                                        owner: owner.clone(),
                                        resolved,
                                    }),
                                    work_charged
                                );
                                self.work.push(BoundedVisitWork::End);
                                self.work
                                    .push(BoundedVisitWork::FragmentHamtPairs { owner, cursor });
                                emit!(
                                    OwnedTermBoundedVisitEvent::BeginMap { pair_count: count },
                                    work_charged
                                );
                            }
                        }
                        FragmentObjectShape::Resource => {
                            if self.purpose == OwnedTermVisitPurpose::Serialization {
                                fail!(OwnedTermVisitCursorRejection::Resource, work_charged);
                            }
                            if owner.joined_resource_identity(resolved).is_err() {
                                fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                            }
                            emit!(OwnedTermBoundedVisitEvent::Resource, work_charged);
                        }
                    }
                }
                BoundedVisitWork::FragmentChildren {
                    owner,
                    resolved,
                    next,
                    count,
                } => {
                    if next >= count {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    }
                    let has_more = next + 1 < count;
                    let additional = 1 + usize::from(has_more);
                    require_slots!(
                        self.work.len() + additional,
                        BoundedVisitWork::FragmentChildren {
                            owner: owner.clone(),
                            resolved,
                            next,
                            count,
                        },
                        work_charged
                    );
                    let (backing, _) = match owner.projection() {
                        Ok(value) => value,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let word = match resolved.shape() {
                        FragmentObjectShape::Tuple | FragmentObjectShape::Cons => backing
                            .object_fields(resolved)
                            .ok()
                            .and_then(|fields| fields.get(next).copied()),
                        FragmentObjectShape::Fun => backing
                            .fun_projection(resolved)
                            .ok()
                            .and_then(|fun| fun.env.get(next).copied()),
                        FragmentObjectShape::NativeRecord => backing
                            .native_record_projection(resolved)
                            .ok()
                            .and_then(|record| record.value(next)),
                        _ => None,
                    };
                    let Some(word) = word else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    let node = match node_from_word::<()>(&owner, backing, word) {
                        Ok(node) => node,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    if has_more {
                        self.work.push(BoundedVisitWork::FragmentChildren {
                            owner,
                            resolved,
                            next: next + 1,
                            count,
                        });
                    }
                    self.work.push(BoundedVisitWork::Node(node));
                    work_charged += 1;
                }
                BoundedVisitWork::FragmentMapPairs {
                    owner,
                    resolved,
                    next,
                    count,
                } => {
                    if next >= count {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    }
                    let has_more = next + 1 < count;
                    let additional = 2 + usize::from(has_more);
                    require_slots!(
                        self.work.len() + additional,
                        BoundedVisitWork::FragmentMapPairs {
                            owner: owner.clone(),
                            resolved,
                            next,
                            count,
                        },
                        work_charged
                    );
                    let (backing, _) = match owner.projection() {
                        Ok(value) => value,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let Some((key, value)) = backing
                        .structural_map_projection(resolved)
                        .ok()
                        .and_then(|map| map.pair(next))
                    else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    let key = match node_from_word::<()>(&owner, backing, key) {
                        Ok(node) => node,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let value = match node_from_word::<()>(&owner, backing, value) {
                        Ok(node) => node,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    if has_more {
                        self.work.push(BoundedVisitWork::FragmentMapPairs {
                            owner,
                            resolved,
                            next: next + 1,
                            count,
                        });
                    }
                    self.work.push(BoundedVisitWork::Node(value));
                    self.work.push(BoundedVisitWork::Node(key));
                    work_charged += 1;
                }
                BoundedVisitWork::FragmentHamtPairs { owner, mut cursor } => {
                    let has_more = cursor.emitted + 1 < cursor.pair_count();
                    require_slots!(
                        self.work.len() + 2 + usize::from(has_more),
                        BoundedVisitWork::FragmentHamtPairs {
                            owner: owner.clone(),
                            cursor,
                        },
                        work_charged
                    );
                    let (backing, _) = match owner.projection() {
                        Ok(value) => value,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let Some((key, value)) = (match cursor.next_pair(backing) {
                        Ok(pair) => pair,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    }) else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    let key = match node_from_word::<()>(&owner, backing, key) {
                        Ok(node) => node,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let value = match node_from_word::<()>(&owner, backing, value) {
                        Ok(node) => node,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    if has_more {
                        self.work
                            .push(BoundedVisitWork::FragmentHamtPairs { owner, cursor });
                    } else if !matches!(cursor.next_pair(backing), Ok(None)) {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    }
                    self.work.push(BoundedVisitWork::Node(value));
                    self.work.push(BoundedVisitWork::Node(key));
                    work_charged += 1;
                }
                BoundedVisitWork::StoreMapPairs { store, checkpoint } => {
                    require_slots!(
                        self.work.len() + 3,
                        BoundedVisitWork::StoreMapPairs {
                            store: store.clone(),
                            checkpoint,
                        },
                        work_charged
                    );
                    let selection = match store.prepare_representation_snapshot_import(
                        checkpoint,
                        PersistentMapSnapshotDirection::Forward,
                        PersistentMapSnapshotRole::Association,
                    ) {
                        Ok(selection) => selection,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let PersistentMapSnapshotSelection::Selected {
                        import,
                        next_checkpoint,
                        has_more,
                    } = selection
                    else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    let PersistentMapSnapshotImport::Association { key, value } = import else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    let key = match map_pair_node::<()>(key) {
                        Ok(node) => node,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let value = match map_pair_node::<()>(value) {
                        Ok(node) => node,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    if has_more {
                        self.work.push(BoundedVisitWork::StoreMapPairs {
                            store,
                            checkpoint: next_checkpoint,
                        });
                    }
                    self.work.push(BoundedVisitWork::Node(value));
                    self.work.push(BoundedVisitWork::Node(key));
                    work_charged += 1;
                }
                BoundedVisitWork::BigIntLimbs {
                    owner,
                    resolved,
                    next,
                    count,
                } => {
                    if next >= count {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    }
                    let (backing, _) = match owner.projection() {
                        Ok(value) => value,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let limb = match backing.numeric_projection(resolved) {
                        Ok(super::structural_fragment::FragmentNumericProjection::BigInt {
                            limbs,
                            ..
                        }) => limbs.get(next),
                        _ => None,
                    };
                    let Some(limb) = limb else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    if next + 1 < count {
                        self.work.push(BoundedVisitWork::BigIntLimbs {
                            owner,
                            resolved,
                            next: next + 1,
                            count,
                        });
                    }
                    emit!(OwnedTermBoundedVisitEvent::BigIntLimb(limb), work_charged);
                }
                BoundedVisitWork::BinaryChunks {
                    owner,
                    resolved,
                    next_bit,
                    bit_len,
                } => {
                    if next_bit >= bit_len {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    }
                    let view = match owner.joined_binary_semantic_view(resolved) {
                        Ok(view) => view,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    if view.bit_len() != bit_len {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    }
                    let Some((bits, width)) = view.chunk_bits(next_bit) else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    let next = match next_bit.checked_add(u64::from(width)) {
                        Some(next) if next <= bit_len => next,
                        _ => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    if next < bit_len {
                        self.work.push(BoundedVisitWork::BinaryChunks {
                            owner,
                            resolved,
                            next_bit: next,
                            bit_len,
                        });
                    }
                    emit!(
                        OwnedTermBoundedVisitEvent::BinaryChunk { bits, width },
                        work_charged
                    );
                }
                BoundedVisitWork::NativeRecordFields {
                    owner,
                    resolved,
                    next,
                    count,
                } => {
                    if next >= count {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    }
                    let (backing, _) = match owner.projection() {
                        Ok(value) => value,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let field = backing
                        .native_record_projection(resolved)
                        .ok()
                        .and_then(|record| record.field_name(next))
                        .map(|atom| (atom.atom().clone(), atom.index()));
                    let Some(field) = field else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    if next + 1 < count {
                        self.work.push(BoundedVisitWork::NativeRecordFields {
                            owner,
                            resolved,
                            next: next + 1,
                            count,
                        });
                    }
                    emit!(
                        OwnedTermBoundedVisitEvent::NativeRecordField {
                            atom: field.0,
                            atom_table_index: field.1,
                        },
                        work_charged
                    );
                }
                BoundedVisitWork::NativeRecordValues {
                    owner,
                    resolved,
                    remaining,
                    scan,
                    count,
                    after,
                    mut best,
                } => {
                    if remaining == 0 || scan > count {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    }
                    let (backing, _) = match owner.projection() {
                        Ok(value) => value,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    let record = match backing.native_record_projection(resolved) {
                        Ok(record) if record.field_count() == count => record,
                        _ => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    if scan < count {
                        let Some(field) = record.field_name(scan) else {
                            fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                        };
                        let index = field.index();
                        if after.is_none_or(|after| (index, scan) > after)
                            && best.is_none_or(|best| (index, scan) < best)
                        {
                            best = Some((index, scan));
                        }
                        self.work.push(BoundedVisitWork::NativeRecordValues {
                            owner,
                            resolved,
                            remaining,
                            scan: scan + 1,
                            count,
                            after,
                            best,
                        });
                        work_charged += 1;
                        continue;
                    }
                    let Some((atom_table_index, field)) = best else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    let additional = 1 + usize::from(remaining > 1);
                    require_slots!(
                        self.work.len() + additional,
                        BoundedVisitWork::NativeRecordValues {
                            owner: owner.clone(),
                            resolved,
                            remaining,
                            scan,
                            count,
                            after,
                            best: Some((atom_table_index, field)),
                        },
                        work_charged
                    );
                    let Some(word) = record.value(field) else {
                        fail!(OwnedTermVisitCursorRejection::Projection, work_charged);
                    };
                    let node = match node_from_word::<()>(&owner, backing, word) {
                        Ok(node) => node,
                        Err(_) => fail!(OwnedTermVisitCursorRejection::Projection, work_charged),
                    };
                    if remaining > 1 {
                        self.work.push(BoundedVisitWork::NativeRecordValues {
                            owner,
                            resolved,
                            remaining: remaining - 1,
                            scan: 0,
                            count,
                            after: Some((atom_table_index, field)),
                            best: None,
                        });
                    }
                    self.work.push(BoundedVisitWork::Node(node));
                    emit!(
                        OwnedTermBoundedVisitEvent::NativeRecordValue { atom_table_index },
                        work_charged
                    );
                }
            }
            if self.work.is_empty() {
                self.terminal = true;
                return Ok(OwnedTermVisitCursorProgress::Ready { work_charged });
            }
        }
        Ok(OwnedTermVisitCursorProgress::Pending { work_charged })
    }
}

impl OwnedTerm {
    /// Project only a root PID or Port from an immutable owned term.
    ///
    /// The pair is mutually exclusive. Other root shapes return two `None`
    /// values without descending into their graph, so even an arbitrarily
    /// large tracer-module State takes bounded work. This is the exact root
    /// probe used by OTP's built-in `erl_tracer:enabled/3` callback.
    ///
    /// # Errors
    ///
    /// Rejects a malformed retained root or an identity whose sealed
    /// Fragment shape disagrees with its joined owner.
    pub fn trace_state_endpoint(
        &self,
    ) -> Result<(Option<Pid>, Option<Port>), OwnedTermVisitFailure<()>> {
        let Some(owner) = self.storage.fragment_root() else {
            return Ok((None, None));
        };
        let (backing, resolved) = owner.projection().map_err(projection)?;
        let shape = resolved.shape();
        if !matches!(shape, FragmentObjectShape::Pid | FragmentObjectShape::Port) {
            return Ok((None, None));
        }
        let identity = if let Some(external) = owner
            .clone_external_identity_for_portable(resolved)
            .map_err(projection)?
        {
            match external {
                B5ExternalIdentityHandoff::Pid(pid) => (Some(pid), None),
                B5ExternalIdentityHandoff::Port(port) => (None, Some(port)),
                B5ExternalIdentityHandoff::Ref(_) => {
                    return Err(OwnedTermVisitFailure::Projection);
                }
            }
        } else {
            match backing
                .identity_projection(resolved)
                .map_err(projection)?
                .materialize(owner.vm())
            {
                LocalIdentityMaterialization::Pid(pid) => (Some(pid), None),
                LocalIdentityMaterialization::Port(port) => (None, Some(port)),
                LocalIdentityMaterialization::Ref(_) => {
                    return Err(OwnedTermVisitFailure::Projection);
                }
            }
        };
        if matches!(shape, FragmentObjectShape::Pid) != identity.0.is_some() {
            return Err(OwnedTermVisitFailure::Projection);
        }
        Ok(identity)
    }

    /// Select one allocation-complete ordered role batch from this exact
    /// immutable source.
    ///
    /// Every path is resolved only along its selected semantic edges. A
    /// compound child retains the same Fragment backing, while an inline child
    /// becomes a portable immediate. A terminal nested HAMT map retains its
    /// exact Store owner. Paths that continue through that Store reject before
    /// publication.
    ///
    /// # Errors
    ///
    /// Returns the exact source and caller path batch on empty input, storage
    /// failure, malformed projection, an invalid child ordinal, or a
    /// cross-backing path.
    ///
    /// # Panics
    ///
    /// Panics only if the validated role inventory loses its retained source or
    /// root template during publication, an internal invariant violation.
    pub fn select_same_backing_roles(
        self,
        paths: Box<[OwnedTermRolePath]>,
    ) -> Result<OwnedTermRoleSelection, OwnedTermRoleSelectionFailure> {
        fn reject(
            source: OwnedTerm,
            paths: Box<[OwnedTermRolePath]>,
            rejection: OwnedTermRoleSelectionRejection,
        ) -> OwnedTermRoleSelectionFailure {
            OwnedTermRoleSelectionFailure {
                source,
                paths,
                rejection,
            }
        }

        if paths.is_empty() {
            return Err(reject(self, paths, OwnedTermRoleSelectionRejection::Empty));
        }
        let role_count = paths.len();
        let mut selected = Vec::new();
        if selected.try_reserve_exact(role_count).is_err() || selected.capacity() != role_count {
            return Err(reject(
                self,
                paths,
                OwnedTermRoleSelectionRejection::Storage,
            ));
        }
        for path in paths.iter() {
            match select_owned_term_role(&self, path) {
                Ok(role) => selected.push(role),
                Err(rejection) => return Err(reject(self, paths, rejection)),
            }
        }

        let mut roles = Vec::new();
        if roles.try_reserve_exact(role_count).is_err() || roles.capacity() != role_count {
            return Err(reject(
                self,
                paths,
                OwnedTermRoleSelectionRejection::Storage,
            ));
        }
        let root_count = selected
            .iter()
            .filter(|role| matches!(role, SelectedOwnedTermRole::Root))
            .count();
        let root_template = (root_count > 1).then(|| self.clone());
        let mut source = Some(self);
        let mut roots_remaining = root_count;
        for role in selected {
            let owned = match role {
                SelectedOwnedTermRole::Root => {
                    roots_remaining -= 1;
                    if roots_remaining == 0 {
                        source.take().expect("the exact source is moved once")
                    } else {
                        root_template
                            .as_ref()
                            .expect("multiple root roles retain one template")
                            .clone()
                    }
                }
                SelectedOwnedTermRole::Inline(value) => OwnedTerm {
                    storage: OwnedTermStorage::Inline(value),
                },
                SelectedOwnedTermRole::Fragment(owner) => OwnedTerm {
                    storage: OwnedTermStorage::FragmentRoot(owner),
                },
                SelectedOwnedTermRole::Store(edge) => OwnedTerm {
                    storage: OwnedTermStorage::PersistentMap(edge),
                },
            };
            roles.push(owned);
        }
        drop(source);
        Ok(OwnedTermRoleSelection {
            roles: roles.into_boxed_slice(),
        })
    }

    /// Consume this immutable owner through one serialization-complete visitor.
    ///
    /// The visitor receives only semantic values and balanced container events.
    /// Every source owner retires when this method returns, including visitor
    /// and projection failures.
    ///
    /// # Errors
    ///
    /// Returns the visitor's exact failure, a typed storage or sealed-projection
    /// rejection, the nonportable Resource family, or a MagicRef publication
    /// failure. Internal-only families cannot enter a valid owned value.
    pub fn visit_consuming<V: OwnedTermVisitor>(
        self,
        visitor: &mut V,
    ) -> Result<(), OwnedTermVisitFailure<V::Error>> {
        let first = match self.storage {
            OwnedTermStorage::Inline(value) => PortableNode::Inline(value),
            OwnedTermStorage::FragmentRoot(root) => {
                let resolved = root.resolve().map_err(projection)?;
                PortableNode::Fragment {
                    owner: root,
                    resolved,
                }
            }
            OwnedTermStorage::PersistentTermValue(source) => {
                let root = source.root.clone();
                let resolved = root.resolve().map_err(projection)?;
                PortableNode::Fragment {
                    owner: root,
                    resolved,
                }
            }
            OwnedTermStorage::PersistentMap(edge) => {
                PortableNode::Store(edge.into_map_pair_store())
            }
        };
        let mut work = Vec::new();
        work.try_reserve(32)
            .map_err(|_| OwnedTermVisitFailure::Storage)?;
        work.push(VisitWork::Node(first));

        while let Some(next) = work.pop() {
            match next {
                VisitWork::End => emit(visitor, OwnedTermVisitEvent::End)?,
                VisitWork::Node(PortableNode::Inline(value)) => {
                    let empty_tuple = value.is_empty_tuple();
                    emit(visitor, inline_event(value))?;
                    if empty_tuple {
                        emit(visitor, OwnedTermVisitEvent::End)?;
                    }
                }
                VisitWork::Node(PortableNode::Store(store)) => {
                    let pairs = store
                        .materialize_portable_pairs()
                        .map_err(|_| OwnedTermVisitFailure::Projection)?;
                    emit(
                        visitor,
                        OwnedTermVisitEvent::BeginMap {
                            pair_count: pairs.len(),
                        },
                    )?;
                    work.push(VisitWork::End);
                    for (key, value) in pairs.into_iter().rev() {
                        work.push(VisitWork::Node(map_pair_node(value)?));
                        work.push(VisitWork::Node(map_pair_node(key)?));
                    }
                }
                VisitWork::Node(PortableNode::Fragment { owner, resolved }) => {
                    let (backing, _) = owner.projection().map_err(projection)?;
                    match resolved.shape() {
                        FragmentObjectShape::Tuple => {
                            let fields = backing.object_fields(resolved).map_err(projection)?;
                            emit(
                                visitor,
                                OwnedTermVisitEvent::BeginTuple {
                                    arity: fields.len(),
                                },
                            )?;
                            work.push(VisitWork::End);
                            for word in fields.iter().copied().rev() {
                                work.push(VisitWork::Node(node_from_word(&owner, backing, word)?));
                            }
                        }
                        FragmentObjectShape::Cons => {
                            let fields = backing.object_fields(resolved).map_err(projection)?;
                            let [head, tail] = fields else {
                                return Err(OwnedTermVisitFailure::Projection);
                            };
                            emit(visitor, OwnedTermVisitEvent::BeginCons)?;
                            work.push(VisitWork::End);
                            work.push(VisitWork::Node(node_from_word(&owner, backing, *tail)?));
                            work.push(VisitWork::Node(node_from_word(&owner, backing, *head)?));
                        }
                        FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
                            match backing.numeric_projection(resolved).map_err(projection)? {
                                super::structural_fragment::FragmentNumericProjection::FloatBits(
                                    bits,
                                ) => emit(
                                    visitor,
                                    OwnedTermVisitEvent::Float(f64::from_bits(bits)),
                                )?,
                                super::structural_fragment::FragmentNumericProjection::BigInt {
                                    sign,
                                    limbs,
                                } => {
                                    let mut copied = Vec::new();
                                    copied
                                        .try_reserve_exact(limbs.len())
                                        .map_err(|_| OwnedTermVisitFailure::Storage)?;
                                    copied.extend(limbs.iter());
                                    emit(
                                        visitor,
                                        OwnedTermVisitEvent::BigInt {
                                            sign,
                                            limbs: copied.into_boxed_slice(),
                                        },
                                    )?;
                                }
                            }
                        }
                        shape @ (FragmentObjectShape::Ref
                        | FragmentObjectShape::Port
                        | FragmentObjectShape::Pid) => {
                            let identity = if let Some(external) = owner
                                .clone_external_identity_for_portable(resolved)
                                .map_err(projection)?
                            {
                                match external {
                                    B5ExternalIdentityHandoff::Ref(value) => {
                                        OwnedTermVisitEvent::Reference(value)
                                    }
                                    B5ExternalIdentityHandoff::Port(value) => {
                                        OwnedTermVisitEvent::Port(value)
                                    }
                                    B5ExternalIdentityHandoff::Pid(value) => {
                                        OwnedTermVisitEvent::Pid(value)
                                    }
                                }
                            } else {
                                match backing
                                    .identity_projection(resolved)
                                    .map_err(projection)?
                                    .materialize(owner.vm())
                                {
                                    LocalIdentityMaterialization::Ref(value) => {
                                        OwnedTermVisitEvent::Reference(value)
                                    }
                                    LocalIdentityMaterialization::Port(value) => {
                                        OwnedTermVisitEvent::Port(value)
                                    }
                                    LocalIdentityMaterialization::Pid(value) => {
                                        OwnedTermVisitEvent::Pid(value)
                                    }
                                }
                            };
                            let correct = matches!(
                                (&identity, shape),
                                (OwnedTermVisitEvent::Reference(_), FragmentObjectShape::Ref)
                                    | (OwnedTermVisitEvent::Port(_), FragmentObjectShape::Port)
                                    | (OwnedTermVisitEvent::Pid(_), FragmentObjectShape::Pid)
                            );
                            if !correct {
                                return Err(OwnedTermVisitFailure::Projection);
                            }
                            emit(visitor, identity)?;
                        }
                        FragmentObjectShape::MagicRef => {
                            let magic = owner
                                .joined_magic_projection(resolved)
                                .map_err(projection)?;
                            magic
                                .payload
                                .save_reference(magic.identity)
                                .map_err(OwnedTermVisitFailure::MagicReferenceSave)?;
                            emit(
                                visitor,
                                OwnedTermVisitEvent::Reference(magic.identity.clone()),
                            )?;
                        }
                        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                            let view = owner
                                .joined_binary_semantic_view(resolved)
                                .map_err(projection)?;
                            let (bytes, tail_bits) = binary_bytes(view)?;
                            emit(visitor, OwnedTermVisitEvent::Binary { bytes, tail_bits })?;
                        }
                        FragmentObjectShape::Fun => {
                            let fun = backing.fun_projection(resolved).map_err(projection)?;
                            let creator = fun
                                .creator
                                .map(|payload| match payload.materialize(owner.vm()) {
                                    LocalIdentityMaterialization::Pid(pid) => Ok(pid),
                                    LocalIdentityMaterialization::Ref(_)
                                    | LocalIdentityMaterialization::Port(_) => {
                                        Err(OwnedTermVisitFailure::Projection)
                                    }
                                })
                                .transpose()?;
                            emit(
                                visitor,
                                OwnedTermVisitEvent::BeginFun(OwnedTermFunHeader {
                                    kind: fun.carrier.kind(),
                                    module: fun.module.atom().clone(),
                                    function: fun.function.atom().clone(),
                                    arity: fun.arity,
                                    fun_label: fun.fun_label,
                                    index: fun.index,
                                    old_index: fun.old_index,
                                    old_uniq: fun.old_uniq,
                                    new_uniq: fun.new_uniq,
                                    creator,
                                    env_len: fun.env.len(),
                                }),
                            )?;
                            work.push(VisitWork::End);
                            for word in fun.env.iter().copied().rev() {
                                work.push(VisitWork::Node(node_from_word(&owner, backing, word)?));
                            }
                        }
                        FragmentObjectShape::NativeRecord => {
                            let record = backing
                                .native_record_projection(resolved)
                                .map_err(projection)?;
                            let mut field_names = Vec::new();
                            field_names
                                .try_reserve_exact(record.field_count())
                                .map_err(|_| OwnedTermVisitFailure::Storage)?;
                            for index in 0..record.field_count() {
                                field_names.push(
                                    record
                                        .field_name(index)
                                        .ok_or(OwnedTermVisitFailure::Projection)?
                                        .atom()
                                        .clone(),
                                );
                            }
                            emit(
                                visitor,
                                OwnedTermVisitEvent::BeginNativeRecord(
                                    OwnedTermNativeRecordHeader {
                                        module: record.module.atom().clone(),
                                        name: record.name.atom().clone(),
                                        is_exported: record.is_exported,
                                        field_names: field_names.into_boxed_slice(),
                                    },
                                ),
                            )?;
                            work.push(VisitWork::End);
                            for index in (0..record.field_count()).rev() {
                                let word = record
                                    .value(index)
                                    .ok_or(OwnedTermVisitFailure::Projection)?;
                                work.push(VisitWork::Node(node_from_word(&owner, backing, word)?));
                            }
                        }
                        FragmentObjectShape::FlatMap => {
                            let map = backing
                                .structural_map_projection(resolved)
                                .map_err(projection)?;
                            emit(
                                visitor,
                                OwnedTermVisitEvent::BeginMap {
                                    pair_count: map.pair_count(),
                                },
                            )?;
                            work.push(VisitWork::End);
                            for index in (0..map.pair_count()).rev() {
                                let (key, value) =
                                    map.pair(index).ok_or(OwnedTermVisitFailure::Projection)?;
                                work.push(VisitWork::Node(node_from_word(&owner, backing, value)?));
                                work.push(VisitWork::Node(node_from_word(&owner, backing, key)?));
                            }
                        }
                        FragmentObjectShape::HamtMap => {
                            if let Some(store) = owner
                                .clone_persistent_map_for_portable(resolved)
                                .map_err(projection)?
                            {
                                work.push(VisitWork::Node(PortableNode::Store(store)));
                            } else {
                                let mut cursor = FragmentHamtPairs::new(backing, resolved)
                                    .map_err(projection)?;
                                let count = cursor.pair_count();
                                let mut pairs = Vec::new();
                                pairs
                                    .try_reserve_exact(count)
                                    .map_err(|_| OwnedTermVisitFailure::Storage)?;
                                for _ in 0..count {
                                    pairs.push(
                                        cursor
                                            .next_pair(backing)
                                            .map_err(projection)?
                                            .ok_or(OwnedTermVisitFailure::Projection)?,
                                    );
                                }
                                if !matches!(cursor.next_pair(backing), Ok(None)) {
                                    return Err(OwnedTermVisitFailure::Projection);
                                }
                                emit(visitor, OwnedTermVisitEvent::BeginMap { pair_count: count })?;
                                work.push(VisitWork::End);
                                for (key, value) in pairs.into_iter().rev() {
                                    work.push(VisitWork::Node(node_from_word(
                                        &owner, backing, value,
                                    )?));
                                    work.push(VisitWork::Node(node_from_word(
                                        &owner, backing, key,
                                    )?));
                                }
                            }
                        }
                        FragmentObjectShape::Resource => {
                            return Err(OwnedTermVisitFailure::Resource);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct ImmediateVisitor {
        small: Option<i64>,
        atom: Option<Atom>,
        nil: bool,
    }

    impl OwnedTermVisitor for ImmediateVisitor {
        type Error = &'static str;

        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
            match event {
                OwnedTermVisitEvent::Small(value) => self.small = Some(value),
                OwnedTermVisitEvent::Atom(atom) => self.atom = Some(atom),
                OwnedTermVisitEvent::Nil => self.nil = true,
                _ => return Err("unexpected compound event"),
            }
            Ok(())
        }
    }

    #[test]
    fn consuming_visitor_projects_every_portable_immediate() {
        let mut small = ImmediateVisitor::default();
        OwnedTerm::portable_small(-37)
            .unwrap()
            .visit_consuming(&mut small)
            .unwrap_or_else(|_| panic!("a selected small must visit"));
        assert_eq!(small.small, Some(-37));

        let expected = Atom::known("normal");
        let mut atom = ImmediateVisitor::default();
        OwnedTerm::portable_atom(expected.clone())
            .visit_consuming(&mut atom)
            .unwrap_or_else(|_| panic!("a portable atom must visit"));
        assert_eq!(atom.atom, Some(expected));

        let mut nil = ImmediateVisitor::default();
        OwnedTerm::portable_nil()
            .visit_consuming(&mut nil)
            .unwrap_or_else(|_| panic!("nil must visit"));
        assert!(nil.nil);
    }

    #[test]
    fn consuming_visitor_propagates_the_first_destination_failure() {
        struct Reject;

        impl OwnedTermVisitor for Reject {
            type Error = u8;

            fn visit(&mut self, _: OwnedTermVisitEvent) -> Result<(), Self::Error> {
                Err(19)
            }
        }

        let failure = OwnedTerm::portable_nil().visit_consuming(&mut Reject);
        assert!(matches!(failure, Err(OwnedTermVisitFailure::Visitor(19))));
    }

    #[test]
    fn terminal_hamt_role_keeps_its_store_and_rejects_descent() {
        use super::super::persistent_map_store::{PersistentMapStore, PersistentNestedStoreEdge};
        use crate::{VmIdentityDomain, VmIdentityRuntimeOwner};

        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (_term_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let store =
            Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(vm, Vec::new()).unwrap());
        let edge = PersistentNestedStoreEdge::from_shared(Arc::clone(&store));
        let (fragment, _) =
            super::super::region_set::seal_nested_store_owned_fragment(&lease, &edge).unwrap();
        let source = fragment
            .into_detached_root(0)
            .unwrap()
            .into_owned()
            .unwrap();
        let root = source.storage.fragment_root().unwrap().clone();
        let resolved = root.resolve().unwrap();

        let selected = terminal_owned_term_role(PortableNode::Fragment {
            owner: root,
            resolved,
        })
        .unwrap();
        let SelectedOwnedTermRole::Store(selected) = selected else {
            panic!("a qualified terminal HAMT map keeps its Store owner")
        };
        assert!(selected.same_store(&edge));

        let path = OwnedTermRolePath::root().map_value(0).unwrap();
        assert!(matches!(
            select_owned_term_role(&source, &path),
            Err(OwnedTermRoleSelectionRejection::CrossBacking)
        ));
    }

    #[derive(Default)]
    struct BoundedImmediateVisitor {
        values: Vec<i64>,
    }

    impl OwnedTermBoundedVisitor for BoundedImmediateVisitor {
        type Error = &'static str;

        fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
            match event {
                OwnedTermBoundedVisitEvent::Small(value) => self.values.push(value),
                _ => return Err("unexpected bounded event"),
            }
            Ok(())
        }
    }

    #[test]
    fn diagnostic_resource_leaf_retains_exact_owner_across_refusal_and_terminal() {
        use crate::external_manifest::ExternalManifestVmOwner;
        use crate::{
            ErasedResource, FragmentRootShape, FragmentVmOwner, ObjectKind, ResourceRef, SegmentId,
            VmIdentityDomain, WordCount, WordOffset, execution_word_proof,
        };
        use std::any::Any;
        use std::num::NonZeroU32;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Resource {
            drops: Arc<AtomicUsize>,
            closes: Arc<AtomicUsize>,
        }
        impl ErasedResource for Resource {
            fn is_closed(&self) -> bool {
                self.closes.load(Ordering::SeqCst) != 0
            }
            fn force_close(&self) {
                self.closes.fetch_add(1, Ordering::SeqCst);
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }
        impl Drop for Resource {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }
        struct Observe {
            leaves: usize,
            reject: bool,
        }
        impl OwnedTermBoundedVisitor for Observe {
            type Error = u8;
            fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), u8> {
                assert!(matches!(event, OwnedTermBoundedVisitEvent::Resource));
                if self.reject {
                    return Err(7);
                }
                self.leaves += 1;
                Ok(())
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        let closes = Arc::new(AtomicUsize::new(0));
        let inner = Arc::new(Resource {
            drops: drops.clone(),
            closes: closes.clone(),
        });
        let weak = Arc::downgrade(&inner);
        let resource = ResourceRef::from_erased(inner, "diagnostic-test");
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, domain) =
            FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
        let captured = domain
            .begin_resource_source(resource)
            .unwrap_or_else(|_| panic!("resource capture"));
        let segment = SegmentId::new(1).unwrap();
        let mut manifest = domain.begin_manifest().unwrap();
        manifest
            .acquire_resource(&captured, segment, WordOffset::new(1).unwrap())
            .unwrap();
        drop(captured);
        let proof = execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof
                .fragment_lease_id(NonZeroU32::new(1).unwrap())
                .unwrap(),
        ];
        let structural =
            proof.structural_fragment_segment(
                segment,
                WordCount::new(2).unwrap(),
                words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Resource,
                )],
            );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let (storage, _) = proof
            .fragment_storage_seal_candidate(vec![structural], vec![root])
            .seal()
            .unwrap()
            .into_parts();
        let source = domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        assert_eq!(weak.strong_count(), 1);
        assert!(matches!(
            source
                .clone()
                .visit_consuming(&mut ImmediateVisitor::default()),
            Err(OwnedTermVisitFailure::Resource)
        ));
        let mut visitor = Observe {
            leaves: 0,
            reject: false,
        };
        let mut ordinary = OwnedTermVisitCursor::new(source.clone());
        ordinary.reserve_work_capacity(1).unwrap();
        assert!(matches!(
            ordinary.resume(&mut visitor, 1),
            Err(OwnedTermVisitCursorFailure {
                rejection: OwnedTermVisitCursorRejection::Resource,
                work_charged: 0
            })
        ));
        assert!(ordinary.into_source().has_same_retained_root(&source));
        for measure in [false, true] {
            let mut cursor = if measure {
                OwnedTermVisitCursor::new_for_memory_measurement(source.clone())
            } else {
                OwnedTermVisitCursor::new_for_diagnostic_observation(source.clone())
            };
            assert_eq!(
                cursor.resume(&mut visitor, 1).unwrap(),
                OwnedTermVisitCursorProgress::NeedCapacity {
                    work_charged: 0,
                    required: 1
                }
            );
            cursor.reserve_work_capacity(1).unwrap();
            assert_eq!(
                cursor.resume(&mut visitor, 1).unwrap(),
                OwnedTermVisitCursorProgress::Ready { work_charged: 1 }
            );
            assert!(matches!(
                cursor.resume(&mut visitor, 1),
                Err(OwnedTermVisitCursorFailure {
                    rejection: OwnedTermVisitCursorRejection::Terminal,
                    work_charged: 0
                })
            ));
            assert!(cursor.into_source().has_same_retained_root(&source));
        }
        visitor.reject = true;
        let mut refused = OwnedTermVisitCursor::new_for_diagnostic_observation(source.clone());
        refused.reserve_work_capacity(1).unwrap();
        assert!(matches!(
            refused.resume(&mut visitor, 1),
            Err(OwnedTermVisitCursorFailure {
                rejection: OwnedTermVisitCursorRejection::Visitor(7),
                work_charged: 0
            })
        ));
        assert!(refused.into_source().has_same_retained_root(&source));
        assert_eq!(visitor.leaves, 2);
        assert_eq!(
            weak.strong_count(),
            1,
            "projection does not clone the resource handle"
        );
        assert_eq!(closes.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let empty = super::super::persistent_term_store::ResidentPersistentTermStoreVersion::new(
            domain.clone(),
        );
        let version = empty
            .put(OwnedTerm::portable_small(1).unwrap(), source)
            .unwrap()
            .into_version()
            .unwrap();
        let mut info = version.begin_info();
        loop {
            match info.resume(1).unwrap() {
                super::super::persistent_term_store::ResidentPersistentTermInfoProgress::NeedCapacity { work_charged, required } => {
                    assert!(work_charged <= 1);
                    info.reserve_work_capacity(required).unwrap();
                }
                super::super::persistent_term_store::ResidentPersistentTermInfoProgress::Pending { work_charged } => assert!(work_charged <= 1),
                super::super::persistent_term_store::ResidentPersistentTermInfoProgress::Ready { count, memory_bytes, work_charged } => {
                    assert_eq!(count, 1);
                    let expected = (5 + 2) * core::mem::size_of::<usize>() + core::mem::size_of::<ResourceRef>();
                    assert_eq!(memory_bytes, expected as u64);
                    assert!(work_charged <= 1);
                    break;
                }
            }
        }
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "info retains its exact table snapshot"
        );
        drop(info);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(weak.upgrade().is_none());
        assert_eq!(manifest_domain.conservation().acquired.resource, 1);
        assert_eq!(manifest_domain.conservation().released.resource, 1);
    }

    #[test]
    fn serialization_defers_more_magic_references_than_any_fixed_batch() {
        use crate::external_manifest::ExternalManifestVmOwner;
        use crate::{
            FragmentReferenceKind, FragmentRootShape, FragmentVmOwner, ObjectKind, SegmentId,
            VmIdentityDomain, WordCount, WordOffset, execution_word_proof,
        };
        use std::num::NonZeroU32;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Ignore;
        impl OwnedTermBoundedVisitor for Ignore {
            type Error = ();
            fn visit(&mut self, _: OwnedTermBoundedVisitEvent) -> Result<(), ()> {
                Ok(())
            }
        }
        #[derive(Default)]
        struct Capture(Vec<OwnedTermBoundedVisitEvent>);
        impl OwnedTermBoundedVisitor for Capture {
            type Error = ();
            fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), ()> {
                self.0.push(event);
                Ok(())
            }
        }
        const REFS: u64 = 80;
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, domain) = FragmentVmOwner::new(vm.clone(), manifest_domain).unwrap();
        let saves = Arc::new(AtomicUsize::new(0));
        let segment = SegmentId::new(1).unwrap();
        let mut manifest = domain.begin_manifest().unwrap();
        let proof = execution_word_proof();
        let tuple_words = 1 + REFS;
        let mut words = vec![proof.fragment_header(ObjectKind::Tuple, REFS).unwrap()];
        let mut starts = vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
        ];
        for index in 0..REFS {
            let offset = tuple_words + 2 * index;
            words.push(proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(offset).unwrap(),
            ));
            let magic = domain
                .begin_magic_source(
                    vm.mint_ref_words(&[7, 8, index as u32 + 1]).unwrap(),
                    MagicPayload::with_save_hook(Arc::clone(&saves), |payload, _| {
                        payload
                            .downcast_ref::<AtomicUsize>()
                            .unwrap()
                            .fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }),
                )
                .unwrap_or_else(|_| panic!("magic source capture"));
            manifest
                .acquire_magic(&magic, segment, WordOffset::new(offset + 1).unwrap())
                .unwrap();
        }
        for index in 0..REFS {
            words.push(proof.fragment_header(ObjectKind::MagicRef, 1).unwrap());
            words.push(
                proof
                    .fragment_lease_id(NonZeroU32::new(index as u32 + 1).unwrap())
                    .unwrap(),
            );
            starts.push(proof.fragment_object_start(
                WordOffset::new(tuple_words + 2 * index).unwrap(),
                FragmentObjectShape::MagicRef,
            ));
        }
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(tuple_words + 2 * REFS).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let (storage, _) = proof
            .fragment_storage_seal_candidate(vec![structural], vec![root])
            .seal()
            .unwrap()
            .into_parts();
        let source = domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();

        let mut skipped = OwnedTermVisitCursor::new_with_deferred_magic(source);
        let mut captured = Capture::default();
        let mut references_seen = 0;
        while references_seen < 2 {
            let event_count = captured.0.len();
            match skipped.resume(&mut captured, 1).unwrap() {
                OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                    skipped.reserve_work_capacity(required).unwrap();
                }
                OwnedTermVisitCursorProgress::Pending { .. } => {}
                OwnedTermVisitCursorProgress::Ready { .. } => {
                    panic!("the retained tuple has another reference child")
                }
            }
            if matches!(
                captured.0.get(event_count),
                Some(OwnedTermBoundedVisitEvent::Reference(_))
            ) {
                references_seen += 1;
                if references_seen == 1 {
                    assert!(skipped.discard_current_node_subtree());
                }
            }
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        let (source, deferred) = skipped.into_source_and_deferred_magic();
        assert_eq!(deferred.len(), 1, "the pruned identity has no save token");
        drop(deferred);

        let mut cursor = OwnedTermVisitCursor::new_with_deferred_magic(source);
        loop {
            match cursor.resume(&mut Ignore, 1_000_000).unwrap() {
                OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                    cursor.reserve_work_capacity(required).unwrap();
                }
                OwnedTermVisitCursorProgress::Pending { .. } => {}
                OwnedTermVisitCursorProgress::Ready { .. } => break,
            }
        }
        let (_, deferred) = cursor.into_source_and_deferred_magic();
        assert_eq!(deferred.len(), REFS as usize);
        for save in deferred {
            save.publish().unwrap();
        }
        assert_eq!(saves.load(Ordering::SeqCst), REFS as usize);
    }

    #[test]
    fn visit_purposes_keep_binary_work_and_defer_typed_magic_publication() {
        use crate::external_manifest::ExternalManifestVmOwner;
        use crate::{
            FragmentReferenceKind, FragmentRootShape, FragmentVmOwner, ObjectKind, SegmentId,
            VmIdentityDomain, WordCount, WordOffset, execution_word_proof,
        };
        use std::num::NonZeroU32;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct SaveCounters {
            saves: AtomicUsize,
            fail_next_save: AtomicBool,
        }

        struct Observe {
            chunks: usize,
        }
        impl OwnedTermBoundedVisitor for Observe {
            type Error = ();
            fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), ()> {
                if matches!(event, OwnedTermBoundedVisitEvent::BinaryChunk { .. }) {
                    self.chunks += 1;
                }
                Ok(())
            }
        }
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, domain) = FragmentVmOwner::new(vm.clone(), manifest_domain).unwrap();
        let counters = Arc::new(SaveCounters {
            saves: AtomicUsize::new(0),
            fail_next_save: AtomicBool::new(false),
        });
        let payload = MagicPayload::with_save_hook(Arc::clone(&counters), |payload, _| {
            let counters = payload.downcast_ref::<SaveCounters>().unwrap();
            if counters.fail_next_save.swap(false, Ordering::SeqCst) {
                return Err(crate::MagicReferenceSaveError::IdentityCollision);
            }
            counters.saves.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        let magic = domain
            .begin_magic_source(vm.mint_ref_words(&[7, 8, 9]).unwrap(), payload)
            .unwrap_or_else(|_| panic!("magic source capture"));
        let segment = SegmentId::new(1).unwrap();
        let mut manifest = domain.begin_manifest().unwrap();
        manifest
            .acquire_magic(&magic, segment, WordOffset::new(4).unwrap())
            .unwrap();
        drop(magic);
        let proof = execution_word_proof();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(3).unwrap(),
            ),
            proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(5).unwrap(),
            ),
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof
                .fragment_lease_id(NonZeroU32::new(1).unwrap())
                .unwrap(),
            proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_INLINE),
            proof.fragment_bigint_limb(128),
            proof.fragment_bigint_limb(0xa5a5_a5a5_a5a5_a5a5),
            proof.fragment_bigint_limb(0x5a5a_5a5a_5a5a_5a5a),
        ];
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(10).unwrap(),
            words,
            vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(
                    WordOffset::new(3).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
                proof.fragment_object_start(
                    WordOffset::new(5).unwrap(),
                    FragmentObjectShape::Binary,
                ),
            ],
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let (storage, _) = proof
            .fragment_storage_seal_candidate(vec![structural], vec![root])
            .seal()
            .unwrap()
            .into_parts();
        let source = domain
            .begin_local(storage, manifest.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let mut work = Vec::new();
        for purpose in [
            OwnedTermVisitPurpose::Diagnostic,
            OwnedTermVisitPurpose::MemoryMeasurement,
            OwnedTermVisitPurpose::TypedDecode,
            OwnedTermVisitPurpose::Serialization,
        ] {
            let mut cursor = match purpose {
                OwnedTermVisitPurpose::Diagnostic => {
                    OwnedTermVisitCursor::new_for_diagnostic_observation(source.clone())
                }
                OwnedTermVisitPurpose::MemoryMeasurement => {
                    OwnedTermVisitCursor::new_for_memory_measurement(source.clone())
                }
                OwnedTermVisitPurpose::TypedDecode => {
                    OwnedTermVisitCursor::new_for_typed_decode(source.clone())
                }
                OwnedTermVisitPurpose::Serialization => OwnedTermVisitCursor::new(source.clone()),
            };
            let mut visitor = Observe { chunks: 0 };
            let mut charged = 0;
            loop {
                let progress = cursor.resume(&mut visitor, 1).unwrap();
                let (debit, ready) = match progress {
                    OwnedTermVisitCursorProgress::NeedCapacity {
                        work_charged,
                        required,
                    } => {
                        cursor.reserve_work_capacity(required).unwrap();
                        (work_charged, false)
                    }
                    OwnedTermVisitCursorProgress::Pending { work_charged } => (work_charged, false),
                    OwnedTermVisitCursorProgress::Ready { work_charged } => (work_charged, true),
                };
                assert!(debit <= 1);
                charged += debit;
                if ready {
                    break;
                }
            }
            assert_eq!(
                visitor.chunks,
                if purpose == OwnedTermVisitPurpose::Diagnostic {
                    0
                } else {
                    2
                }
            );
            if purpose == OwnedTermVisitPurpose::TypedDecode {
                let (typed_source, deferred) = cursor.into_source_and_deferred_magic();
                assert_eq!(deferred.len(), 1);
                for save in deferred {
                    save.publish().unwrap();
                }
                drop(typed_source);
            }
            let expected_saves = match purpose {
                OwnedTermVisitPurpose::Diagnostic | OwnedTermVisitPurpose::MemoryMeasurement => 0,
                OwnedTermVisitPurpose::TypedDecode => 1,
                OwnedTermVisitPurpose::Serialization => 2,
            };
            assert_eq!(counters.saves.load(Ordering::SeqCst), expected_saves);
            work.push(charged);
        }
        assert_eq!(
            work[1], work[2],
            "memory measurement retains serialization binary work"
        );
        assert_eq!(work[1] - work[0], 2);

        let expected_source = source.clone();
        let mut cursor = OwnedTermVisitCursor::new_for_typed_decode(source.clone());
        let mut visitor = Observe { chunks: 0 };
        loop {
            match cursor.resume(&mut visitor, 1).unwrap() {
                OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                    cursor.reserve_work_capacity(required).unwrap();
                }
                OwnedTermVisitCursorProgress::Pending { .. } => {}
                OwnedTermVisitCursorProgress::Ready { .. } => break,
            }
        }
        let (typed_source, deferred) = cursor.into_source_and_deferred_magic();
        assert_eq!(deferred.len(), 1);
        assert!(typed_source.has_same_retained_root(&expected_source));
        counters.fail_next_save.store(true, Ordering::SeqCst);
        assert_eq!(
            deferred.into_iter().next().unwrap().publish(),
            Err(crate::MagicReferenceSaveError::IdentityCollision)
        );
        assert!(typed_source.has_same_retained_root(&expected_source));
        assert_eq!(counters.saves.load(Ordering::SeqCst), 2);

        // The independent Store binding consumes the sole Fragment owner after
        // the retained-source refusal checks finish.
        drop((typed_source, expected_source));

        let store = super::super::persistent_term_store::ResidentPersistentTermStoreVersion::new(
            domain.clone(),
        );
        let version = store
            .put(OwnedTerm::portable_small(1).unwrap(), source)
            .unwrap()
            .into_version()
            .unwrap();
        let saves_before_info = counters.saves.load(Ordering::SeqCst);
        let mut info = version.begin_info();
        loop {
            match info.resume(1).unwrap() {
                super::super::persistent_term_store::ResidentPersistentTermInfoProgress::NeedCapacity { work_charged, required } => {
                    assert!(work_charged <= 1);
                    info.reserve_work_capacity(required).unwrap();
                }
                super::super::persistent_term_store::ResidentPersistentTermInfoProgress::Pending { work_charged } => assert!(work_charged <= 1),
                super::super::persistent_term_store::ResidentPersistentTermInfoProgress::Ready { count, memory_bytes, work_charged } => {
                    assert_eq!(count, 1);
                    assert!(memory_bytes > 0);
                    assert!(work_charged <= 1);
                    break;
                }
            }
        }
        assert_eq!(
            counters.saves.load(Ordering::SeqCst),
            saves_before_info,
            "info does not export a MagicRef"
        );
    }

    #[test]
    fn canonical_empty_tuple_visitors_preserve_two_events_and_bounded_charges() {
        #[derive(Default)]
        struct TupleEvents(Vec<u8>);
        impl OwnedTermVisitor for TupleEvents {
            type Error = u8;
            fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), u8> {
                self.0.push(match event {
                    OwnedTermVisitEvent::BeginTuple { arity: 0 } => 0,
                    OwnedTermVisitEvent::End => 1,
                    _ => return Err(9),
                });
                Ok(())
            }
        }
        impl OwnedTermBoundedVisitor for TupleEvents {
            type Error = u8;
            fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), u8> {
                self.0.push(match event {
                    OwnedTermBoundedVisitEvent::BeginTuple { arity: 0 } => 0,
                    OwnedTermBoundedVisitEvent::End => 1,
                    _ => return Err(9),
                });
                Ok(())
            }
        }
        let mut consuming = TupleEvents::default();
        OwnedTerm::portable_empty_tuple()
            .visit_consuming(&mut consuming)
            .unwrap_or_else(|_| panic!("empty tuple visits"));
        assert_eq!(consuming.0, [0, 1]);
        let mut bounded = TupleEvents::default();
        let mut cursor = OwnedTermVisitCursor::new(OwnedTerm::portable_empty_tuple());
        assert_eq!(
            cursor.resume(&mut bounded, 1).unwrap(),
            OwnedTermVisitCursorProgress::NeedCapacity {
                work_charged: 0,
                required: 1
            }
        );
        assert!(bounded.0.is_empty());
        cursor.reserve_work_capacity(1).unwrap();
        assert_eq!(
            cursor.resume(&mut bounded, 1).unwrap(),
            OwnedTermVisitCursorProgress::Pending { work_charged: 1 }
        );
        assert_eq!(bounded.0, [0]);
        assert_eq!(
            cursor.resume(&mut bounded, 1).unwrap(),
            OwnedTermVisitCursorProgress::Ready { work_charged: 1 }
        );
        assert_eq!(bounded.0, consuming.0);
    }

    #[test]
    fn bounded_cursor_requests_source_free_capacity_and_returns_exact_source() {
        let source = OwnedTerm::portable_small(41).unwrap();
        let mut cursor = OwnedTermVisitCursor::new(source);
        let mut visitor = BoundedImmediateVisitor::default();

        assert_eq!(
            cursor.resume(&mut visitor, 1).unwrap(),
            OwnedTermVisitCursorProgress::NeedCapacity {
                work_charged: 0,
                required: 1,
            }
        );
        cursor.reserve_work_capacity(1).unwrap();
        assert_eq!(
            cursor.resume(&mut visitor, 1).unwrap(),
            OwnedTermVisitCursorProgress::Ready { work_charged: 1 }
        );
        assert_eq!(visitor.values, vec![41]);

        let recovered = cursor.into_source();
        let mut recovered_visitor = ImmediateVisitor::default();
        recovered
            .visit_consuming(&mut recovered_visitor)
            .unwrap_or_else(|_| panic!("the retained cursor source must remain visitable"));
        assert_eq!(recovered_visitor.small, Some(41));
    }

    #[test]
    fn bounded_cursor_preserves_source_after_destination_rejection() {
        struct Reject;

        impl OwnedTermBoundedVisitor for Reject {
            type Error = u8;

            fn visit(&mut self, _: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
                Err(23)
            }
        }

        let source = OwnedTerm::portable_atom(Atom::known("normal"));
        let mut cursor = OwnedTermVisitCursor::new(source);
        cursor.reserve_work_capacity(1).unwrap();
        let failure = cursor.resume(&mut Reject, 1).unwrap_err();
        assert!(matches!(
            failure,
            OwnedTermVisitCursorFailure {
                rejection: OwnedTermVisitCursorRejection::Visitor(23),
                work_charged: 0,
            }
        ));

        let recovered = cursor.into_source();
        let mut recovered_visitor = ImmediateVisitor::default();
        recovered
            .visit_consuming(&mut recovered_visitor)
            .unwrap_or_else(|_| panic!("a rejected cursor must retain its exact source"));
        assert_eq!(recovered_visitor.atom, Some(Atom::known("normal")));
    }
}
