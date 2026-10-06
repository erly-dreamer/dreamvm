//! Private safe-Rust persistent HAMT shared by DREAM map owners.
//!
//! The shape follows the ERTS map trie rather than Rust collection defaults:
//! four low hash bits per level, a packed `u16` bitmap at every sparse node,
//! an array node only at a completely occupied head, and explicit full-hash
//! collision runs. Children and collision entries retain ascending physical
//! order. Persistent mutation path-copies only the changed route.
//!
//! ERTS' internal hash is deliberately not a portable bit contract. DREAM
//! uses the fixed mixer below over its own audited semantic hash stream. The
//! trie shape is therefore deterministic inside DREAM, but its hash bits are
//! not claimed to equal a particular ERTS build.

use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::mem::{align_of, size_of, size_of_val};
use std::collections::{HashMap, TryReserveError};
use std::sync::Arc;

use erly_symbols::Atom;
use smallvec::SmallVec;

mod map_iteration_path;
pub use map_iteration_path::{SelectedMapIterationPath, SelectedMapIterationPathStep};

#[cfg(test)]
std::thread_local! {
    static CURSOR_COLLISION_VALIDATION_VISITS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
}

const BITS_PER_LEVEL: u32 = 4;
const FANOUT: usize = 1 << BITS_PER_LEVEL;
const LEVELS: usize = u64::BITS as usize / BITS_PER_LEVEL as usize;
const FULL_BITMAP: u16 = u16::MAX;
const COLLISION_SEQUENCE_FANOUT: usize = 16;
const COLLISION_SEQUENCE_MIN_OCCUPANCY: usize = COLLISION_SEQUENCE_FANOUT / 2;

const fn collision_sequence_stack_capacity() -> usize {
    let mut minimum_entries = 2usize;
    let mut frames = 1usize;
    while minimum_entries <= usize::MAX / COLLISION_SEQUENCE_MIN_OCCUPANCY {
        minimum_entries *= COLLISION_SEQUENCE_MIN_OCCUPANCY;
        frames += 1;
    }
    frames
}

const COLLISION_SEQUENCE_STACK_CAPACITY: usize = collision_sequence_stack_capacity();

const _: () = {
    assert!(COLLISION_SEQUENCE_STACK_CAPACITY > 1);
    if usize::BITS == 64 {
        assert!(COLLISION_SEQUENCE_STACK_CAPACITY == 21);
    }
};

/// Fixed DREAM-local map-routing hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct MapKeyHash64(u64);

impl MapKeyHash64 {
    pub(crate) const fn from_raw(value: u64) -> Self {
        Self(value)
    }

    pub(crate) const fn get(self) -> u64 {
        self.0
    }

    pub(crate) fn hash<T: Hash + ?Sized>(value: &T) -> Self {
        let mut hasher = MapKeyHasher64::new();
        value.hash(&mut hasher);
        Self(hasher.finish())
    }
}

/// Fixed streaming mixer for map routing.
///
/// This is version-local, not a wire contract. It gives independently built
/// DREAM maps the same route for the same local semantic stream while making
/// no promise about OTP's private `erts_map_hash` bits, and no promise that
/// two DREAM versions agree.
///
/// Both of DREAM's map owners route through this one mixer: the production
/// large-map store (`imbl` keyed by `BuildHasherDefault<MapKeyHasher64>`) and
/// the in-tree persistent kernel. A fixed seed rather than a per-process
/// random one is what makes DREAM's own large-map enumeration order stable
/// from run to run.
#[derive(Clone)]
pub struct MapKeyHasher64 {
    state: u64,
    bytes: u64,
}

impl MapKeyHasher64 {
    const SEED: u64 = 0x6a09_e667_f3bc_c909;

    /// A fresh mixer at the fixed seed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: Self::SEED,
            bytes: 0,
        }
    }

    /// Suspend this private mixer without retaining a borrowed semantic value.
    pub(crate) const fn checkpoint(&self) -> (u64, u64) {
        (self.state, self.bytes)
    }

    /// Resume one previously checkpointed private mixer.
    pub(crate) const fn from_checkpoint((state, bytes): (u64, u64)) -> Self {
        Self { state, bytes }
    }

    #[inline]
    fn mix_word(&mut self, word: u64) {
        let lane = word
            .wrapping_add(0x9e37_79b9_7f4a_7c15)
            .rotate_left(27)
            .wrapping_mul(0x3c79_ac49_2ba7_b653);
        self.state ^= lane;
        self.state = self
            .state
            .rotate_left(31)
            .wrapping_mul(0x1c69_b3f7_4ac4_ae35)
            .wrapping_add(0x1656_67b1_9e37_79f9);
    }

    #[inline]
    fn avalanche(mut value: u64) -> u64 {
        value ^= value >> 30;
        value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value ^= value >> 27;
        value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }
}

/// Begin the exact lexical atom digest used by map and selected ETS keys.
pub(crate) fn lexical_atom_hasher() -> MapKeyHasher64 {
    let mut hasher = MapKeyHasher64::new();
    3_u8.hash(&mut hasher);
    hasher
}

/// Begin the exact lexical tuple digest before folding its child digests.
pub(crate) fn lexical_tuple_hasher(arity: usize) -> MapKeyHasher64 {
    let mut hasher = MapKeyHasher64::new();
    5_u8.hash(&mut hasher);
    arity.hash(&mut hasher);
    hasher
}

/// Hash a canonical atom with the selected ETS exact-key semantic stream.
#[doc(hidden)]
#[must_use]
pub fn exact_hash_atom(atom: &Atom) -> u64 {
    let mut scalar = lexical_atom_hasher();
    atom.as_str().hash(&mut scalar);
    scalar.finish()
}

/// Hash a fixed atom triple with the selected ETS exact-key semantic stream.
///
/// This uses the same atom and tuple framing as the bounded resident lexical
/// hash. It is limited to the scheduler's fixed `ac_tab` environment keys;
/// general resident keys continue through the term owner's lexical workspace.
#[doc(hidden)]
#[must_use]
pub fn exact_hash_atom_tuple3(atoms: [&Atom; 3]) -> u64 {
    let mut tuple = lexical_tuple_hasher(3);
    for atom in atoms {
        let mut scalar = lexical_atom_hasher();
        atom.as_str().hash(&mut scalar);
        scalar.finish().hash(&mut tuple);
    }
    tuple.finish()
}

impl Default for MapKeyHasher64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for MapKeyHasher64 {
    fn finish(&self) -> u64 {
        Self::avalanche(self.state ^ self.bytes.wrapping_mul(0x9e37_79b9_7f4a_7c15))
    }

    fn write(&mut self, bytes: &[u8]) {
        self.bytes = self.bytes.wrapping_add(bytes.len() as u64);
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.mix_word(u64::from_le_bytes(
                chunk.try_into().expect("chunks_exact yields eight bytes"),
            ));
        }
        let remainder = chunks.remainder();
        if !remainder.is_empty() {
            let mut tail = [0_u8; 8];
            tail[..remainder.len()].copy_from_slice(remainder);
            tail[7] = remainder.len() as u8;
            self.mix_word(u64::from_le_bytes(tail));
        }
    }
}

/// Key semantics supplied by the owning representation.
///
/// Point operations invoke these callbacks only on borrowed keys before an
/// incoming owner moves or a new map version is published. A callback may
/// grow its workspace only through a typed fallible reserve and must not hide
/// infallible allocation. Implementations supply one workspace to every
/// callback in an operation.
pub(crate) trait KeySemantics<K> {
    type Error;
    type Workspace;

    fn strict_eq(
        &self,
        left: &K,
        right: &K,
        workspace: &mut Self::Workspace,
    ) -> Result<bool, Self::Error>;

    /// Untiebroken BEAM map-key comparison.
    fn compare(
        &self,
        left: &K,
        right: &K,
        workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error>;
}

/// Fallible operation boundary before publication of a new map version.
#[derive(Debug)]
pub(crate) enum OtpHamtError<E> {
    Semantic(E),
    SemanticContract(&'static str),
    Storage(&'static str),
    DuplicateKey,
    MissingKey,
    Invariant(&'static str),
}

impl<E: fmt::Display> fmt::Display for OtpHamtError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Semantic(error) => error.fmt(formatter),
            Self::SemanticContract(message) => {
                write!(formatter, "inconsistent HAMT key semantics: {message}")
            }
            Self::Storage(stage) => write!(formatter, "HAMT storage exhausted at {stage}"),
            Self::DuplicateKey => formatter.write_str("HAMT key already exists"),
            Self::MissingKey => formatter.write_str("HAMT key does not exist"),
            Self::Invariant(message) => write!(formatter, "invalid HAMT invariant: {message}"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for OtpHamtError<E> {}

fn storage<E>(stage: &'static str) -> impl FnOnce(TryReserveError) -> OtpHamtError<E> {
    move |_| OtpHamtError::Storage(stage)
}

/// Point mutation policy after strict-key lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InsertPolicy {
    Put,
    UpdateExisting,
    RejectExisting,
}

/// Infallible stored-word identity supplied by the representation owner.
///
/// The callback is allocation-free, side-effect-free, and cannot fail.
pub(crate) trait ValueIdentity<V> {
    fn identical(&self, stored: &V, incoming: &V) -> bool;
}

/// Allocation-free semantic callbacks for fresh-map bulk validation.
///
/// The owner prepares [`KeySemantics::Workspace`] before entering the kernel.
/// Unlike point operations, bulk validation requires every inherited callback
/// to remain allocation-free and within that prepared workspace. The strict
/// total order exists only to group strict duplicates and never selects
/// physical HAMT placement or collision order. The owner guarantees that
/// `strict_total_compare` is a transitive total order whose `Equal` result is
/// exactly `strict_eq`, that `strict_eq` is an equivalence relation and
/// strict-equal rows have identical preplanned hashes, and that `compare` is a
/// total preorder. The kernel detects adjacent contradictions, but it cannot
/// prove these global algebraic laws from a finite callback trace.
pub(crate) trait BulkKeySemantics<K>: KeySemantics<K> {
    fn strict_total_compare(
        &self,
        left: &K,
        right: &K,
        workspace: &mut Self::Workspace,
    ) -> Result<Ordering, Self::Error>;
}

/// One caller-selected unique physical bulk row.
pub(crate) struct PreplannedRow<K, V> {
    hash: MapKeyHash64,
    key: K,
    value: V,
}

impl<K, V> PreplannedRow<K, V> {
    pub(crate) const fn new(hash: MapKeyHash64, key: K, value: V) -> Self {
        Self { hash, key, value }
    }

    pub(crate) const fn hash(&self) -> MapKeyHash64 {
        self.hash
    }

    pub(crate) fn key(&self) -> &K {
        &self.key
    }

    pub(crate) const fn value(&self) -> &V {
        &self.value
    }
}

/// Source-preserving point-insert failure.
#[derive(Debug)]
pub(crate) struct OtpHamtInsertError<K, V, E> {
    cause: OtpHamtError<E>,
    key: K,
    value: V,
}

/// Source-preserving fresh-map bulk failure.
pub(crate) struct OtpHamtBulkError<K, V, E> {
    cause: OtpHamtError<E>,
    rows: Vec<PreplannedRow<K, V>>,
}

impl<K, V, E> OtpHamtBulkError<K, V, E> {
    pub(crate) const fn cause(&self) -> &OtpHamtError<E> {
        &self.cause
    }

    pub(crate) fn rows(&self) -> &[PreplannedRow<K, V>] {
        &self.rows
    }

    pub(crate) fn row_capacity(&self) -> usize {
        self.rows.capacity()
    }

    pub(crate) fn into_parts(self) -> (OtpHamtError<E>, Vec<PreplannedRow<K, V>>) {
        (self.cause, self.rows)
    }
}

impl<K, V, E> OtpHamtInsertError<K, V, E> {
    pub(crate) const fn cause(&self) -> &OtpHamtError<E> {
        &self.cause
    }

    pub(crate) const fn key(&self) -> &K {
        &self.key
    }

    pub(crate) const fn value(&self) -> &V {
        &self.value
    }

    pub(crate) fn into_parts(self) -> (OtpHamtError<E>, K, V) {
        (self.cause, self.key, self.value)
    }
}

/// One retained key/value leaf.
pub(crate) struct Entry<K, V> {
    hash: MapKeyHash64,
    key: K,
    value: V,
}

/// Route work completed by one point operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OtpHamtPointReport {
    /// Number of physical route levels inspected before the terminal result.
    ///
    /// An empty map reports zero. A terminal under the head reports one, and
    /// every traversed internal bitmap increments the value up to sixteen.
    pub(crate) route_depth: usize,
}

/// Completed borrowing point lookup and its physical route report.
pub(crate) struct OtpHamtBorrowedLookup<'a, K, V> {
    pub(crate) entry: Option<&'a Entry<K, V>>,
    pub(crate) report: OtpHamtPointReport,
}

/// One immutable hash route whose candidate keys are compared by a caller.
///
/// Routing itself is allocation-free and never invokes semantic callbacks.
/// A collision candidate can therefore be retained by index while a bounded
/// owner-relative comparison yields. Selecting one candidate consumes the
/// route, so the later path-copy removal cannot observe another map version.
pub(crate) struct OtpHamtQueryRoute<K, V> {
    map: OtpHamtMap<K, V>,
    hash: MapKeyHash64,
    candidate_count: usize,
    report: OtpHamtPointReport,
}

/// One borrowed candidate from an immutable query route.
pub(crate) struct OtpHamtQueryCandidate<'route, K, V> {
    entry: &'route Entry<K, V>,
}

impl<'route, K, V> OtpHamtQueryCandidate<'route, K, V> {
    pub(crate) fn key(&self) -> &'route K {
        self.entry.key()
    }

    pub(crate) fn value(&self) -> &'route V {
        self.entry.value()
    }
}

/// One semantically selected candidate bound to its exact immutable route.
pub(crate) struct OtpHamtSelectedQuery<K, V> {
    route: OtpHamtQueryRoute<K, V>,
    candidate: usize,
}

/// Allocation-complete removal selected by a prior semantic comparison.
pub(crate) struct OtpHamtPreparedSelectedRemoval<K, V> {
    prepared: PreparedPointRemove<K, V>,
}

/// Allocation-complete replacement selected by a prior semantic comparison.
pub(crate) struct OtpHamtPreparedSelectedReplacement<K, V> {
    prepared: PreparedPointInsert<K, V>,
}

/// Allocation-complete insertion whose absence and collision order were
/// proven by an upper bounded semantic driver.
pub(crate) struct OtpHamtPreparedMissingInsert<K, V> {
    prepared: PreparedPointInsert<K, V>,
}

/// Reversible failure while preparing a callback-free missing insertion.
pub(crate) struct OtpHamtMissingInsertError<K, V> {
    cause: OtpHamtError<core::convert::Infallible>,
    route: OtpHamtQueryRoute<K, V>,
    key: K,
    value: V,
    insertion: usize,
}

impl<K, V> OtpHamtMissingInsertError<K, V> {
    pub(crate) fn into_parts(
        self,
    ) -> (
        OtpHamtError<core::convert::Infallible>,
        OtpHamtQueryRoute<K, V>,
        K,
        V,
        usize,
    ) {
        (self.cause, self.route, self.key, self.value, self.insertion)
    }
}

/// Reversible failure while preparing a selected path-copy replacement.
pub(crate) struct OtpHamtSelectedReplacementError<K, V> {
    cause: OtpHamtError<core::convert::Infallible>,
    selected: OtpHamtSelectedQuery<K, V>,
    key: K,
    value: V,
}

impl<K, V> OtpHamtSelectedReplacementError<K, V> {
    pub(crate) fn into_parts(
        self,
    ) -> (
        OtpHamtError<core::convert::Infallible>,
        OtpHamtSelectedQuery<K, V>,
        K,
        V,
    ) {
        (self.cause, self.selected, self.key, self.value)
    }
}

/// Reversible failure while preparing a selected path-copy removal.
pub(crate) struct OtpHamtSelectedRemovalError<K, V> {
    cause: OtpHamtError<core::convert::Infallible>,
    selected: OtpHamtSelectedQuery<K, V>,
}

impl<K, V> OtpHamtSelectedRemovalError<K, V> {
    pub(crate) fn into_parts(
        self,
    ) -> (
        OtpHamtError<core::convert::Infallible>,
        OtpHamtSelectedQuery<K, V>,
    ) {
        (self.cause, self.selected)
    }
}

/// Completed point lookup and its physical route report.
pub(crate) struct OtpHamtLookup<K, V> {
    pub(crate) entry: Option<Arc<Entry<K, V>>>,
    pub(crate) report: OtpHamtPointReport,
}

type OtpHamtGetResult<K, V, E> = Result<OtpHamtLookup<K, V>, OtpHamtError<E>>;

impl<K, V> Entry<K, V> {
    pub(crate) const fn hash(&self) -> MapKeyHash64 {
        self.hash
    }

    pub(crate) fn key(&self) -> &K {
        &self.key
    }

    pub(crate) const fn value(&self) -> &V {
        &self.value
    }
}

struct BitmapNode<K, V> {
    bitmap: u16,
    children: Box<[Child<K, V>]>,
}

enum CollisionSequenceNode<K, V> {
    Leaf {
        entries: Box<[Arc<Entry<K, V>>]>,
    },
    Branch {
        len: usize,
        height: usize,
        children: Box<[Arc<CollisionSequenceNode<K, V>>]>,
    },
}

type CollisionSequenceSiblingPair<K, V> = (
    Arc<CollisionSequenceNode<K, V>>,
    Arc<CollisionSequenceNode<K, V>>,
);

impl<K, V> CollisionSequenceNode<K, V> {
    fn len(&self) -> usize {
        match self {
            Self::Leaf { entries } => entries.len(),
            Self::Branch { len, .. } => *len,
        }
    }

    fn height(&self) -> usize {
        match self {
            Self::Leaf { .. } => 0,
            Self::Branch { height, .. } => *height,
        }
    }

    fn occupancy(&self) -> usize {
        match self {
            Self::Leaf { entries } => entries.len(),
            Self::Branch { children, .. } => children.len(),
        }
    }

    fn get(&self, mut index: usize) -> Option<&Arc<Entry<K, V>>> {
        let mut node = self;
        loop {
            match node {
                Self::Leaf { entries } => return entries.get(index),
                Self::Branch { children, .. } => {
                    let mut selected = None;
                    for child in children {
                        let child_len = child.len();
                        if index < child_len {
                            selected = Some(child.as_ref());
                            break;
                        }
                        index = index.checked_sub(child_len)?;
                    }
                    node = selected?;
                }
            }
        }
    }
}

struct CollisionSequence<K, V> {
    len: usize,
    root: Arc<CollisionSequenceNode<K, V>>,
}

trait CollisionSequencePrepareControl {
    fn reserve_sequence<T, E>(
        &mut self,
        len: usize,
        stage: &'static str,
    ) -> Result<Vec<T>, OtpHamtError<E>>;
}

#[derive(Clone, Copy)]
struct CollisionSequencePathLayer<'a, K, V> {
    children: &'a [Arc<CollisionSequenceNode<K, V>>],
    selected: usize,
}

struct CollisionSequencePath<'a, K, V> {
    layers: [Option<CollisionSequencePathLayer<'a, K, V>>; COLLISION_SEQUENCE_STACK_CAPACITY],
    len: usize,
    leaf: &'a [Arc<Entry<K, V>>],
    leaf_index: usize,
}

enum CollisionSequenceCarry<K, V> {
    One(Arc<CollisionSequenceNode<K, V>>),
    Two(
        Arc<CollisionSequenceNode<K, V>>,
        Arc<CollisionSequenceNode<K, V>>,
    ),
}

impl<K, V> CollisionSequence<K, V> {
    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn get(&self, index: usize) -> Option<&Arc<Entry<K, V>>> {
        if index >= self.len {
            return None;
        }
        self.root.get(index)
    }

    fn iter(&self) -> CollisionSequenceIter<'_, K, V> {
        CollisionSequenceIter::new(self, IterDirection::Forward, 0)
            .expect("a private collision sequence has a valid root")
    }

    fn locate(&self, index: usize, allow_end: bool) -> Option<CollisionSequencePath<'_, K, V>> {
        if index > self.len || (!allow_end && index == self.len) || self.len == 0 {
            return None;
        }
        let mut layers = std::array::from_fn(|_| None);
        let mut layer_len = 0;
        let mut remaining = index;
        let mut node = self.root.as_ref();
        loop {
            match node {
                CollisionSequenceNode::Leaf { entries } => {
                    if remaining > entries.len() || (!allow_end && remaining == entries.len()) {
                        return None;
                    }
                    return Some(CollisionSequencePath {
                        layers,
                        len: layer_len,
                        leaf: entries,
                        leaf_index: remaining,
                    });
                }
                CollisionSequenceNode::Branch { children, .. } => {
                    let mut selected = None;
                    for (child_index, child) in children.iter().enumerate() {
                        let child_len = child.len();
                        if remaining < child_len
                            || (allow_end
                                && remaining == child_len
                                && child_index + 1 == children.len())
                        {
                            selected = Some((child_index, child));
                            break;
                        }
                        remaining = remaining.checked_sub(child_len)?;
                    }
                    let (selected, child) = selected?;
                    let slot = layers.get_mut(layer_len)?;
                    *slot = Some(CollisionSequencePathLayer { children, selected });
                    layer_len += 1;
                    node = child.as_ref();
                }
            }
        }
    }

    fn from_ordered_entries<E, C>(
        entries: &[Arc<Entry<K, V>>],
        control: &mut C,
    ) -> Result<Self, OtpHamtError<E>>
    where
        C: CollisionSequencePrepareControl,
    {
        if entries.len() < 2 {
            return Err(OtpHamtError::Invariant(
                "collision sequence requires at least two entries",
            ));
        }
        let mut level = collision_sequence_leaf_level(entries, control)?;
        while level.len() > 1 {
            level = collision_sequence_branch_level(&level, control)?;
        }
        let root = level
            .pop()
            .ok_or(OtpHamtError::Invariant("collision sequence lost its root"))?;
        Ok(Self {
            len: entries.len(),
            root,
        })
    }

    fn replace<E, C>(
        &self,
        index: usize,
        incoming: &Arc<Entry<K, V>>,
        control: &mut C,
    ) -> Result<Self, OtpHamtError<E>>
    where
        C: CollisionSequencePrepareControl,
    {
        let path = self.locate(index, false).ok_or(OtpHamtError::Invariant(
            "collision replacement index is invalid",
        ))?;
        let mut entries =
            control.reserve_sequence(path.leaf.len(), "collision sequence replacement leaf")?;
        entries.extend_from_slice(path.leaf);
        entries[path.leaf_index] = Arc::clone(incoming);
        let mut carry = Arc::new(CollisionSequenceNode::Leaf {
            entries: finish_prepared_box(entries),
        });
        for layer in path.layers[..path.len].iter().rev() {
            let layer = layer
                .as_ref()
                .expect("a collision sequence path has a contiguous prefix");
            let mut children = control.reserve_sequence(
                layer.children.len(),
                "collision sequence replacement branch",
            )?;
            children.extend_from_slice(layer.children);
            children[layer.selected] = carry;
            carry = collision_sequence_branch(children)?;
        }
        Ok(Self {
            len: self.len,
            root: carry,
        })
    }

    fn insert<E, C>(
        &self,
        index: usize,
        incoming: &Arc<Entry<K, V>>,
        control: &mut C,
    ) -> Result<Self, OtpHamtError<E>>
    where
        C: CollisionSequencePrepareControl,
    {
        let path = self.locate(index, true).ok_or(OtpHamtError::Invariant(
            "collision insertion index is invalid",
        ))?;
        let mut entries = control.reserve_sequence(
            path.leaf
                .len()
                .checked_add(1)
                .ok_or(OtpHamtError::Invariant(
                    "collision insertion leaf length overflow",
                ))?,
            "collision sequence insertion leaf",
        )?;
        entries.extend_from_slice(&path.leaf[..path.leaf_index]);
        entries.push(Arc::clone(incoming));
        entries.extend_from_slice(&path.leaf[path.leaf_index..]);
        let mut carry = collision_sequence_nodes_from_entries(entries, control)?;
        for layer in path.layers[..path.len].iter().rev() {
            let layer = layer
                .as_ref()
                .expect("a collision sequence path has a contiguous prefix");
            let target_len = layer
                .children
                .len()
                .checked_add(matches!(carry, CollisionSequenceCarry::Two(_, _)) as usize)
                .ok_or(OtpHamtError::Invariant(
                    "collision insertion branch length overflow",
                ))?;
            let mut children =
                control.reserve_sequence(target_len, "collision sequence insertion branch")?;
            children.extend_from_slice(&layer.children[..layer.selected]);
            match carry {
                CollisionSequenceCarry::One(node) => children.push(node),
                CollisionSequenceCarry::Two(left, right) => {
                    children.push(left);
                    children.push(right);
                }
            }
            children.extend_from_slice(&layer.children[layer.selected + 1..]);
            carry = collision_sequence_nodes_from_children(children, control)?;
        }
        let root = match carry {
            CollisionSequenceCarry::One(root) => root,
            CollisionSequenceCarry::Two(left, right) => {
                let mut children = control.reserve_sequence(2, "collision sequence split root")?;
                children.push(left);
                children.push(right);
                collision_sequence_branch(children)?
            }
        };
        Ok(Self {
            len: self.len.checked_add(1).ok_or(OtpHamtError::Invariant(
                "collision insertion length overflow",
            ))?,
            root,
        })
    }

    fn remove<E, C>(&self, index: usize, control: &mut C) -> Result<Self, OtpHamtError<E>>
    where
        C: CollisionSequencePrepareControl,
    {
        if self.len <= 2 {
            return Err(OtpHamtError::Invariant(
                "two-entry collision must leave the sequence on removal",
            ));
        }
        let path = self.locate(index, false).ok_or(OtpHamtError::Invariant(
            "collision removal index is invalid",
        ))?;
        let mut entries = control.reserve_sequence(
            path.leaf
                .len()
                .checked_sub(1)
                .ok_or(OtpHamtError::Invariant(
                    "collision removal leaf length underflow",
                ))?,
            "collision sequence removal leaf",
        )?;
        entries.extend_from_slice(&path.leaf[..path.leaf_index]);
        entries.extend_from_slice(&path.leaf[path.leaf_index + 1..]);
        let mut child = Arc::new(CollisionSequenceNode::Leaf {
            entries: finish_prepared_box(entries),
        });
        let mut underfull = child.occupancy() < COLLISION_SEQUENCE_MIN_OCCUPANCY;
        for (position, layer) in path.layers[..path.len].iter().enumerate().rev() {
            let layer = layer
                .as_ref()
                .expect("a collision sequence path has a contiguous prefix");
            let root_layer = position == 0;
            let mut children = if underfull {
                collision_sequence_rebalance_children(layer, child, control)?
            } else {
                let mut children = control
                    .reserve_sequence(layer.children.len(), "collision sequence removal branch")?;
                children.extend_from_slice(layer.children);
                children[layer.selected] = child;
                children
            };
            if root_layer && children.len() == 1 {
                child = children
                    .pop()
                    .expect("a unary collision sequence root retains one child");
                underfull = false;
            } else {
                child = collision_sequence_branch(children)?;
                underfull = !root_layer && child.occupancy() < COLLISION_SEQUENCE_MIN_OCCUPANCY;
            }
        }
        Ok(Self {
            len: self.len.checked_sub(1).ok_or(OtpHamtError::Invariant(
                "collision removal length underflow",
            ))?,
            root: child,
        })
    }
}

#[derive(Clone, Copy)]
struct CollisionSequenceValidationFrame<'a, K, V> {
    node: &'a CollisionSequenceNode<K, V>,
    next_child: usize,
    root: bool,
}

fn validate_collision_sequence_node<K, V>(
    node: &CollisionSequenceNode<K, V>,
    root: bool,
) -> Result<(), &'static str> {
    let minimum = if root {
        2
    } else {
        COLLISION_SEQUENCE_MIN_OCCUPANCY
    };
    if !(minimum..=COLLISION_SEQUENCE_FANOUT).contains(&node.occupancy()) {
        return Err("collision sequence node occupancy is invalid");
    }
    if let CollisionSequenceNode::Branch {
        len,
        height,
        children,
    } = node
    {
        if *height == 0 || *height >= COLLISION_SEQUENCE_STACK_CAPACITY {
            return Err("collision sequence branch height is invalid");
        }
        let mut child_sum = 0usize;
        for child in children {
            if child.height().checked_add(1) != Some(*height) {
                return Err("collision sequence branch leaf depths disagree");
            }
            child_sum = child_sum
                .checked_add(child.len())
                .ok_or("collision sequence branch length overflow")?;
        }
        if child_sum != *len {
            return Err("collision sequence branch child lengths disagree");
        }
    }
    Ok(())
}

fn validate_collision_sequence_root<K, V>(
    sequence: &CollisionSequence<K, V>,
) -> Result<(), &'static str> {
    if sequence.len < 2 || sequence.root.len() != sequence.len {
        return Err("collision sequence root length is invalid");
    }
    validate_collision_sequence_node(sequence.root.as_ref(), true)
}

fn validate_collision_sequence<K, V>(
    sequence: &CollisionSequence<K, V>,
    hash: MapKeyHash64,
) -> Result<(), &'static str> {
    validate_collision_sequence_root(sequence)?;
    let mut stack: [Option<CollisionSequenceValidationFrame<'_, K, V>>;
        COLLISION_SEQUENCE_STACK_CAPACITY] = std::array::from_fn(|_| None);
    stack[0] = Some(CollisionSequenceValidationFrame {
        node: sequence.root.as_ref(),
        next_child: 0,
        root: true,
    });
    let mut stack_len = 1usize;
    let mut entries_seen = 0usize;
    while stack_len != 0 {
        let frame = stack[stack_len - 1]
            .as_mut()
            .expect("a collision validation path is contiguous");
        validate_collision_sequence_node(frame.node, frame.root)?;
        match frame.node {
            CollisionSequenceNode::Leaf { entries } => {
                if entries.iter().any(|entry| entry.hash != hash) {
                    return Err("collision sequence entry hash differs from its node");
                }
                entries_seen = entries_seen
                    .checked_add(entries.len())
                    .ok_or("collision sequence entry count overflow")?;
                stack_len -= 1;
                stack[stack_len] = None;
            }
            CollisionSequenceNode::Branch { children, .. } => {
                let Some(child) = children.get(frame.next_child) else {
                    stack_len -= 1;
                    stack[stack_len] = None;
                    continue;
                };
                frame.next_child += 1;
                let slot = stack
                    .get_mut(stack_len)
                    .ok_or("collision sequence exceeds its fixed maximum depth")?;
                *slot = Some(CollisionSequenceValidationFrame {
                    node: child.as_ref(),
                    next_child: 0,
                    root: false,
                });
                stack_len += 1;
            }
        }
    }
    if entries_seen != sequence.len {
        return Err("collision sequence entries disagree with its length");
    }
    Ok(())
}

fn collision_sequence_leaf_level<K, V, E, C>(
    entries: &[Arc<Entry<K, V>>],
    control: &mut C,
) -> Result<Vec<Arc<CollisionSequenceNode<K, V>>>, OtpHamtError<E>>
where
    C: CollisionSequencePrepareControl,
{
    let groups = entries.len().div_ceil(COLLISION_SEQUENCE_FANOUT);
    let base = entries.len() / groups;
    let remainder = entries.len() % groups;
    if groups > 1 && base < COLLISION_SEQUENCE_MIN_OCCUPANCY {
        return Err(OtpHamtError::Invariant(
            "collision sequence leaf partition is underfull",
        ));
    }
    let mut level = control.reserve_sequence(groups, "collision sequence leaf level")?;
    let mut offset = 0;
    for group in 0..groups {
        let len = base + usize::from(group < remainder);
        let mut leaf = control.reserve_sequence(len, "collision sequence leaf entries")?;
        leaf.extend_from_slice(&entries[offset..offset + len]);
        level.push(Arc::new(CollisionSequenceNode::Leaf {
            entries: finish_prepared_box(leaf),
        }));
        offset += len;
    }
    Ok(level)
}

fn collision_sequence_branch_level<K, V, E, C>(
    children: &[Arc<CollisionSequenceNode<K, V>>],
    control: &mut C,
) -> Result<Vec<Arc<CollisionSequenceNode<K, V>>>, OtpHamtError<E>>
where
    C: CollisionSequencePrepareControl,
{
    let groups = children.len().div_ceil(COLLISION_SEQUENCE_FANOUT);
    let base = children.len() / groups;
    let remainder = children.len() % groups;
    if groups > 1 && base < COLLISION_SEQUENCE_MIN_OCCUPANCY {
        return Err(OtpHamtError::Invariant(
            "collision sequence branch partition is underfull",
        ));
    }
    let mut level = control.reserve_sequence(groups, "collision sequence branch level")?;
    let mut offset = 0;
    for group in 0..groups {
        let len = base + usize::from(group < remainder);
        let mut branch = control.reserve_sequence(len, "collision sequence branch children")?;
        branch.extend_from_slice(&children[offset..offset + len]);
        level.push(collision_sequence_branch(branch)?);
        offset += len;
    }
    Ok(level)
}

fn collision_sequence_branch<K, V, E>(
    children: Vec<Arc<CollisionSequenceNode<K, V>>>,
) -> Result<Arc<CollisionSequenceNode<K, V>>, OtpHamtError<E>> {
    if children.is_empty() || children.len() > COLLISION_SEQUENCE_FANOUT {
        return Err(OtpHamtError::Invariant(
            "collision sequence branch occupancy is invalid",
        ));
    }
    let child_height = children[0].height();
    let mut len = 0usize;
    for child in &children {
        if child.height() != child_height {
            return Err(OtpHamtError::Invariant(
                "collision sequence branch leaf depths disagree",
            ));
        }
        len = len.checked_add(child.len()).ok_or(OtpHamtError::Invariant(
            "collision sequence branch length overflow",
        ))?;
    }
    let height = child_height.checked_add(1).ok_or(OtpHamtError::Invariant(
        "collision sequence height overflow",
    ))?;
    if height >= COLLISION_SEQUENCE_STACK_CAPACITY {
        return Err(OtpHamtError::Invariant(
            "collision sequence exceeds its fixed maximum depth",
        ));
    }
    Ok(Arc::new(CollisionSequenceNode::Branch {
        len,
        height,
        children: finish_prepared_box(children),
    }))
}

fn collision_sequence_nodes_from_entries<K, V, E, C>(
    entries: Vec<Arc<Entry<K, V>>>,
    control: &mut C,
) -> Result<CollisionSequenceCarry<K, V>, OtpHamtError<E>>
where
    C: CollisionSequencePrepareControl,
{
    if entries.len() <= COLLISION_SEQUENCE_FANOUT {
        return Ok(CollisionSequenceCarry::One(Arc::new(
            CollisionSequenceNode::Leaf {
                entries: finish_prepared_box(entries),
            },
        )));
    }
    if entries.len() != COLLISION_SEQUENCE_FANOUT + 1 {
        return Err(OtpHamtError::Invariant(
            "collision sequence leaf split has an invalid length",
        ));
    }
    let split = COLLISION_SEQUENCE_MIN_OCCUPANCY;
    let mut left = control.reserve_sequence(split, "collision sequence split leaf left")?;
    left.extend_from_slice(&entries[..split]);
    let mut right =
        control.reserve_sequence(entries.len() - split, "collision sequence split leaf right")?;
    right.extend_from_slice(&entries[split..]);
    Ok(CollisionSequenceCarry::Two(
        Arc::new(CollisionSequenceNode::Leaf {
            entries: finish_prepared_box(left),
        }),
        Arc::new(CollisionSequenceNode::Leaf {
            entries: finish_prepared_box(right),
        }),
    ))
}

fn collision_sequence_nodes_from_children<K, V, E, C>(
    children: Vec<Arc<CollisionSequenceNode<K, V>>>,
    control: &mut C,
) -> Result<CollisionSequenceCarry<K, V>, OtpHamtError<E>>
where
    C: CollisionSequencePrepareControl,
{
    if children.len() <= COLLISION_SEQUENCE_FANOUT {
        return Ok(CollisionSequenceCarry::One(collision_sequence_branch(
            children,
        )?));
    }
    if children.len() != COLLISION_SEQUENCE_FANOUT + 1 {
        return Err(OtpHamtError::Invariant(
            "collision sequence branch split has an invalid length",
        ));
    }
    let split = COLLISION_SEQUENCE_MIN_OCCUPANCY;
    let mut left = control.reserve_sequence(split, "collision sequence split branch left")?;
    left.extend_from_slice(&children[..split]);
    let mut right = control.reserve_sequence(
        children.len() - split,
        "collision sequence split branch right",
    )?;
    right.extend_from_slice(&children[split..]);
    Ok(CollisionSequenceCarry::Two(
        collision_sequence_branch(left)?,
        collision_sequence_branch(right)?,
    ))
}

fn collision_sequence_rebalance_children<K, V, E, C>(
    layer: &CollisionSequencePathLayer<'_, K, V>,
    child: Arc<CollisionSequenceNode<K, V>>,
    control: &mut C,
) -> Result<Vec<Arc<CollisionSequenceNode<K, V>>>, OtpHamtError<E>>
where
    C: CollisionSequencePrepareControl,
{
    if child.occupancy() + 1 != COLLISION_SEQUENCE_MIN_OCCUPANCY {
        return Err(OtpHamtError::Invariant(
            "collision sequence child underflow is not one item",
        ));
    }
    if layer.selected >= layer.children.len() {
        return Err(OtpHamtError::Invariant(
            "collision sequence rebalance index is invalid",
        ));
    }
    if layer.selected > 0 {
        let left = &layer.children[layer.selected - 1];
        if left.occupancy() > COLLISION_SEQUENCE_MIN_OCCUPANCY {
            let (left, child) = collision_sequence_borrow_from_left(left, &child, control)?;
            let mut children = control.reserve_sequence(
                layer.children.len(),
                "collision sequence borrow-left parent",
            )?;
            children.extend_from_slice(layer.children);
            children[layer.selected - 1] = left;
            children[layer.selected] = child;
            return Ok(children);
        }
    }
    if layer.selected + 1 < layer.children.len() {
        let right = &layer.children[layer.selected + 1];
        if right.occupancy() > COLLISION_SEQUENCE_MIN_OCCUPANCY {
            let (child, right) = collision_sequence_borrow_from_right(&child, right, control)?;
            let mut children = control.reserve_sequence(
                layer.children.len(),
                "collision sequence borrow-right parent",
            )?;
            children.extend_from_slice(layer.children);
            children[layer.selected] = child;
            children[layer.selected + 1] = right;
            return Ok(children);
        }
    }
    let target_len = layer
        .children
        .len()
        .checked_sub(1)
        .ok_or(OtpHamtError::Invariant(
            "collision sequence merge parent underflow",
        ))?;
    let mut children = control.reserve_sequence(target_len, "collision sequence merge parent")?;
    if layer.selected > 0 {
        children.extend_from_slice(&layer.children[..layer.selected - 1]);
        children.push(collision_sequence_merge(
            &layer.children[layer.selected - 1],
            &child,
            control,
        )?);
        children.extend_from_slice(&layer.children[layer.selected + 1..]);
    } else {
        let right = layer.children.get(1).ok_or(OtpHamtError::Invariant(
            "collision sequence underflow has no sibling",
        ))?;
        children.push(collision_sequence_merge(&child, right, control)?);
        children.extend_from_slice(&layer.children[2..]);
    }
    Ok(children)
}

fn collision_sequence_borrow_from_left<K, V, E, C>(
    left: &Arc<CollisionSequenceNode<K, V>>,
    child: &Arc<CollisionSequenceNode<K, V>>,
    control: &mut C,
) -> Result<CollisionSequenceSiblingPair<K, V>, OtpHamtError<E>>
where
    C: CollisionSequencePrepareControl,
{
    match (left.as_ref(), child.as_ref()) {
        (
            CollisionSequenceNode::Leaf { entries: left },
            CollisionSequenceNode::Leaf { entries: child },
        ) => {
            let moved = left.last().ok_or(OtpHamtError::Invariant(
                "collision sequence left leaf is empty",
            ))?;
            let mut new_left = control.reserve_sequence(
                left.len() - 1,
                "collision sequence borrow-left leaf sibling",
            )?;
            new_left.extend_from_slice(&left[..left.len() - 1]);
            let mut new_child = control
                .reserve_sequence(child.len() + 1, "collision sequence borrow-left leaf child")?;
            new_child.push(Arc::clone(moved));
            new_child.extend_from_slice(child);
            Ok((
                Arc::new(CollisionSequenceNode::Leaf {
                    entries: finish_prepared_box(new_left),
                }),
                Arc::new(CollisionSequenceNode::Leaf {
                    entries: finish_prepared_box(new_child),
                }),
            ))
        }
        (
            CollisionSequenceNode::Branch { children: left, .. },
            CollisionSequenceNode::Branch {
                children: child, ..
            },
        ) => {
            let moved = left.last().ok_or(OtpHamtError::Invariant(
                "collision sequence left branch is empty",
            ))?;
            let mut new_left = control.reserve_sequence(
                left.len() - 1,
                "collision sequence borrow-left branch sibling",
            )?;
            new_left.extend_from_slice(&left[..left.len() - 1]);
            let mut new_child = control.reserve_sequence(
                child.len() + 1,
                "collision sequence borrow-left branch child",
            )?;
            new_child.push(Arc::clone(moved));
            new_child.extend_from_slice(child);
            Ok((
                collision_sequence_branch(new_left)?,
                collision_sequence_branch(new_child)?,
            ))
        }
        _ => Err(OtpHamtError::Invariant(
            "collision sequence sibling heights disagree",
        )),
    }
}

fn collision_sequence_borrow_from_right<K, V, E, C>(
    child: &Arc<CollisionSequenceNode<K, V>>,
    right: &Arc<CollisionSequenceNode<K, V>>,
    control: &mut C,
) -> Result<CollisionSequenceSiblingPair<K, V>, OtpHamtError<E>>
where
    C: CollisionSequencePrepareControl,
{
    match (child.as_ref(), right.as_ref()) {
        (
            CollisionSequenceNode::Leaf { entries: child },
            CollisionSequenceNode::Leaf { entries: right },
        ) => {
            let moved = right.first().ok_or(OtpHamtError::Invariant(
                "collision sequence right leaf is empty",
            ))?;
            let mut new_child = control.reserve_sequence(
                child.len() + 1,
                "collision sequence borrow-right leaf child",
            )?;
            new_child.extend_from_slice(child);
            new_child.push(Arc::clone(moved));
            let mut new_right = control.reserve_sequence(
                right.len() - 1,
                "collision sequence borrow-right leaf sibling",
            )?;
            new_right.extend_from_slice(&right[1..]);
            Ok((
                Arc::new(CollisionSequenceNode::Leaf {
                    entries: finish_prepared_box(new_child),
                }),
                Arc::new(CollisionSequenceNode::Leaf {
                    entries: finish_prepared_box(new_right),
                }),
            ))
        }
        (
            CollisionSequenceNode::Branch {
                children: child, ..
            },
            CollisionSequenceNode::Branch {
                children: right, ..
            },
        ) => {
            let moved = right.first().ok_or(OtpHamtError::Invariant(
                "collision sequence right branch is empty",
            ))?;
            let mut new_child = control.reserve_sequence(
                child.len() + 1,
                "collision sequence borrow-right branch child",
            )?;
            new_child.extend_from_slice(child);
            new_child.push(Arc::clone(moved));
            let mut new_right = control.reserve_sequence(
                right.len() - 1,
                "collision sequence borrow-right branch sibling",
            )?;
            new_right.extend_from_slice(&right[1..]);
            Ok((
                collision_sequence_branch(new_child)?,
                collision_sequence_branch(new_right)?,
            ))
        }
        _ => Err(OtpHamtError::Invariant(
            "collision sequence sibling heights disagree",
        )),
    }
}

fn collision_sequence_merge<K, V, E, C>(
    left: &Arc<CollisionSequenceNode<K, V>>,
    right: &Arc<CollisionSequenceNode<K, V>>,
    control: &mut C,
) -> Result<Arc<CollisionSequenceNode<K, V>>, OtpHamtError<E>>
where
    C: CollisionSequencePrepareControl,
{
    let target_len =
        left.occupancy()
            .checked_add(right.occupancy())
            .ok_or(OtpHamtError::Invariant(
                "collision sequence merge length overflow",
            ))?;
    if target_len > COLLISION_SEQUENCE_FANOUT {
        return Err(OtpHamtError::Invariant(
            "collision sequence merge exceeds fanout",
        ));
    }
    match (left.as_ref(), right.as_ref()) {
        (
            CollisionSequenceNode::Leaf { entries: left },
            CollisionSequenceNode::Leaf { entries: right },
        ) => {
            let mut entries =
                control.reserve_sequence(target_len, "collision sequence merge leaf")?;
            entries.extend_from_slice(left);
            entries.extend_from_slice(right);
            Ok(Arc::new(CollisionSequenceNode::Leaf {
                entries: finish_prepared_box(entries),
            }))
        }
        (
            CollisionSequenceNode::Branch { children: left, .. },
            CollisionSequenceNode::Branch {
                children: right, ..
            },
        ) => {
            let mut children =
                control.reserve_sequence(target_len, "collision sequence merge branch")?;
            children.extend_from_slice(left);
            children.extend_from_slice(right);
            collision_sequence_branch(children)
        }
        _ => Err(OtpHamtError::Invariant(
            "collision sequence merge heights disagree",
        )),
    }
}

impl<K, V> core::ops::Index<usize> for CollisionSequence<K, V> {
    type Output = Arc<Entry<K, V>>;

    fn index(&self, index: usize) -> &Self::Output {
        self.get(index)
            .expect("a private collision-sequence index is in range")
    }
}

impl<'a, K, V> IntoIterator for &'a CollisionSequence<K, V> {
    type Item = &'a Arc<Entry<K, V>>;
    type IntoIter = CollisionSequenceIter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

struct CollisionNode<K, V> {
    hash: MapKeyHash64,
    entries: CollisionSequence<K, V>,
}

enum Child<K, V> {
    Entry(Arc<Entry<K, V>>),
    Node(Arc<BitmapNode<K, V>>),
    Collision(Arc<CollisionNode<K, V>>),
}

impl<K, V> Clone for Child<K, V> {
    fn clone(&self) -> Self {
        match self {
            Self::Entry(entry) => Self::Entry(entry.clone()),
            Self::Node(node) => Self::Node(node.clone()),
            Self::Collision(collision) => Self::Collision(collision.clone()),
        }
    }
}

enum HeadNode<K, V> {
    Bitmap(BitmapNode<K, V>),
    Array16(Box<[Child<K, V>]>),
}

/// Sole persistent HAMT physical authority.
pub(crate) struct OtpHamtMap<K, V> {
    root: Option<Arc<HeadNode<K, V>>>,
    len: usize,
}

/// Shared-allocation memo for one topology-preserving HAMT rewrite cohort.
///
/// The destination owner supplies one memo for every simultaneously reachable
/// version. Entries and internal nodes shared by source versions are therefore
/// transformed once and remain shared after the rewrite.
pub(crate) struct OtpHamtTopologyRewriteMemo<K, V> {
    heads: HashMap<usize, Arc<HeadNode<K, V>>>,
    bitmaps: HashMap<usize, Arc<BitmapNode<K, V>>>,
    collisions: HashMap<usize, Arc<CollisionNode<K, V>>>,
    collision_leaves: HashMap<usize, Arc<CollisionSequenceNode<K, V>>>,
    collision_branches: HashMap<usize, Arc<CollisionSequenceNode<K, V>>>,
    entries: HashMap<usize, Arc<Entry<K, V>>>,
}

impl<K, V> Default for OtpHamtTopologyRewriteMemo<K, V> {
    fn default() -> Self {
        Self {
            heads: HashMap::new(),
            bitmaps: HashMap::new(),
            collisions: HashMap::new(),
            collision_leaves: HashMap::new(),
            collision_branches: HashMap::new(),
            entries: HashMap::new(),
        }
    }
}

impl<K, V> Clone for OtpHamtMap<K, V> {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
            len: self.len,
        }
    }
}

impl<K, V> Default for OtpHamtMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> OtpHamtMap<K, V> {
    pub(crate) const fn new() -> Self {
        Self { root: None, len: 0 }
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Freeze the candidates under one exact 64-bit hash route.
    ///
    /// No key comparison occurs here. The returned route owns a path-shared
    /// map version and can survive an arbitrary number of bounded semantic
    /// comparison continuations without exposing `K`, `V`, or HAMT nodes.
    pub(crate) fn prepare_query_route(
        &self,
        hash: MapKeyHash64,
    ) -> Result<OtpHamtQueryRoute<K, V>, OtpHamtError<core::convert::Infallible>> {
        let probe = probe_point_query_route(self, hash)?;
        Ok(OtpHamtQueryRoute {
            map: self.clone(),
            hash,
            candidate_count: probe.candidate_count(),
            report: probe.report,
        })
    }

    pub(crate) fn build_preplanned<B>(
        rows: Vec<PreplannedRow<K, V>>,
        semantics: &B,
        workspace: &mut B::Workspace,
    ) -> Result<Self, OtpHamtBulkError<K, V, B::Error>>
    where
        B: BulkKeySemantics<K>,
    {
        let mut control = BulkPrepareControl::default();
        Self::build_preplanned_with_control(rows, semantics, workspace, &mut control)
    }

    fn build_preplanned_with_control<B>(
        rows: Vec<PreplannedRow<K, V>>,
        semantics: &B,
        workspace: &mut B::Workspace,
        control: &mut BulkPrepareControl,
    ) -> Result<Self, OtpHamtBulkError<K, V, B::Error>>
    where
        B: BulkKeySemantics<K>,
    {
        if rows.is_empty() {
            return Ok(Self::new());
        }
        let prepared = match prepare_bulk_build(&rows, semantics, workspace, control) {
            Ok(prepared) => prepared,
            Err(cause) => return Err(OtpHamtBulkError { cause, rows }),
        };
        Ok(prepared.commit(rows, control))
    }

    #[cfg(test)]
    pub(crate) fn build_preplanned_with_reserve_fault<B>(
        rows: Vec<PreplannedRow<K, V>>,
        semantics: &B,
        workspace: &mut B::Workspace,
        reserve_ordinal: usize,
    ) -> Result<Self, OtpHamtBulkError<K, V, B::Error>>
    where
        B: BulkKeySemantics<K>,
    {
        let mut control = BulkPrepareControl::fail_reserve(reserve_ordinal);
        Self::build_preplanned_with_control(rows, semantics, workspace, &mut control)
    }

    /// Borrowing point lookup.
    ///
    /// Identical routing to [`Self::get`], but the result borrows the retained
    /// leaf instead of cloning its `Arc`. Retained for the map owner a later
    /// cutover puts on this kernel: a `Term` read path only reads through the
    /// borrow and must not pay a refcount pair for it.
    pub(crate) fn get_ref<S>(
        &self,
        hash: MapKeyHash64,
        key: &K,
        semantics: &S,
        workspace: &mut S::Workspace,
    ) -> Result<OtpHamtBorrowedLookup<'_, K, V>, OtpHamtError<S::Error>>
    where
        S: KeySemantics<K>,
    {
        let Some(head) = self.root.as_deref() else {
            return Ok(OtpHamtBorrowedLookup {
                entry: None,
                report: OtpHamtPointReport { route_depth: 0 },
            });
        };
        let mut depth = 0;
        let mut route_depth = 1;
        let mut child = head_child(head, hash, depth)?;
        loop {
            let Some(current) = child else {
                return Ok(OtpHamtBorrowedLookup {
                    entry: None,
                    report: OtpHamtPointReport { route_depth },
                });
            };
            match current {
                Child::Entry(entry) => {
                    let found = entry.hash == hash
                        && semantics
                            .strict_eq(entry.key(), key, workspace)
                            .map_err(OtpHamtError::Semantic)?;
                    return Ok(OtpHamtBorrowedLookup {
                        entry: found.then_some(&**entry),
                        report: OtpHamtPointReport { route_depth },
                    });
                }
                Child::Collision(collision) => {
                    if collision.hash != hash {
                        return Ok(OtpHamtBorrowedLookup {
                            entry: None,
                            report: OtpHamtPointReport { route_depth },
                        });
                    }
                    for entry in &collision.entries {
                        if semantics
                            .strict_eq(entry.key(), key, workspace)
                            .map_err(OtpHamtError::Semantic)?
                        {
                            return Ok(OtpHamtBorrowedLookup {
                                entry: Some(&**entry),
                                report: OtpHamtPointReport { route_depth },
                            });
                        }
                    }
                    return Ok(OtpHamtBorrowedLookup {
                        entry: None,
                        report: OtpHamtPointReport { route_depth },
                    });
                }
                Child::Node(node) => {
                    depth = depth
                        .checked_add(1)
                        .ok_or(OtpHamtError::Invariant("route depth overflow"))?;
                    if depth >= LEVELS {
                        return Err(OtpHamtError::Invariant(
                            "bitmap node exceeds the 64-bit route",
                        ));
                    }
                    route_depth = depth + 1;
                    child = bitmap_child(node, hash, depth)?;
                }
            }
        }
    }

    pub(crate) fn get<S>(
        &self,
        hash: MapKeyHash64,
        key: &K,
        semantics: &S,
        workspace: &mut S::Workspace,
    ) -> OtpHamtGetResult<K, V, S::Error>
    where
        S: KeySemantics<K>,
    {
        let Some(head) = self.root.as_deref() else {
            return Ok(OtpHamtLookup {
                entry: None,
                report: OtpHamtPointReport { route_depth: 0 },
            });
        };
        let mut depth = 0;
        let mut route_depth = 1;
        let mut child = head_child(head, hash, depth)?;
        loop {
            let Some(current) = child else {
                return Ok(OtpHamtLookup {
                    entry: None,
                    report: OtpHamtPointReport { route_depth },
                });
            };
            match current {
                Child::Entry(entry) => {
                    if entry.hash == hash
                        && semantics
                            .strict_eq(entry.key(), key, workspace)
                            .map_err(OtpHamtError::Semantic)?
                    {
                        return Ok(OtpHamtLookup {
                            entry: Some(entry.clone()),
                            report: OtpHamtPointReport { route_depth },
                        });
                    }
                    return Ok(OtpHamtLookup {
                        entry: None,
                        report: OtpHamtPointReport { route_depth },
                    });
                }
                Child::Collision(collision) => {
                    if collision.hash != hash {
                        return Ok(OtpHamtLookup {
                            entry: None,
                            report: OtpHamtPointReport { route_depth },
                        });
                    }
                    for entry in &collision.entries {
                        if semantics
                            .strict_eq(entry.key(), key, workspace)
                            .map_err(OtpHamtError::Semantic)?
                        {
                            return Ok(OtpHamtLookup {
                                entry: Some(entry.clone()),
                                report: OtpHamtPointReport { route_depth },
                            });
                        }
                    }
                    return Ok(OtpHamtLookup {
                        entry: None,
                        report: OtpHamtPointReport { route_depth },
                    });
                }
                Child::Node(node) => {
                    depth = depth
                        .checked_add(1)
                        .ok_or(OtpHamtError::Invariant("route depth overflow"))?;
                    if depth >= LEVELS {
                        return Err(OtpHamtError::Invariant(
                            "bitmap node exceeds the 64-bit route",
                        ));
                    }
                    route_depth = depth + 1;
                    child = bitmap_child(node, hash, depth)?;
                }
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the private point transaction keeps owners and semantics inputs explicit"
    )]
    pub(crate) fn insert<S, I>(
        &self,
        hash: MapKeyHash64,
        key: K,
        value: V,
        policy: InsertPolicy,
        semantics: &S,
        workspace: &mut S::Workspace,
        value_identity: &I,
    ) -> Result<OtpHamtMutation<K, V>, OtpHamtInsertError<K, V, S::Error>>
    where
        S: KeySemantics<K>,
        I: ValueIdentity<V>,
    {
        self.insert_with_control(
            hash,
            key,
            value,
            policy,
            semantics,
            workspace,
            value_identity,
            InsertPrepareControl::default(),
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the fault selector is an extra test-only transaction input"
    )]
    fn insert_with_reserve_fault<S, I>(
        &self,
        hash: MapKeyHash64,
        key: K,
        value: V,
        policy: InsertPolicy,
        semantics: &S,
        workspace: &mut S::Workspace,
        value_identity: &I,
        reserve_ordinal: usize,
    ) -> Result<OtpHamtMutation<K, V>, OtpHamtInsertError<K, V, S::Error>>
    where
        S: KeySemantics<K>,
        I: ValueIdentity<V>,
    {
        self.insert_with_control(
            hash,
            key,
            value,
            policy,
            semantics,
            workspace,
            value_identity,
            InsertPrepareControl::fail_reserve(reserve_ordinal),
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the control is a separate private preflight authority"
    )]
    fn insert_with_control<S, I>(
        &self,
        hash: MapKeyHash64,
        key: K,
        value: V,
        policy: InsertPolicy,
        semantics: &S,
        workspace: &mut S::Workspace,
        value_identity: &I,
        mut control: InsertPrepareControl,
    ) -> Result<OtpHamtMutation<K, V>, OtpHamtInsertError<K, V, S::Error>>
    where
        S: KeySemantics<K>,
        I: ValueIdentity<V>,
    {
        if self.root.is_none() != (self.len == 0) {
            return Err(OtpHamtInsertError {
                cause: OtpHamtError::Invariant("point-insert root and length disagree"),
                key,
                value,
            });
        }
        let probe = match probe_point_insert(
            self,
            hash,
            &key,
            &value,
            policy,
            semantics,
            workspace,
            value_identity,
        ) {
            Ok(probe) => probe,
            Err(cause) => {
                return Err(OtpHamtInsertError { cause, key, value });
            }
        };
        let probe = match probe {
            PointInsertProbeResult::Unchanged(report) => {
                return Ok(OtpHamtMutation {
                    map: self.clone(),
                    previous: None,
                    inserted: false,
                    unused: Some((key, value)),
                    report,
                });
            }
            PointInsertProbeResult::Change(probe) => probe,
        };
        let incoming = Arc::new(Entry { hash, key, value });
        let change = match prepare_point_insert_change(self, hash, probe, &incoming, &mut control) {
            Ok(change) => change,
            Err(cause) => {
                let Entry {
                    hash: _,
                    key,
                    value,
                } = Arc::into_inner(incoming)
                    .expect("failed point-insert preparation releases every incoming clone");
                return Err(OtpHamtInsertError { cause, key, value });
            }
        };
        drop(incoming);
        Ok(change.commit())
    }

    pub(crate) fn remove<S>(
        &self,
        hash: MapKeyHash64,
        key: &K,
        semantics: &S,
        workspace: &mut S::Workspace,
    ) -> Result<OtpHamtRemoval<K, V>, OtpHamtError<S::Error>>
    where
        S: KeySemantics<K>,
    {
        self.remove_with_control(
            hash,
            key,
            semantics,
            workspace,
            RemovePrepareControl::default(),
        )
    }

    #[cfg(test)]
    fn remove_with_reserve_fault<S>(
        &self,
        hash: MapKeyHash64,
        key: &K,
        semantics: &S,
        workspace: &mut S::Workspace,
        reserve_ordinal: usize,
    ) -> Result<OtpHamtRemoval<K, V>, OtpHamtError<S::Error>>
    where
        S: KeySemantics<K>,
    {
        self.remove_with_control(
            hash,
            key,
            semantics,
            workspace,
            RemovePrepareControl::fail_reserve(reserve_ordinal),
        )
    }

    fn remove_with_control<S>(
        &self,
        hash: MapKeyHash64,
        key: &K,
        semantics: &S,
        workspace: &mut S::Workspace,
        control: RemovePrepareControl,
    ) -> Result<OtpHamtRemoval<K, V>, OtpHamtError<S::Error>>
    where
        S: KeySemantics<K>,
    {
        let mut control = control;
        match prepare_point_remove(self, hash, key, semantics, workspace, &mut control)? {
            PointRemovePreparation::Missing(report) => Ok(OtpHamtRemoval {
                map: self.clone(),
                removed: None,
                report,
            }),
            PointRemovePreparation::Found(found) => Ok(found.commit()),
        }
    }

    pub(crate) fn iter(&self) -> OtpHamtIter<'_, K, V> {
        OtpHamtIter::new(self, IterDirection::Forward)
    }

    pub(crate) fn iter_rev(&self) -> OtpHamtIter<'_, K, V> {
        OtpHamtIter::new(self, IterDirection::Reverse)
    }

    pub(crate) fn cursor(
        &self,
    ) -> Result<OtpHamtCursor<K, V>, OtpHamtError<core::convert::Infallible>> {
        OtpHamtCursor::new(self, IterDirection::Forward)
    }

    pub(crate) fn cursor_rev(
        &self,
    ) -> Result<OtpHamtCursor<K, V>, OtpHamtError<core::convert::Infallible>> {
        OtpHamtCursor::new(self, IterDirection::Reverse)
    }

    pub(crate) fn cursor_from_checkpoint(
        &self,
        checkpoint: OtpHamtCursorCheckpoint,
    ) -> Result<OtpHamtResumedCursor<K, V>, OtpHamtResumeError> {
        OtpHamtResumedCursor::new(self, checkpoint)
    }

    /// Resolve one opaque physical checkpoint without cloning node or entry owners.
    pub(crate) fn entry_from_checkpoint(
        &self,
        checkpoint: OtpHamtCursorCheckpoint,
    ) -> Result<&Entry<K, V>, OtpHamtResumeError> {
        let checkpoint = checkpoint.decode()?;
        if self.len != checkpoint.expected_len {
            return Err(OtpHamtResumeError::InvalidCheckpoint(
                "checkpoint map length does not match the supplied map",
            ));
        }
        let root = self
            .root
            .as_deref()
            .ok_or(OtpHamtResumeError::InvalidCheckpoint(
                "checkpoint cannot resolve in an empty map",
            ))?;
        let mut container = CursorContainerRef::Head(root);
        let mut internal_depth = 0_usize;
        for level in 0..checkpoint.route_depth {
            let ordinal = ((checkpoint.packed_path >> (level * BITS_PER_LEVEL as usize))
                & (FANOUT as u64 - 1)) as usize;
            let step = cursor_transition(container, ordinal, internal_depth, checkpoint.direction)
                .map_err(CursorCoreError::resumed)?;
            let final_route_level = level + 1 == checkpoint.route_depth;
            if !final_route_level {
                match step {
                    CursorTransitionRef::Bitmap(node, depth) => {
                        container = CursorContainerRef::Bitmap(node);
                        internal_depth = depth;
                    }
                    CursorTransitionRef::Entry(_)
                    | CursorTransitionRef::Collision(_)
                    | CursorTransitionRef::Exhausted => {
                        return Err(OtpHamtResumeError::InvalidCheckpoint(
                            "checkpoint path ends before its declared route depth",
                        ));
                    }
                }
                continue;
            }
            return match (checkpoint.kind, step) {
                (CursorCheckpointKind::Direct, CursorTransitionRef::Entry(entry)) => Ok(entry),
                (CursorCheckpointKind::Collision, CursorTransitionRef::Collision(collision)) => {
                    if checkpoint.collision_ordinal >= collision.entries.len() {
                        return Err(OtpHamtResumeError::InvalidCheckpoint(
                            "checkpoint collision ordinal is absent",
                        ));
                    }
                    validate_collision_sequence_root(&collision.entries)
                        .map_err(OtpHamtResumeError::Invariant)?;
                    let mut iter = CollisionSequenceIter::new(
                        &collision.entries,
                        checkpoint.direction,
                        checkpoint.collision_ordinal,
                    )
                    .map_err(|_| {
                        OtpHamtResumeError::Invariant(
                            "checkpoint collision path is structurally invalid",
                        )
                    })?;
                    let entry = iter.next_checked().map_err(|_| {
                        OtpHamtResumeError::Invariant(
                            "checkpoint collision path is structurally invalid",
                        )
                    })?;
                    match entry {
                        Some(entry) if entry.hash == collision.hash => Ok(entry),
                        Some(_) => Err(OtpHamtResumeError::Invariant(
                            "collision entry hash differs from its node",
                        )),
                        None => Err(OtpHamtResumeError::InvalidCheckpoint(
                            "checkpoint collision ordinal is absent",
                        )),
                    }
                }
                (CursorCheckpointKind::Direct, _) | (CursorCheckpointKind::Collision, _) => {
                    Err(OtpHamtResumeError::InvalidCheckpoint(
                        "checkpoint kind does not match its physical coordinate",
                    ))
                }
            };
        }
        Err(OtpHamtResumeError::InvalidCheckpoint(
            "checkpoint has no physical route",
        ))
    }

    pub(crate) fn physical_events(&self) -> OtpHamtPhysicalEvents<'_, K, V> {
        OtpHamtPhysicalEvents::new(self.root.as_deref())
    }

    /// Rebuild this map's exact physical topology while transforming leaves.
    ///
    /// HAMT depth is fixed by the 64-bit route, so the private recursive walk
    /// is bounded by [`LEVELS`]. The memo preserves allocation sharing across
    /// every map version passed through the same collection transaction.
    pub(crate) fn rewrite_shared_topology<E, F>(
        &self,
        memo: &mut OtpHamtTopologyRewriteMemo<K, V>,
        transform: &mut F,
    ) -> Result<Self, OtpHamtError<E>>
    where
        F: FnMut(&K, &V) -> Result<(K, V), E>,
    {
        let root = self
            .root
            .as_ref()
            .map(|root| rewrite_hamt_head(root, memo, transform))
            .transpose()?;
        Ok(Self {
            root,
            len: self.len,
        })
    }

    #[cfg(test)]
    pub(crate) fn head_is_array(&self) -> bool {
        matches!(self.root.as_deref(), Some(HeadNode::Array16(_)))
    }
}

fn rewrite_hamt_head<K, V, E, F>(
    source: &Arc<HeadNode<K, V>>,
    memo: &mut OtpHamtTopologyRewriteMemo<K, V>,
    transform: &mut F,
) -> Result<Arc<HeadNode<K, V>>, OtpHamtError<E>>
where
    F: FnMut(&K, &V) -> Result<(K, V), E>,
{
    let identity = match source.as_ref() {
        HeadNode::Bitmap(node) => node.children.as_ptr().addr(),
        HeadNode::Array16(children) => children.as_ptr().addr(),
    };
    if let Some(rewritten) = memo.heads.get(&identity) {
        return Ok(Arc::clone(rewritten));
    }
    memo.heads
        .try_reserve(1)
        .map_err(storage("HAMT topology rewrite head memo"))?;
    let rewritten = match source.as_ref() {
        HeadNode::Bitmap(node) => HeadNode::Bitmap(BitmapNode {
            bitmap: node.bitmap,
            children: rewrite_hamt_children(&node.children, memo, transform)?,
        }),
        HeadNode::Array16(children) => {
            HeadNode::Array16(rewrite_hamt_children(children, memo, transform)?)
        }
    };
    let rewritten = Arc::new(rewritten);
    memo.heads.insert(identity, Arc::clone(&rewritten));
    Ok(rewritten)
}

fn rewrite_hamt_children<K, V, E, F>(
    source: &[Child<K, V>],
    memo: &mut OtpHamtTopologyRewriteMemo<K, V>,
    transform: &mut F,
) -> Result<Box<[Child<K, V>]>, OtpHamtError<E>>
where
    F: FnMut(&K, &V) -> Result<(K, V), E>,
{
    let mut rewritten = exact_vec(source.len(), "HAMT topology rewrite children")?;
    for child in source {
        rewritten.push(match child {
            Child::Entry(entry) => Child::Entry(rewrite_hamt_entry(entry, memo, transform)?),
            Child::Node(node) => Child::Node(rewrite_hamt_bitmap(node, memo, transform)?),
            Child::Collision(collision) => {
                Child::Collision(rewrite_hamt_collision(collision, memo, transform)?)
            }
        });
    }
    Ok(rewritten.into_boxed_slice())
}

fn rewrite_hamt_bitmap<K, V, E, F>(
    source: &Arc<BitmapNode<K, V>>,
    memo: &mut OtpHamtTopologyRewriteMemo<K, V>,
    transform: &mut F,
) -> Result<Arc<BitmapNode<K, V>>, OtpHamtError<E>>
where
    F: FnMut(&K, &V) -> Result<(K, V), E>,
{
    let identity = source.children.as_ptr().addr();
    if let Some(rewritten) = memo.bitmaps.get(&identity) {
        return Ok(Arc::clone(rewritten));
    }
    let rewritten = Arc::new(BitmapNode {
        bitmap: source.bitmap,
        children: rewrite_hamt_children(&source.children, memo, transform)?,
    });
    memo.bitmaps
        .try_reserve(1)
        .map_err(storage("HAMT topology rewrite bitmap memo"))?;
    memo.bitmaps.insert(identity, Arc::clone(&rewritten));
    Ok(rewritten)
}

fn rewrite_hamt_collision<K, V, E, F>(
    source: &Arc<CollisionNode<K, V>>,
    memo: &mut OtpHamtTopologyRewriteMemo<K, V>,
    transform: &mut F,
) -> Result<Arc<CollisionNode<K, V>>, OtpHamtError<E>>
where
    F: FnMut(&K, &V) -> Result<(K, V), E>,
{
    let identity = Arc::as_ptr(source).addr();
    if let Some(rewritten) = memo.collisions.get(&identity) {
        return Ok(Arc::clone(rewritten));
    }
    validate_collision_sequence(&source.entries, source.hash).map_err(OtpHamtError::Invariant)?;
    memo.collisions
        .try_reserve(1)
        .map_err(storage("HAMT topology rewrite collision memo"))?;
    let root = rewrite_hamt_collision_sequence(&source.entries.root, memo, transform)?;
    let rewritten = Arc::new(CollisionNode {
        hash: source.hash,
        entries: CollisionSequence {
            len: source.entries.len,
            root,
        },
    });
    memo.collisions.insert(identity, Arc::clone(&rewritten));
    Ok(rewritten)
}

fn rewrite_hamt_collision_sequence<K, V, E, F>(
    source: &Arc<CollisionSequenceNode<K, V>>,
    memo: &mut OtpHamtTopologyRewriteMemo<K, V>,
    transform: &mut F,
) -> Result<Arc<CollisionSequenceNode<K, V>>, OtpHamtError<E>>
where
    F: FnMut(&K, &V) -> Result<(K, V), E>,
{
    let identity = Arc::as_ptr(source).addr();
    let retained = match source.as_ref() {
        CollisionSequenceNode::Leaf { .. } => memo.collision_leaves.get(&identity),
        CollisionSequenceNode::Branch { .. } => memo.collision_branches.get(&identity),
    };
    if let Some(rewritten) = retained {
        return Ok(Arc::clone(rewritten));
    }
    match source.as_ref() {
        CollisionSequenceNode::Leaf { entries } => {
            memo.collision_leaves
                .try_reserve(1)
                .map_err(storage("HAMT topology rewrite collision-leaf memo"))?;
            let mut rewritten = exact_vec(entries.len(), "HAMT topology rewrite collision leaf")?;
            for entry in entries {
                rewritten.push(rewrite_hamt_entry(entry, memo, transform)?);
            }
            let rewritten = Arc::new(CollisionSequenceNode::Leaf {
                entries: rewritten.into_boxed_slice(),
            });
            memo.collision_leaves
                .insert(identity, Arc::clone(&rewritten));
            Ok(rewritten)
        }
        CollisionSequenceNode::Branch {
            len,
            height,
            children,
        } => {
            let mut rewritten =
                exact_vec(children.len(), "HAMT topology rewrite collision branch")?;
            for child in children {
                rewritten.push(rewrite_hamt_collision_sequence(child, memo, transform)?);
            }
            let rewritten = Arc::new(CollisionSequenceNode::Branch {
                len: *len,
                height: *height,
                children: rewritten.into_boxed_slice(),
            });
            memo.collision_branches
                .try_reserve(1)
                .map_err(storage("HAMT topology rewrite collision-branch memo"))?;
            memo.collision_branches
                .insert(identity, Arc::clone(&rewritten));
            Ok(rewritten)
        }
    }
}

fn rewrite_hamt_entry<K, V, E, F>(
    source: &Arc<Entry<K, V>>,
    memo: &mut OtpHamtTopologyRewriteMemo<K, V>,
    transform: &mut F,
) -> Result<Arc<Entry<K, V>>, OtpHamtError<E>>
where
    F: FnMut(&K, &V) -> Result<(K, V), E>,
{
    let identity = Arc::as_ptr(source).addr();
    if let Some(rewritten) = memo.entries.get(&identity) {
        return Ok(Arc::clone(rewritten));
    }
    memo.entries
        .try_reserve(1)
        .map_err(storage("HAMT topology rewrite entry memo"))?;
    let (key, value) = transform(source.key(), source.value()).map_err(OtpHamtError::Semantic)?;
    let rewritten = Arc::new(Entry {
        hash: source.hash,
        key,
        value,
    });
    memo.entries.insert(identity, Arc::clone(&rewritten));
    Ok(rewritten)
}

enum OtpHamtConsumingItem<K, V> {
    Head(Arc<HeadNode<K, V>>),
    Bitmap(Arc<BitmapNode<K, V>>),
    Collision(Arc<CollisionNode<K, V>>),
    CollisionSequence(Arc<CollisionSequenceNode<K, V>>),
    Entry(Arc<Entry<K, V>>),
}

/// Detached scratch accounting for one successful consuming traversal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OtpHamtConsumingReport {
    pub(crate) visitor_inline_bytes: usize,
    pub(crate) inline_frontier_capacity: usize,
    pub(crate) frontier_peak: usize,
    pub(crate) spill_capacity: usize,
    pub(crate) spill_known_payload_bytes: usize,
    pub(crate) allocator_header_bytes: Option<usize>,
    pub(crate) rss_bytes: Option<usize>,
}

/// Safe consuming visitor used only by the persistent Store terminal.
///
/// Shared allocations release one owner edge. Uniquely owned containers are
/// opened with [`Arc::into_inner`] and appended to one explicit caller-owned
/// worklist. The visitor invokes its callback only for a uniquely owned entry,
/// after all structural owner decisions are complete. It exposes no borrowed
/// traversal, node, entry, or mutation capability. The inline frontier is
/// fixed. A wider frontier may allocate through `SmallVec`; allocation failure
/// therefore aborts outside Rust unwind containment. The callback must contain
/// every user destructor panic so no unwind can leave owned work pending.
pub(crate) struct OtpHamtConsumingVisitor<K, V> {
    work: SmallVec<[OtpHamtConsumingItem<K, V>; 32]>,
    frontier_peak: usize,
}

impl<K, V> OtpHamtConsumingVisitor<K, V> {
    pub(crate) fn new(map: OtpHamtMap<K, V>) -> Self {
        let OtpHamtMap { root, len: _ } = map;
        let mut work = SmallVec::new();
        if let Some(root) = root {
            work.push(OtpHamtConsumingItem::Head(root));
        }
        let frontier_peak = work.len();
        Self {
            work,
            frontier_peak,
        }
    }

    pub(crate) fn push_map(&mut self, map: OtpHamtMap<K, V>) {
        let OtpHamtMap { root, len: _ } = map;
        if let Some(root) = root {
            self.work.push(OtpHamtConsumingItem::Head(root));
            self.observe_frontier();
        }
    }

    pub(crate) fn drain(
        &mut self,
        mut consume_entry: impl FnMut(K, V, &mut Self),
    ) -> OtpHamtConsumingReport {
        while let Some(item) = self.work.pop() {
            match item {
                OtpHamtConsumingItem::Head(owner) => {
                    let Some(head) = Arc::into_inner(owner) else {
                        continue;
                    };
                    match head {
                        HeadNode::Bitmap(node) => self.push_children(node.children),
                        HeadNode::Array16(children) => self.push_children(children),
                    }
                }
                OtpHamtConsumingItem::Bitmap(owner) => {
                    let Some(node) = Arc::into_inner(owner) else {
                        continue;
                    };
                    self.push_children(node.children);
                }
                OtpHamtConsumingItem::Collision(owner) => {
                    let Some(node) = Arc::into_inner(owner) else {
                        continue;
                    };
                    self.work
                        .push(OtpHamtConsumingItem::CollisionSequence(node.entries.root));
                    self.observe_frontier();
                }
                OtpHamtConsumingItem::CollisionSequence(owner) => {
                    let Some(node) = Arc::into_inner(owner) else {
                        continue;
                    };
                    match node {
                        CollisionSequenceNode::Leaf { entries } => self.work.extend(
                            entries
                                .into_vec()
                                .into_iter()
                                .map(OtpHamtConsumingItem::Entry),
                        ),
                        CollisionSequenceNode::Branch { children, .. } => self.work.extend(
                            children
                                .into_vec()
                                .into_iter()
                                .map(OtpHamtConsumingItem::CollisionSequence),
                        ),
                    }
                    self.observe_frontier();
                }
                OtpHamtConsumingItem::Entry(owner) => {
                    let Some(entry) = Arc::into_inner(owner) else {
                        continue;
                    };
                    let Entry {
                        hash: _,
                        key,
                        value,
                    } = entry;
                    consume_entry(key, value, self);
                }
            }
        }
        self.report()
    }

    fn push_children(&mut self, children: Box<[Child<K, V>]>) {
        self.work
            .extend(children.into_vec().into_iter().map(|child| match child {
                Child::Entry(entry) => OtpHamtConsumingItem::Entry(entry),
                Child::Node(node) => OtpHamtConsumingItem::Bitmap(node),
                Child::Collision(collision) => OtpHamtConsumingItem::Collision(collision),
            }));
        self.observe_frontier();
    }

    fn observe_frontier(&mut self) {
        self.frontier_peak = self.frontier_peak.max(self.work.len());
    }

    fn report(&self) -> OtpHamtConsumingReport {
        let spill_capacity = if self.work.spilled() {
            self.work.capacity()
        } else {
            0
        };
        OtpHamtConsumingReport {
            visitor_inline_bytes: size_of::<Self>(),
            inline_frontier_capacity: 32,
            frontier_peak: self.frontier_peak,
            spill_capacity,
            spill_known_payload_bytes: spill_capacity
                .checked_mul(size_of::<OtpHamtConsumingItem<K, V>>())
                .expect("consuming frontier byte count fits usize"),
            allocator_header_bytes: None,
            rss_bytes: None,
        }
    }
}

/// Completed persistent point mutation.
pub(crate) struct OtpHamtMutation<K, V> {
    pub(crate) map: OtpHamtMap<K, V>,
    pub(crate) previous: Option<Arc<Entry<K, V>>>,
    pub(crate) inserted: bool,
    pub(crate) report: OtpHamtPointReport,
    unused: Option<(K, V)>,
}

pub(crate) struct OtpHamtMutationParts<K, V> {
    pub(crate) map: OtpHamtMap<K, V>,
    pub(crate) previous: Option<Arc<Entry<K, V>>>,
    pub(crate) inserted: bool,
    pub(crate) report: OtpHamtPointReport,
    pub(crate) unused: Option<(K, V)>,
}

impl<K, V> OtpHamtMutation<K, V> {
    pub(crate) fn into_parts(self) -> OtpHamtMutationParts<K, V> {
        OtpHamtMutationParts {
            map: self.map,
            previous: self.previous,
            inserted: self.inserted,
            report: self.report,
            unused: self.unused,
        }
    }

    pub(crate) fn into_unused(self) -> Option<(K, V)> {
        self.unused
    }
}

/// Completed persistent removal.
pub(crate) struct OtpHamtRemoval<K, V> {
    pub(crate) map: OtpHamtMap<K, V>,
    pub(crate) removed: Option<Arc<Entry<K, V>>>,
    pub(crate) report: OtpHamtPointReport,
}

/// Completed removal whose selected physical candidate must be present.
pub(crate) struct OtpHamtSelectedRemoval<K, V> {
    pub(crate) map: OtpHamtMap<K, V>,
    pub(crate) removed: Arc<Entry<K, V>>,
    pub(crate) report: OtpHamtPointReport,
}

#[derive(Default)]
struct InsertPrepareControl {
    next_reserve: usize,
    fail_reserve: Option<usize>,
}

impl InsertPrepareControl {
    #[cfg(test)]
    const fn fail_reserve(reserve_ordinal: usize) -> Self {
        Self {
            next_reserve: 0,
            fail_reserve: Some(reserve_ordinal),
        }
    }

    fn reserve<T, E>(
        &mut self,
        len: usize,
        stage: &'static str,
    ) -> Result<Vec<T>, OtpHamtError<E>> {
        let ordinal = self.next_reserve;
        self.next_reserve = self
            .next_reserve
            .checked_add(1)
            .ok_or(OtpHamtError::Invariant(
                "point-insert reserve ordinal overflow",
            ))?;
        if self.fail_reserve == Some(ordinal) {
            return Err(OtpHamtError::Storage(stage));
        }
        exact_vec(len, stage)
    }
}

impl CollisionSequencePrepareControl for InsertPrepareControl {
    fn reserve_sequence<T, E>(
        &mut self,
        len: usize,
        stage: &'static str,
    ) -> Result<Vec<T>, OtpHamtError<E>> {
        self.reserve(len, stage)
    }
}

#[derive(Default)]
struct RemovePrepareControl {
    next_reserve: usize,
    fail_reserve: Option<usize>,
}

impl RemovePrepareControl {
    #[cfg(test)]
    const fn fail_reserve(reserve_ordinal: usize) -> Self {
        Self {
            next_reserve: 0,
            fail_reserve: Some(reserve_ordinal),
        }
    }

    fn reserve<T, E>(
        &mut self,
        len: usize,
        stage: &'static str,
    ) -> Result<Vec<T>, OtpHamtError<E>> {
        let ordinal = self.next_reserve;
        self.next_reserve = self
            .next_reserve
            .checked_add(1)
            .ok_or(OtpHamtError::Invariant(
                "point-remove reserve ordinal overflow",
            ))?;
        if self.fail_reserve == Some(ordinal) {
            return Err(OtpHamtError::Storage(stage));
        }
        exact_vec(len, stage)
    }
}

impl CollisionSequencePrepareControl for RemovePrepareControl {
    fn reserve_sequence<T, E>(
        &mut self,
        len: usize,
        stage: &'static str,
    ) -> Result<Vec<T>, OtpHamtError<E>> {
        self.reserve(len, stage)
    }
}

#[derive(Default)]
struct BulkPrepareControl {
    next_reserve: usize,
    fail_reserve: Option<usize>,
    strict_sort_comparisons: usize,
    route_sort_comparisons: usize,
    strict_validation_visits: usize,
    hamt_validation_visits: usize,
    topology_visits: usize,
    topology_emission_visits: usize,
    #[cfg(test)]
    commit_visits: usize,
}

impl BulkPrepareControl {
    #[cfg(test)]
    const fn fail_reserve(reserve_ordinal: usize) -> Self {
        Self {
            next_reserve: 0,
            fail_reserve: Some(reserve_ordinal),
            strict_sort_comparisons: 0,
            route_sort_comparisons: 0,
            strict_validation_visits: 0,
            hamt_validation_visits: 0,
            topology_visits: 0,
            topology_emission_visits: 0,
            #[cfg(test)]
            commit_visits: 0,
        }
    }

    fn reserve<T, E>(
        &mut self,
        len: usize,
        stage: &'static str,
    ) -> Result<Vec<T>, OtpHamtError<E>> {
        let ordinal = self.next_reserve;
        self.next_reserve = self
            .next_reserve
            .checked_add(1)
            .ok_or(OtpHamtError::Invariant("bulk reserve ordinal overflow"))?;
        if self.fail_reserve == Some(ordinal) {
            return Err(OtpHamtError::Storage(stage));
        }
        exact_vec(len, stage)
    }
}

impl CollisionSequencePrepareControl for BulkPrepareControl {
    fn reserve_sequence<T, E>(
        &mut self,
        len: usize,
        stage: &'static str,
    ) -> Result<Vec<T>, OtpHamtError<E>> {
        self.reserve(len, stage)
    }
}

enum BorrowedLayer<'a, K, V> {
    HeadBitmap {
        node: &'a BitmapNode<K, V>,
        index: usize,
    },
    HeadArray16 {
        children: &'a [Child<K, V>],
        index: usize,
    },
    Bitmap {
        node: &'a BitmapNode<K, V>,
        index: usize,
    },
}

struct BorrowedPath<'a, K, V> {
    layers: [Option<BorrowedLayer<'a, K, V>>; LEVELS],
    len: usize,
}

impl<'a, K, V> BorrowedPath<'a, K, V> {
    fn new() -> Self {
        Self {
            layers: std::array::from_fn(|_| None),
            len: 0,
        }
    }

    fn push<E>(&mut self, layer: BorrowedLayer<'a, K, V>) -> Result<(), OtpHamtError<E>> {
        let slot = self
            .layers
            .get_mut(self.len)
            .ok_or(OtpHamtError::Invariant(
                "point-insert path exceeds route depth",
            ))?;
        *slot = Some(layer);
        self.len += 1;
        Ok(())
    }
}

enum ProbeAction<'a, K, V> {
    RootEmpty,
    MissingHeadBitmap {
        node: &'a BitmapNode<K, V>,
        bit: u16,
        index: usize,
    },
    MissingBitmap {
        node: &'a BitmapNode<K, V>,
        bit: u16,
        index: usize,
    },
    ReplaceEntry {
        existing: &'a Arc<Entry<K, V>>,
    },
    FirstCollision {
        existing: &'a Arc<Entry<K, V>>,
        incoming_first: bool,
    },
    CollisionReplace {
        collision: &'a Arc<CollisionNode<K, V>>,
        index: usize,
        existing: &'a Arc<Entry<K, V>>,
    },
    CollisionInsert {
        collision: &'a Arc<CollisionNode<K, V>>,
        index: usize,
    },
    JoinDistinct {
        current: &'a Child<K, V>,
        current_hash: MapKeyHash64,
    },
}

struct PointInsertProbe<'a, K, V> {
    path: BorrowedPath<'a, K, V>,
    action: ProbeAction<'a, K, V>,
    inserted: bool,
    report: OtpHamtPointReport,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the fixed inline route must not add an allocator-abort box"
)]
enum PointInsertProbeResult<'a, K, V> {
    Unchanged(OtpHamtPointReport),
    Change(PointInsertProbe<'a, K, V>),
}

fn validate_bitmap<K, V, E>(
    node: &BitmapNode<K, V>,
    location: &'static str,
) -> Result<(), OtpHamtError<E>> {
    if node.bitmap == 0 || node.children.len() != node.bitmap.count_ones() as usize {
        return Err(OtpHamtError::Invariant(location));
    }
    Ok(())
}

fn missing_probe<'a, K, V, E>(
    path: BorrowedPath<'a, K, V>,
    action: ProbeAction<'a, K, V>,
    policy: InsertPolicy,
    report: OtpHamtPointReport,
) -> Result<PointInsertProbeResult<'a, K, V>, OtpHamtError<E>> {
    if policy == InsertPolicy::UpdateExisting {
        return Err(OtpHamtError::MissingKey);
    }
    Ok(PointInsertProbeResult::Change(PointInsertProbe {
        path,
        action,
        inserted: true,
        report,
    }))
}

fn existing_probe<'a, K, V, I, E>(
    path: BorrowedPath<'a, K, V>,
    action: ProbeAction<'a, K, V>,
    existing: &'a Arc<Entry<K, V>>,
    incoming_value: &V,
    policy: InsertPolicy,
    value_identity: &I,
    report: OtpHamtPointReport,
) -> Result<PointInsertProbeResult<'a, K, V>, OtpHamtError<E>>
where
    I: ValueIdentity<V>,
{
    if policy == InsertPolicy::RejectExisting {
        return Err(OtpHamtError::DuplicateKey);
    }
    if value_identity.identical(existing.value(), incoming_value) {
        return Ok(PointInsertProbeResult::Unchanged(report));
    }
    Ok(PointInsertProbeResult::Change(PointInsertProbe {
        path,
        action,
        inserted: false,
        report,
    }))
}

#[allow(
    clippy::too_many_arguments,
    reason = "borrowed preflight keeps every source and semantic input explicit"
)]
fn probe_point_insert<'a, K, V, S, I>(
    map: &'a OtpHamtMap<K, V>,
    hash: MapKeyHash64,
    key: &K,
    value: &V,
    policy: InsertPolicy,
    semantics: &S,
    workspace: &mut S::Workspace,
    value_identity: &I,
) -> Result<PointInsertProbeResult<'a, K, V>, OtpHamtError<S::Error>>
where
    S: KeySemantics<K>,
    I: ValueIdentity<V>,
{
    let Some(head) = map.root.as_deref() else {
        return missing_probe(
            BorrowedPath::new(),
            ProbeAction::RootEmpty,
            policy,
            OtpHamtPointReport { route_depth: 0 },
        );
    };
    let mut path = BorrowedPath::new();
    let mut depth = 0;
    let mut report = OtpHamtPointReport { route_depth: 1 };
    let mut current = match head {
        HeadNode::Bitmap(node) => {
            validate_bitmap(node, "invalid point-insert head bitmap")?;
            let bit = route_bit(hash, depth);
            let index = packed_index(node.bitmap, bit);
            if node.bitmap & bit == 0 {
                return missing_probe(
                    path,
                    ProbeAction::MissingHeadBitmap { node, bit, index },
                    policy,
                    report,
                );
            }
            let current = node
                .children
                .get(index)
                .ok_or(OtpHamtError::Invariant("point-insert head child is absent"))?;
            path.push(BorrowedLayer::HeadBitmap { node, index })?;
            current
        }
        HeadNode::Array16(children) => {
            if children.len() != FANOUT {
                return Err(OtpHamtError::Invariant(
                    "point-insert array head is not full",
                ));
            }
            let index = route_index(hash, depth);
            let current = children.get(index).ok_or(OtpHamtError::Invariant(
                "point-insert array child is absent",
            ))?;
            path.push(BorrowedLayer::HeadArray16 { children, index })?;
            current
        }
    };

    loop {
        match current {
            Child::Entry(existing) => {
                if existing.hash == hash
                    && semantics
                        .strict_eq(existing.key(), key, workspace)
                        .map_err(OtpHamtError::Semantic)?
                {
                    return existing_probe(
                        path,
                        ProbeAction::ReplaceEntry { existing },
                        existing,
                        value,
                        policy,
                        value_identity,
                        report,
                    );
                }
                if policy == InsertPolicy::UpdateExisting {
                    return Err(OtpHamtError::MissingKey);
                }
                let action = if existing.hash == hash {
                    let order = semantics
                        .compare(existing.key(), key, workspace)
                        .map_err(OtpHamtError::Semantic)?;
                    ProbeAction::FirstCollision {
                        existing,
                        incoming_first: order == Ordering::Greater,
                    }
                } else {
                    ProbeAction::JoinDistinct {
                        current,
                        current_hash: existing.hash,
                    }
                };
                return Ok(PointInsertProbeResult::Change(PointInsertProbe {
                    path,
                    action,
                    inserted: true,
                    report,
                }));
            }
            Child::Collision(collision) => {
                validate_collision_sequence(&collision.entries, collision.hash)
                    .map_err(OtpHamtError::Invariant)?;
                if collision.hash != hash {
                    if policy == InsertPolicy::UpdateExisting {
                        return Err(OtpHamtError::MissingKey);
                    }
                    return Ok(PointInsertProbeResult::Change(PointInsertProbe {
                        path,
                        action: ProbeAction::JoinDistinct {
                            current,
                            current_hash: collision.hash,
                        },
                        inserted: true,
                        report,
                    }));
                }

                let mut exact = None;
                for (index, entry) in collision.entries.iter().enumerate() {
                    if semantics
                        .strict_eq(entry.key(), key, workspace)
                        .map_err(OtpHamtError::Semantic)?
                        && exact.replace((index, entry)).is_some()
                    {
                        return Err(OtpHamtError::Invariant(
                            "collision node contains duplicate strict keys",
                        ));
                    }
                }
                if let Some((index, existing)) = exact {
                    return existing_probe(
                        path,
                        ProbeAction::CollisionReplace {
                            collision,
                            index,
                            existing,
                        },
                        existing,
                        value,
                        policy,
                        value_identity,
                        report,
                    );
                }
                if policy == InsertPolicy::UpdateExisting {
                    return Err(OtpHamtError::MissingKey);
                }
                let mut index = collision.entries.len();
                for (position, entry) in collision.entries.iter().enumerate() {
                    if semantics
                        .compare(entry.key(), key, workspace)
                        .map_err(OtpHamtError::Semantic)?
                        == Ordering::Greater
                    {
                        index = position;
                        break;
                    }
                }
                return Ok(PointInsertProbeResult::Change(PointInsertProbe {
                    path,
                    action: ProbeAction::CollisionInsert { collision, index },
                    inserted: true,
                    report,
                }));
            }
            Child::Node(node) => {
                depth = depth
                    .checked_add(1)
                    .ok_or(OtpHamtError::Invariant("point-insert route depth overflow"))?;
                if depth >= LEVELS {
                    return Err(OtpHamtError::Invariant(
                        "point-insert node exceeds the 64-bit route",
                    ));
                }
                report.route_depth = depth + 1;
                validate_bitmap(node, "invalid point-insert internal bitmap")?;
                let bit = route_bit(hash, depth);
                let index = packed_index(node.bitmap, bit);
                if node.bitmap & bit == 0 {
                    return missing_probe(
                        path,
                        ProbeAction::MissingBitmap { node, bit, index },
                        policy,
                        report,
                    );
                }
                current = node.children.get(index).ok_or(OtpHamtError::Invariant(
                    "point-insert bitmap child is absent",
                ))?;
                path.push(BorrowedLayer::Bitmap { node, index })?;
            }
        }
    }
}

enum PreparedLayer<K, V> {
    HeadBitmap {
        bitmap: u16,
        children: Vec<Child<K, V>>,
        index: usize,
    },
    HeadArray16 {
        children: Vec<Child<K, V>>,
        index: usize,
    },
    Bitmap {
        bitmap: u16,
        children: Vec<Child<K, V>>,
        index: usize,
    },
}

struct PreparedPath<K, V> {
    layers: [Option<PreparedLayer<K, V>>; LEVELS],
    len: usize,
}

impl<K, V> PreparedPath<K, V> {
    fn pop(&mut self) -> Option<PreparedLayer<K, V>> {
        self.len = self.len.checked_sub(1)?;
        self.layers[self.len].take()
    }
}

enum PreparedSplitLayer<K, V> {
    Shared {
        bit: u16,
        children: Vec<Child<K, V>>,
    },
    Branch {
        current_first: bool,
        bitmap: u16,
        children: Vec<Child<K, V>>,
    },
}

struct PreparedSplit<K, V> {
    layers: [Option<PreparedSplitLayer<K, V>>; LEVELS],
    len: usize,
}

impl<K, V> PreparedSplit<K, V> {
    fn pop(&mut self) -> Option<PreparedSplitLayer<K, V>> {
        self.len = self.len.checked_sub(1)?;
        self.layers[self.len].take()
    }

    fn commit(mut self, current: Child<K, V>, incoming: Child<K, V>) -> Child<K, V> {
        let branch = self
            .pop()
            .expect("prepared split includes its divergence branch");
        let PreparedSplitLayer::Branch {
            current_first,
            bitmap,
            mut children,
        } = branch
        else {
            panic!("last prepared split layer is the divergence branch");
        };
        if current_first {
            children.push(current);
            children.push(incoming);
        } else {
            children.push(incoming);
            children.push(current);
        }
        let mut child = Child::Node(Arc::new(BitmapNode {
            bitmap,
            children: finish_prepared_box(children),
        }));
        while let Some(layer) = self.pop() {
            let PreparedSplitLayer::Shared { bit, mut children } = layer else {
                panic!("only one prepared split divergence branch exists");
            };
            children.push(child);
            child = Child::Node(Arc::new(BitmapNode {
                bitmap: bit,
                children: finish_prepared_box(children),
            }));
        }
        child
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the prepared split stays inline across the infallible commit"
)]
enum PreparedLeaf<K, V> {
    RootEmpty {
        bit: u16,
        children: Vec<Child<K, V>>,
    },
    MissingHeadBitmap {
        bitmap: u16,
        bit: u16,
        index: usize,
        children: Vec<Child<K, V>>,
    },
    MissingBitmap {
        bitmap: u16,
        bit: u16,
        index: usize,
        children: Vec<Child<K, V>>,
    },
    ReplaceEntry,
    Collision {
        collision: Arc<CollisionNode<K, V>>,
    },
    JoinDistinct {
        current: Child<K, V>,
        split: PreparedSplit<K, V>,
    },
}

enum PreparedAssembly<K, V> {
    Head(Arc<HeadNode<K, V>>),
    Child(Child<K, V>),
}

impl<K, V> PreparedLeaf<K, V> {
    fn commit(self, incoming: Arc<Entry<K, V>>) -> PreparedAssembly<K, V> {
        match self {
            Self::RootEmpty { bit, mut children } => {
                children.push(Child::Entry(incoming));
                PreparedAssembly::Head(Arc::new(HeadNode::Bitmap(BitmapNode {
                    bitmap: bit,
                    children: finish_prepared_box(children),
                })))
            }
            Self::MissingHeadBitmap {
                bitmap,
                bit,
                index,
                mut children,
            } => {
                children.insert(index, Child::Entry(incoming));
                let bitmap = bitmap | bit;
                let children = finish_prepared_box(children);
                let head = if bitmap == FULL_BITMAP {
                    assert_eq!(children.len(), FANOUT);
                    HeadNode::Array16(children)
                } else {
                    HeadNode::Bitmap(BitmapNode { bitmap, children })
                };
                PreparedAssembly::Head(Arc::new(head))
            }
            Self::MissingBitmap {
                bitmap,
                bit,
                index,
                mut children,
            } => {
                children.insert(index, Child::Entry(incoming));
                PreparedAssembly::Child(Child::Node(Arc::new(BitmapNode {
                    bitmap: bitmap | bit,
                    children: finish_prepared_box(children),
                })))
            }
            Self::ReplaceEntry => PreparedAssembly::Child(Child::Entry(incoming)),
            Self::Collision { collision } => {
                let _ = incoming;
                PreparedAssembly::Child(Child::Collision(collision))
            }
            Self::JoinDistinct { current, split } => {
                PreparedAssembly::Child(split.commit(current, Child::Entry(incoming)))
            }
        }
    }
}

struct PreparedPointInsert<K, V> {
    path: PreparedPath<K, V>,
    leaf: PreparedLeaf<K, V>,
    previous: Option<Arc<Entry<K, V>>>,
    inserted: bool,
    len: usize,
    report: OtpHamtPointReport,
    incoming: Arc<Entry<K, V>>,
}

impl<K, V> PreparedPointInsert<K, V> {
    /// Commit owns no fallible collection operation. `Arc::new` control blocks
    /// remain Rust's ordinary allocator-abort boundary.
    fn commit(mut self) -> OtpHamtMutation<K, V> {
        let mut assembly = self.leaf.commit(Arc::clone(&self.incoming));
        while let Some(layer) = self.path.pop() {
            let PreparedAssembly::Child(child) = assembly else {
                panic!("prepared head has no ancestor");
            };
            assembly = match layer {
                PreparedLayer::HeadBitmap {
                    bitmap,
                    mut children,
                    index,
                } => {
                    children[index] = child;
                    PreparedAssembly::Head(Arc::new(HeadNode::Bitmap(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    })))
                }
                PreparedLayer::HeadArray16 {
                    mut children,
                    index,
                } => {
                    children[index] = child;
                    PreparedAssembly::Head(Arc::new(HeadNode::Array16(finish_prepared_box(
                        children,
                    ))))
                }
                PreparedLayer::Bitmap {
                    bitmap,
                    mut children,
                    index,
                } => {
                    children[index] = child;
                    PreparedAssembly::Child(Child::Node(Arc::new(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    })))
                }
            };
        }
        let PreparedAssembly::Head(root) = assembly else {
            panic!("prepared point insert did not rebuild its head");
        };
        OtpHamtMutation {
            map: OtpHamtMap {
                root: Some(root),
                len: self.len,
            },
            previous: self.previous,
            inserted: self.inserted,
            unused: None,
            report: self.report,
        }
    }
}

fn finish_prepared_box<T>(values: Vec<T>) -> Box<[T]> {
    assert_eq!(values.len(), values.capacity());
    values.into_boxed_slice()
}

fn clone_children_with_spare<K, V, E>(
    children: &[Child<K, V>],
    spare: usize,
    stage: &'static str,
    control: &mut InsertPrepareControl,
) -> Result<Vec<Child<K, V>>, OtpHamtError<E>> {
    let len = children
        .len()
        .checked_add(spare)
        .ok_or(OtpHamtError::Invariant("prepared child capacity overflow"))?;
    let mut prepared = control.reserve(len, stage)?;
    prepared.extend_from_slice(children);
    Ok(prepared)
}

fn clone_entries_with_spare<K, V, E>(
    entries: &[Arc<Entry<K, V>>],
    spare: usize,
    stage: &'static str,
    control: &mut InsertPrepareControl,
) -> Result<Vec<Arc<Entry<K, V>>>, OtpHamtError<E>> {
    let len = entries
        .len()
        .checked_add(spare)
        .ok_or(OtpHamtError::Invariant(
            "prepared collision capacity overflow",
        ))?;
    let mut prepared = control.reserve(len, stage)?;
    prepared.extend_from_slice(entries);
    Ok(prepared)
}

fn prepare_path<K, V, E>(
    borrowed: BorrowedPath<'_, K, V>,
    control: &mut InsertPrepareControl,
) -> Result<PreparedPath<K, V>, OtpHamtError<E>> {
    let mut prepared = PreparedPath {
        layers: std::array::from_fn(|_| None),
        len: borrowed.len,
    };
    for position in (0..borrowed.len).rev() {
        let layer = borrowed.layers[position]
            .as_ref()
            .ok_or(OtpHamtError::Invariant(
                "borrowed point-insert path has a hole",
            ))?;
        prepared.layers[position] = Some(match layer {
            BorrowedLayer::HeadBitmap { node, index } => PreparedLayer::HeadBitmap {
                bitmap: node.bitmap,
                children: clone_children_with_spare(
                    &node.children,
                    0,
                    "point-insert head path",
                    control,
                )?,
                index: *index,
            },
            BorrowedLayer::HeadArray16 { children, index } => PreparedLayer::HeadArray16 {
                children: clone_children_with_spare(
                    children,
                    0,
                    "point-insert array path",
                    control,
                )?,
                index: *index,
            },
            BorrowedLayer::Bitmap { node, index } => PreparedLayer::Bitmap {
                bitmap: node.bitmap,
                children: clone_children_with_spare(
                    &node.children,
                    0,
                    "point-insert bitmap path",
                    control,
                )?,
                index: *index,
            },
        });
    }
    Ok(prepared)
}

fn prepare_split<K, V, E>(
    current_hash: MapKeyHash64,
    incoming_hash: MapKeyHash64,
    start_depth: usize,
    control: &mut InsertPrepareControl,
) -> Result<PreparedSplit<K, V>, OtpHamtError<E>> {
    if current_hash == incoming_hash {
        return Err(OtpHamtError::Invariant(
            "equal hashes cannot enter a distinct-route split",
        ));
    }
    let mut divergence = None;
    for depth in start_depth..LEVELS {
        if route_bit(current_hash, depth) != route_bit(incoming_hash, depth) {
            divergence = Some(depth);
            break;
        }
    }
    let divergence = divergence.ok_or(OtpHamtError::Invariant(
        "distinct hashes exhausted their prepared split route",
    ))?;
    let len = divergence
        .checked_sub(start_depth)
        .and_then(|shared| shared.checked_add(1))
        .ok_or(OtpHamtError::Invariant("prepared split length overflow"))?;
    let mut prepared = PreparedSplit {
        layers: std::array::from_fn(|_| None),
        len,
    };
    for position in (0..len).rev() {
        let depth = start_depth + position;
        let current_bit = route_bit(current_hash, depth);
        let incoming_bit = route_bit(incoming_hash, depth);
        prepared.layers[position] = Some(if depth == divergence {
            PreparedSplitLayer::Branch {
                current_first: current_bit < incoming_bit,
                bitmap: current_bit | incoming_bit,
                children: control.reserve(2, "point-insert split branch")?,
            }
        } else {
            PreparedSplitLayer::Shared {
                bit: current_bit,
                children: control.reserve(1, "point-insert split route")?,
            }
        });
    }
    Ok(prepared)
}

fn prepare_point_insert_change<K, V, E>(
    map: &OtpHamtMap<K, V>,
    hash: MapKeyHash64,
    probe: PointInsertProbe<'_, K, V>,
    incoming: &Arc<Entry<K, V>>,
    control: &mut InsertPrepareControl,
) -> Result<PreparedPointInsert<K, V>, OtpHamtError<E>> {
    let len = if probe.inserted {
        map.len
            .checked_add(1)
            .ok_or(OtpHamtError::Invariant("map length overflow"))?
    } else {
        map.len
    };
    let mut previous = None;
    let leaf = match probe.action {
        ProbeAction::RootEmpty => PreparedLeaf::RootEmpty {
            bit: route_bit(hash, 0),
            children: control.reserve(1, "point-insert first head")?,
        },
        ProbeAction::MissingHeadBitmap { node, bit, index } => PreparedLeaf::MissingHeadBitmap {
            bitmap: node.bitmap,
            bit,
            index,
            children: clone_children_with_spare(
                &node.children,
                1,
                "point-insert head insertion",
                control,
            )?,
        },
        ProbeAction::MissingBitmap { node, bit, index } => PreparedLeaf::MissingBitmap {
            bitmap: node.bitmap,
            bit,
            index,
            children: clone_children_with_spare(
                &node.children,
                1,
                "point-insert bitmap insertion",
                control,
            )?,
        },
        ProbeAction::ReplaceEntry { existing } => {
            previous = Some(existing.clone());
            PreparedLeaf::ReplaceEntry
        }
        ProbeAction::FirstCollision {
            existing,
            incoming_first,
        } => {
            let ordered = if incoming_first {
                [Arc::clone(incoming), Arc::clone(existing)]
            } else {
                [Arc::clone(existing), Arc::clone(incoming)]
            };
            PreparedLeaf::Collision {
                collision: Arc::new(CollisionNode {
                    hash,
                    entries: CollisionSequence::from_ordered_entries(&ordered, control)?,
                }),
            }
        }
        ProbeAction::CollisionReplace {
            collision,
            index,
            existing,
        } => {
            previous = Some(existing.clone());
            PreparedLeaf::Collision {
                collision: Arc::new(CollisionNode {
                    hash: collision.hash,
                    entries: collision.entries.replace(index, incoming, control)?,
                }),
            }
        }
        ProbeAction::CollisionInsert { collision, index } => PreparedLeaf::Collision {
            collision: Arc::new(CollisionNode {
                hash: collision.hash,
                entries: collision.entries.insert(index, incoming, control)?,
            }),
        },
        ProbeAction::JoinDistinct {
            current,
            current_hash,
        } => PreparedLeaf::JoinDistinct {
            current: current.clone(),
            split: prepare_split(current_hash, hash, probe.path.len, control)?,
        },
    };
    let path = prepare_path(probe.path, control)?;
    Ok(PreparedPointInsert {
        path,
        leaf,
        previous,
        inserted: probe.inserted,
        len,
        report: probe.report,
        incoming: Arc::clone(incoming),
    })
}

enum RemoveProbeLeaf<'a, K, V> {
    Entry {
        removed: &'a Arc<Entry<K, V>>,
    },
    Collision {
        collision: &'a Arc<CollisionNode<K, V>>,
        index: usize,
        removed: &'a Arc<Entry<K, V>>,
    },
}

struct PointRemoveProbe<'a, K, V> {
    path: BorrowedPath<'a, K, V>,
    leaf: RemoveProbeLeaf<'a, K, V>,
    report: OtpHamtPointReport,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the borrowed fixed route must not add an allocator-abort box"
)]
enum PointRemoveProbeResult<'a, K, V> {
    Missing(OtpHamtPointReport),
    Found(PointRemoveProbe<'a, K, V>),
}

enum PointQueryLeaf<'a, K, V> {
    Empty,
    Entry(&'a Arc<Entry<K, V>>),
    Collision(&'a Arc<CollisionNode<K, V>>),
}

struct PointQueryProbe<'a, K, V> {
    path: BorrowedPath<'a, K, V>,
    leaf: PointQueryLeaf<'a, K, V>,
    report: OtpHamtPointReport,
}

impl<'route, K, V> PointQueryProbe<'route, K, V> {
    fn candidate_count(&self) -> usize {
        match self.leaf {
            PointQueryLeaf::Empty => 0,
            PointQueryLeaf::Entry(_) => 1,
            PointQueryLeaf::Collision(collision) => collision.entries.len(),
        }
    }

    fn candidate(&self, index: usize) -> Option<&'route Arc<Entry<K, V>>> {
        match self.leaf {
            PointQueryLeaf::Empty => None,
            PointQueryLeaf::Entry(entry) => (index == 0).then_some(entry),
            PointQueryLeaf::Collision(collision) => collision.entries.get(index),
        }
    }

    fn select(self, index: usize) -> Option<PointRemoveProbe<'route, K, V>> {
        let leaf = match self.leaf {
            PointQueryLeaf::Empty => return None,
            PointQueryLeaf::Entry(removed) if index == 0 => RemoveProbeLeaf::Entry { removed },
            PointQueryLeaf::Entry(_) => return None,
            PointQueryLeaf::Collision(collision) => RemoveProbeLeaf::Collision {
                collision,
                index,
                removed: collision.entries.get(index)?,
            },
        };
        Some(PointRemoveProbe {
            path: self.path,
            leaf,
            report: self.report,
        })
    }
}

fn probe_point_query_route<K, V, E>(
    map: &OtpHamtMap<K, V>,
    hash: MapKeyHash64,
) -> Result<PointQueryProbe<'_, K, V>, OtpHamtError<E>> {
    let Some(head) = map.root.as_deref() else {
        return Ok(PointQueryProbe {
            path: BorrowedPath::new(),
            leaf: PointQueryLeaf::Empty,
            report: OtpHamtPointReport { route_depth: 0 },
        });
    };
    let mut path = BorrowedPath::new();
    let mut depth = 0;
    let mut report = OtpHamtPointReport { route_depth: 1 };
    let mut current = match head {
        HeadNode::Bitmap(node) => {
            validate_bitmap(node, "invalid point-query head bitmap")?;
            let bit = route_bit(hash, depth);
            if node.bitmap & bit == 0 {
                return Ok(PointQueryProbe {
                    path,
                    leaf: PointQueryLeaf::Empty,
                    report,
                });
            }
            let index = packed_index(node.bitmap, bit);
            let current = node
                .children
                .get(index)
                .ok_or(OtpHamtError::Invariant("point-query head child is absent"))?;
            path.push(BorrowedLayer::HeadBitmap { node, index })?;
            current
        }
        HeadNode::Array16(children) => {
            if children.len() != FANOUT {
                return Err(OtpHamtError::Invariant(
                    "point-query array head is not full",
                ));
            }
            let index = route_index(hash, depth);
            let current = children
                .get(index)
                .ok_or(OtpHamtError::Invariant("point-query array child is absent"))?;
            path.push(BorrowedLayer::HeadArray16 { children, index })?;
            current
        }
    };

    loop {
        match current {
            Child::Entry(entry) => {
                let leaf = if entry.hash == hash {
                    PointQueryLeaf::Entry(entry)
                } else {
                    PointQueryLeaf::Empty
                };
                return Ok(PointQueryProbe { path, leaf, report });
            }
            Child::Collision(collision) => {
                validate_collision_sequence_root(&collision.entries)
                    .map_err(OtpHamtError::Invariant)?;
                let leaf = if collision.hash == hash {
                    PointQueryLeaf::Collision(collision)
                } else {
                    PointQueryLeaf::Empty
                };
                return Ok(PointQueryProbe { path, leaf, report });
            }
            Child::Node(node) => {
                depth = depth
                    .checked_add(1)
                    .ok_or(OtpHamtError::Invariant("point-query route depth overflow"))?;
                if depth >= LEVELS {
                    return Err(OtpHamtError::Invariant(
                        "point-query node exceeds the 64-bit route",
                    ));
                }
                report.route_depth = depth + 1;
                validate_bitmap(node, "invalid point-query internal bitmap")?;
                let bit = route_bit(hash, depth);
                if node.bitmap & bit == 0 {
                    return Ok(PointQueryProbe {
                        path,
                        leaf: PointQueryLeaf::Empty,
                        report,
                    });
                }
                let index = packed_index(node.bitmap, bit);
                current = node.children.get(index).ok_or(OtpHamtError::Invariant(
                    "point-query bitmap child is absent",
                ))?;
                path.push(BorrowedLayer::Bitmap { node, index })?;
            }
        }
    }
}

fn probe_missing_point_insert<K, V, E>(
    map: &OtpHamtMap<K, V>,
    hash: MapKeyHash64,
    insertion: usize,
) -> Result<PointInsertProbe<'_, K, V>, OtpHamtError<E>> {
    let Some(head) = map.root.as_deref() else {
        if insertion != 0 {
            return Err(OtpHamtError::Invariant(
                "empty point insertion has a collision order",
            ));
        }
        return Ok(PointInsertProbe {
            path: BorrowedPath::new(),
            action: ProbeAction::RootEmpty,
            inserted: true,
            report: OtpHamtPointReport { route_depth: 0 },
        });
    };
    let mut path = BorrowedPath::new();
    let mut depth = 0;
    let mut report = OtpHamtPointReport { route_depth: 1 };
    let mut current = match head {
        HeadNode::Bitmap(node) => {
            validate_bitmap(node, "invalid missing-insert head bitmap")?;
            let bit = route_bit(hash, depth);
            let index = packed_index(node.bitmap, bit);
            if node.bitmap & bit == 0 {
                if insertion != 0 {
                    return Err(OtpHamtError::Invariant(
                        "missing head insertion has a collision order",
                    ));
                }
                return Ok(PointInsertProbe {
                    path,
                    action: ProbeAction::MissingHeadBitmap { node, bit, index },
                    inserted: true,
                    report,
                });
            }
            let current = node.children.get(index).ok_or(OtpHamtError::Invariant(
                "missing-insert head child is absent",
            ))?;
            path.push(BorrowedLayer::HeadBitmap { node, index })?;
            current
        }
        HeadNode::Array16(children) => {
            if children.len() != FANOUT {
                return Err(OtpHamtError::Invariant(
                    "missing-insert array head is not full",
                ));
            }
            let index = route_index(hash, depth);
            let current = children.get(index).ok_or(OtpHamtError::Invariant(
                "missing-insert array child is absent",
            ))?;
            path.push(BorrowedLayer::HeadArray16 { children, index })?;
            current
        }
    };

    loop {
        match current {
            Child::Entry(existing) => {
                let action = if existing.hash == hash {
                    if insertion > 1 {
                        return Err(OtpHamtError::Invariant(
                            "first collision insertion index is invalid",
                        ));
                    }
                    ProbeAction::FirstCollision {
                        existing,
                        incoming_first: insertion == 0,
                    }
                } else {
                    if insertion != 0 {
                        return Err(OtpHamtError::Invariant(
                            "distinct-hash insertion has a collision order",
                        ));
                    }
                    ProbeAction::JoinDistinct {
                        current,
                        current_hash: existing.hash,
                    }
                };
                return Ok(PointInsertProbe {
                    path,
                    action,
                    inserted: true,
                    report,
                });
            }
            Child::Collision(collision) => {
                validate_collision_sequence_root(&collision.entries)
                    .map_err(OtpHamtError::Invariant)?;
                let action = if collision.hash == hash {
                    if insertion > collision.entries.len() {
                        return Err(OtpHamtError::Invariant(
                            "collision insertion index is invalid",
                        ));
                    }
                    ProbeAction::CollisionInsert {
                        collision,
                        index: insertion,
                    }
                } else {
                    if insertion != 0 {
                        return Err(OtpHamtError::Invariant(
                            "distinct collision insertion has a collision order",
                        ));
                    }
                    ProbeAction::JoinDistinct {
                        current,
                        current_hash: collision.hash,
                    }
                };
                return Ok(PointInsertProbe {
                    path,
                    action,
                    inserted: true,
                    report,
                });
            }
            Child::Node(node) => {
                depth = depth.checked_add(1).ok_or(OtpHamtError::Invariant(
                    "missing-insert route depth overflow",
                ))?;
                if depth >= LEVELS {
                    return Err(OtpHamtError::Invariant(
                        "missing-insert node exceeds the 64-bit route",
                    ));
                }
                report.route_depth = depth + 1;
                validate_bitmap(node, "invalid missing-insert internal bitmap")?;
                let bit = route_bit(hash, depth);
                let index = packed_index(node.bitmap, bit);
                if node.bitmap & bit == 0 {
                    if insertion != 0 {
                        return Err(OtpHamtError::Invariant(
                            "missing bitmap insertion has a collision order",
                        ));
                    }
                    return Ok(PointInsertProbe {
                        path,
                        action: ProbeAction::MissingBitmap { node, bit, index },
                        inserted: true,
                        report,
                    });
                }
                current = node.children.get(index).ok_or(OtpHamtError::Invariant(
                    "missing-insert bitmap child is absent",
                ))?;
                path.push(BorrowedLayer::Bitmap { node, index })?;
            }
        }
    }
}

impl<K, V> OtpHamtQueryRoute<K, V> {
    pub(crate) const fn candidate_count(&self) -> usize {
        self.candidate_count
    }

    pub(crate) const fn report(&self) -> OtpHamtPointReport {
        self.report
    }

    pub(crate) fn candidate(
        &self,
        index: usize,
    ) -> Result<Option<OtpHamtQueryCandidate<'_, K, V>>, OtpHamtError<core::convert::Infallible>>
    {
        if index >= self.candidate_count {
            return Ok(None);
        }
        let probe = probe_point_query_route(&self.map, self.hash)?;
        if probe.candidate_count() != self.candidate_count || probe.report != self.report {
            return Err(OtpHamtError::Invariant(
                "retained point-query route changed",
            ));
        }
        let Some(entry) = probe.candidate(index) else {
            return Ok(None);
        };
        if entry.hash != self.hash {
            return Err(OtpHamtError::Invariant(
                "point-query candidate hash differs from its route",
            ));
        }
        Ok(Some(OtpHamtQueryCandidate { entry }))
    }

    /// Prepare a callback-free insertion after the caller has proven that
    /// every route candidate is exact-distinct and has derived the exact
    /// total-order insertion position for a same-hash collision.
    pub(crate) fn try_prepare_missing_insert(
        self,
        key: K,
        value: V,
        insertion: usize,
    ) -> Result<OtpHamtPreparedMissingInsert<K, V>, OtpHamtMissingInsertError<K, V>> {
        self.try_prepare_missing_insert_with_control(
            key,
            value,
            insertion,
            InsertPrepareControl::default(),
        )
    }

    #[cfg(test)]
    fn try_prepare_missing_insert_with_reserve_fault(
        self,
        key: K,
        value: V,
        insertion: usize,
        reserve_ordinal: usize,
    ) -> Result<OtpHamtPreparedMissingInsert<K, V>, OtpHamtMissingInsertError<K, V>> {
        self.try_prepare_missing_insert_with_control(
            key,
            value,
            insertion,
            InsertPrepareControl::fail_reserve(reserve_ordinal),
        )
    }

    fn try_prepare_missing_insert_with_control(
        self,
        key: K,
        value: V,
        insertion: usize,
        mut control: InsertPrepareControl,
    ) -> Result<OtpHamtPreparedMissingInsert<K, V>, OtpHamtMissingInsertError<K, V>> {
        let incoming = Arc::new(Entry {
            hash: self.hash,
            key,
            value,
        });
        let preparation = (|| {
            let probe = probe_missing_point_insert(&self.map, self.hash, insertion)?;
            if probe.report != self.report {
                return Err(OtpHamtError::Invariant(
                    "missing-insert route report changed",
                ));
            }
            let observed_candidates = match &probe.action {
                ProbeAction::FirstCollision { .. } => 1,
                ProbeAction::CollisionInsert { collision, .. } => collision.entries.len(),
                ProbeAction::RootEmpty
                | ProbeAction::MissingHeadBitmap { .. }
                | ProbeAction::MissingBitmap { .. }
                | ProbeAction::JoinDistinct { .. } => 0,
                ProbeAction::ReplaceEntry { .. } | ProbeAction::CollisionReplace { .. } => {
                    return Err(OtpHamtError::Invariant(
                        "missing-insert probe selected an existing key",
                    ));
                }
            };
            if observed_candidates != self.candidate_count {
                return Err(OtpHamtError::Invariant(
                    "missing-insert candidate count changed",
                ));
            }
            let len = self
                .map
                .len
                .checked_add(1)
                .ok_or(OtpHamtError::Invariant("map length overflow"))?;
            let report = probe.report;
            let path_depth = probe.path.len;
            let path = prepare_path(probe.path, &mut control)?;
            let state = match probe.action {
                ProbeAction::RootEmpty => PreparedPointInsert {
                    path,
                    leaf: PreparedLeaf::RootEmpty {
                        bit: route_bit(self.hash, 0),
                        children: control.reserve(1, "selected point-insert first head")?,
                    },
                    previous: None,
                    inserted: true,
                    len,
                    report,
                    incoming: Arc::clone(&incoming),
                },
                ProbeAction::MissingHeadBitmap { node, bit, index } => PreparedPointInsert {
                    path,
                    leaf: PreparedLeaf::MissingHeadBitmap {
                        bitmap: node.bitmap,
                        bit,
                        index,
                        children: clone_children_with_spare(
                            &node.children,
                            1,
                            "selected point-insert head insertion",
                            &mut control,
                        )?,
                    },
                    previous: None,
                    inserted: true,
                    len,
                    report,
                    incoming: Arc::clone(&incoming),
                },
                ProbeAction::MissingBitmap { node, bit, index } => PreparedPointInsert {
                    path,
                    leaf: PreparedLeaf::MissingBitmap {
                        bitmap: node.bitmap,
                        bit,
                        index,
                        children: clone_children_with_spare(
                            &node.children,
                            1,
                            "selected point-insert bitmap insertion",
                            &mut control,
                        )?,
                    },
                    previous: None,
                    inserted: true,
                    len,
                    report,
                    incoming: Arc::clone(&incoming),
                },
                ProbeAction::FirstCollision {
                    existing,
                    incoming_first,
                } => {
                    let ordered = if incoming_first {
                        [Arc::clone(&incoming), Arc::clone(existing)]
                    } else {
                        [Arc::clone(existing), Arc::clone(&incoming)]
                    };
                    PreparedPointInsert {
                        path,
                        leaf: PreparedLeaf::Collision {
                            collision: Arc::new(CollisionNode {
                                hash: self.hash,
                                entries: CollisionSequence::from_ordered_entries(
                                    &ordered,
                                    &mut control,
                                )?,
                            }),
                        },
                        previous: None,
                        inserted: true,
                        len,
                        report,
                        incoming: Arc::clone(&incoming),
                    }
                }
                ProbeAction::CollisionInsert { collision, index } => PreparedPointInsert {
                    path,
                    leaf: PreparedLeaf::Collision {
                        collision: Arc::new(CollisionNode {
                            hash: collision.hash,
                            entries: collision.entries.insert(index, &incoming, &mut control)?,
                        }),
                    },
                    previous: None,
                    inserted: true,
                    len,
                    report,
                    incoming: Arc::clone(&incoming),
                },
                ProbeAction::JoinDistinct {
                    current,
                    current_hash,
                } => PreparedPointInsert {
                    path,
                    leaf: PreparedLeaf::JoinDistinct {
                        current: current.clone(),
                        split: prepare_split(current_hash, self.hash, path_depth, &mut control)?,
                    },
                    previous: None,
                    inserted: true,
                    len,
                    report,
                    incoming: Arc::clone(&incoming),
                },
                ProbeAction::ReplaceEntry { .. } | ProbeAction::CollisionReplace { .. } => {
                    return Err(OtpHamtError::Invariant(
                        "missing insertion selected an existing key",
                    ));
                }
            };
            Ok(state)
        })();
        match preparation {
            Ok(state) => {
                drop(incoming);
                Ok(OtpHamtPreparedMissingInsert { prepared: state })
            }
            Err(cause) => {
                let Entry {
                    hash: _,
                    key,
                    value,
                } = Arc::into_inner(incoming)
                    .expect("failed missing insertion releases every incoming clone");
                Err(OtpHamtMissingInsertError {
                    cause,
                    route: self,
                    key,
                    value,
                    insertion,
                })
            }
        }
    }

    pub(crate) fn select(
        self,
        candidate: usize,
    ) -> Result<OtpHamtSelectedQuery<K, V>, OtpHamtError<core::convert::Infallible>> {
        // This route owns an immutable HAMT version. Selection is only an
        // ordinal bound; each value read and each prepared mutation performs
        // its own exact probe before observing or changing that version.
        if candidate >= self.candidate_count {
            return Err(OtpHamtError::Invariant(
                "selected point-query candidate is absent",
            ));
        }
        Ok(OtpHamtSelectedQuery {
            route: self,
            candidate,
        })
    }
}

impl<K, V> OtpHamtSelectedQuery<K, V> {
    pub(crate) fn key(&self) -> Result<&K, OtpHamtError<core::convert::Infallible>> {
        self.route
            .candidate(self.candidate)?
            .map(|candidate| candidate.key())
            .ok_or(OtpHamtError::Invariant(
                "selected point-query key disappeared",
            ))
    }

    pub(crate) fn value(&self) -> Result<&V, OtpHamtError<core::convert::Infallible>> {
        self.route
            .candidate(self.candidate)?
            .map(|candidate| candidate.value())
            .ok_or(OtpHamtError::Invariant(
                "selected point-query value disappeared",
            ))
    }

    /// Prepare a callback-free replacement for this exact selected leaf.
    ///
    /// Fixed-depth HAMT and fixed-fanout collision path copies are
    /// allocation-complete before this method returns. Commit is infallible.
    pub(crate) fn try_prepare_replace(
        self,
        key: K,
        value: V,
    ) -> Result<OtpHamtPreparedSelectedReplacement<K, V>, OtpHamtSelectedReplacementError<K, V>>
    {
        self.try_prepare_replace_with_control(key, value, InsertPrepareControl::default())
    }

    #[cfg(test)]
    fn try_prepare_replace_with_reserve_fault(
        self,
        key: K,
        value: V,
        reserve_ordinal: usize,
    ) -> Result<OtpHamtPreparedSelectedReplacement<K, V>, OtpHamtSelectedReplacementError<K, V>>
    {
        self.try_prepare_replace_with_control(
            key,
            value,
            InsertPrepareControl::fail_reserve(reserve_ordinal),
        )
    }

    fn try_prepare_replace_with_control(
        self,
        key: K,
        value: V,
        mut control: InsertPrepareControl,
    ) -> Result<OtpHamtPreparedSelectedReplacement<K, V>, OtpHamtSelectedReplacementError<K, V>>
    {
        let incoming = Arc::new(Entry {
            hash: self.route.hash,
            key,
            value,
        });
        let preparation = (|| {
            let probe = probe_point_query_route(&self.route.map, self.route.hash)?;
            if probe.candidate_count() != self.route.candidate_count
                || probe.report != self.route.report
            {
                return Err(OtpHamtError::Invariant(
                    "selected point-query route changed before replacement",
                ));
            }
            let selected = probe.select(self.candidate).ok_or(OtpHamtError::Invariant(
                "selected point-query candidate disappeared before replacement",
            ))?;
            let report = selected.report;
            let path = prepare_path(selected.path, &mut control)?;
            let state = match selected.leaf {
                RemoveProbeLeaf::Entry { removed } => PreparedPointInsert {
                    path,
                    leaf: PreparedLeaf::ReplaceEntry,
                    previous: Some(Arc::clone(removed)),
                    inserted: false,
                    len: self.route.map.len,
                    report,
                    incoming: Arc::clone(&incoming),
                },
                RemoveProbeLeaf::Collision {
                    collision,
                    index,
                    removed,
                } => PreparedPointInsert {
                    path,
                    leaf: PreparedLeaf::Collision {
                        collision: Arc::new(CollisionNode {
                            hash: collision.hash,
                            entries: collision.entries.replace(index, &incoming, &mut control)?,
                        }),
                    },
                    previous: Some(Arc::clone(removed)),
                    inserted: false,
                    len: self.route.map.len,
                    report,
                    incoming: Arc::clone(&incoming),
                },
            };
            Ok(state)
        })();
        match preparation {
            Ok(state) => {
                drop(incoming);
                Ok(OtpHamtPreparedSelectedReplacement { prepared: state })
            }
            Err(cause) => {
                let Entry {
                    hash: _,
                    key,
                    value,
                } = Arc::into_inner(incoming)
                    .expect("failed selected replacement releases every incoming clone");
                Err(OtpHamtSelectedReplacementError {
                    cause,
                    selected: self,
                    key,
                    value,
                })
            }
        }
    }

    pub(crate) fn try_prepare_remove(
        self,
    ) -> Result<OtpHamtPreparedSelectedRemoval<K, V>, OtpHamtSelectedRemovalError<K, V>> {
        self.try_prepare_remove_with_control(RemovePrepareControl::default())
    }

    #[cfg(test)]
    fn try_prepare_remove_with_reserve_fault(
        self,
        reserve_ordinal: usize,
    ) -> Result<OtpHamtPreparedSelectedRemoval<K, V>, OtpHamtSelectedRemovalError<K, V>> {
        self.try_prepare_remove_with_control(RemovePrepareControl::fail_reserve(reserve_ordinal))
    }

    fn try_prepare_remove_with_control(
        self,
        mut control: RemovePrepareControl,
    ) -> Result<OtpHamtPreparedSelectedRemoval<K, V>, OtpHamtSelectedRemovalError<K, V>> {
        let preparation = (|| {
            let probe = probe_point_query_route(&self.route.map, self.route.hash)?;
            if probe.candidate_count() != self.route.candidate_count
                || probe.report != self.route.report
            {
                return Err(OtpHamtError::Invariant(
                    "selected point-query route changed before removal",
                ));
            }
            if probe
                .candidate(self.candidate)
                .is_none_or(|entry| entry.hash != self.route.hash)
            {
                return Err(OtpHamtError::Invariant(
                    "selected point-query candidate is invalid",
                ));
            }
            let probe = probe.select(self.candidate).ok_or(OtpHamtError::Invariant(
                "selected point-query candidate disappeared before removal",
            ))?;
            prepare_selected_point_remove(self.route.map.len, probe, &mut control)
        })();
        match preparation {
            Ok(prepared) => Ok(OtpHamtPreparedSelectedRemoval { prepared }),
            Err(cause) => Err(OtpHamtSelectedRemovalError {
                cause,
                selected: self,
            }),
        }
    }
}

impl<K, V> OtpHamtPreparedSelectedRemoval<K, V> {
    pub(crate) fn commit(self) -> OtpHamtSelectedRemoval<K, V> {
        self.prepared.commit_selected()
    }
}

impl<K, V> OtpHamtPreparedSelectedReplacement<K, V> {
    pub(crate) fn commit(self) -> OtpHamtMutation<K, V> {
        self.prepared.commit()
    }
}

impl<K, V> OtpHamtPreparedMissingInsert<K, V> {
    pub(crate) fn commit(self) -> OtpHamtMutation<K, V> {
        self.prepared.commit()
    }
}

fn probe_point_remove<'a, K, V, S>(
    map: &'a OtpHamtMap<K, V>,
    hash: MapKeyHash64,
    key: &K,
    semantics: &S,
    workspace: &mut S::Workspace,
) -> Result<PointRemoveProbeResult<'a, K, V>, OtpHamtError<S::Error>>
where
    S: KeySemantics<K>,
{
    let Some(head) = map.root.as_deref() else {
        return Ok(PointRemoveProbeResult::Missing(OtpHamtPointReport {
            route_depth: 0,
        }));
    };
    let mut path = BorrowedPath::new();
    let mut depth = 0;
    let mut report = OtpHamtPointReport { route_depth: 1 };
    let mut current = match head {
        HeadNode::Bitmap(node) => {
            validate_bitmap(node, "invalid point-remove head bitmap")?;
            let bit = route_bit(hash, depth);
            if node.bitmap & bit == 0 {
                return Ok(PointRemoveProbeResult::Missing(report));
            }
            let index = packed_index(node.bitmap, bit);
            let current = node
                .children
                .get(index)
                .ok_or(OtpHamtError::Invariant("point-remove head child is absent"))?;
            path.push(BorrowedLayer::HeadBitmap { node, index })?;
            current
        }
        HeadNode::Array16(children) => {
            if children.len() != FANOUT {
                return Err(OtpHamtError::Invariant(
                    "point-remove array head is not full",
                ));
            }
            let index = route_index(hash, depth);
            let current = children.get(index).ok_or(OtpHamtError::Invariant(
                "point-remove array child is absent",
            ))?;
            path.push(BorrowedLayer::HeadArray16 { children, index })?;
            current
        }
    };

    loop {
        match current {
            Child::Entry(entry) => {
                if entry.hash != hash
                    || !semantics
                        .strict_eq(entry.key(), key, workspace)
                        .map_err(OtpHamtError::Semantic)?
                {
                    return Ok(PointRemoveProbeResult::Missing(report));
                }
                return Ok(PointRemoveProbeResult::Found(PointRemoveProbe {
                    path,
                    leaf: RemoveProbeLeaf::Entry { removed: entry },
                    report,
                }));
            }
            Child::Collision(collision) => {
                validate_collision_sequence(&collision.entries, collision.hash)
                    .map_err(OtpHamtError::Invariant)?;
                if collision.hash != hash {
                    return Ok(PointRemoveProbeResult::Missing(report));
                }
                let mut exact = None;
                for (index, entry) in collision.entries.iter().enumerate() {
                    if semantics
                        .strict_eq(entry.key(), key, workspace)
                        .map_err(OtpHamtError::Semantic)?
                        && exact.replace((index, entry)).is_some()
                    {
                        return Err(OtpHamtError::Invariant(
                            "collision node contains duplicate strict keys",
                        ));
                    }
                }
                let Some((index, removed)) = exact else {
                    return Ok(PointRemoveProbeResult::Missing(report));
                };
                return Ok(PointRemoveProbeResult::Found(PointRemoveProbe {
                    path,
                    leaf: RemoveProbeLeaf::Collision {
                        collision,
                        index,
                        removed,
                    },
                    report,
                }));
            }
            Child::Node(node) => {
                depth = depth
                    .checked_add(1)
                    .ok_or(OtpHamtError::Invariant("point-remove route depth overflow"))?;
                if depth >= LEVELS {
                    return Err(OtpHamtError::Invariant(
                        "point-remove node exceeds the 64-bit route",
                    ));
                }
                report.route_depth = depth + 1;
                validate_bitmap(node, "invalid point-remove internal bitmap")?;
                let bit = route_bit(hash, depth);
                if node.bitmap & bit == 0 {
                    return Ok(PointRemoveProbeResult::Missing(report));
                }
                let index = packed_index(node.bitmap, bit);
                current = node.children.get(index).ok_or(OtpHamtError::Invariant(
                    "point-remove bitmap child is absent",
                ))?;
                path.push(BorrowedLayer::Bitmap { node, index })?;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum RemoveChildShape {
    Absent,
    Entry,
    Other,
}

enum RemoveLeafPlan<'a, K, V> {
    Entry {
        removed: &'a Arc<Entry<K, V>>,
    },
    CollisionToEntry {
        removed: &'a Arc<Entry<K, V>>,
        survivor: &'a Arc<Entry<K, V>>,
    },
    Collision {
        hash: MapKeyHash64,
        entries: &'a CollisionSequence<K, V>,
        index: usize,
        removed: &'a Arc<Entry<K, V>>,
        target_len: usize,
    },
}

enum RemoveLayerPlan<'a, K, V> {
    HeadEmpty,
    HeadBitmapRemove {
        bitmap: u16,
        children: &'a [Child<K, V>],
        index: usize,
        target_len: usize,
    },
    HeadBitmapReplace {
        bitmap: u16,
        children: &'a [Child<K, V>],
        index: usize,
    },
    HeadArrayRemove {
        bitmap: u16,
        children: &'a [Child<K, V>],
        index: usize,
    },
    HeadArrayReplace {
        children: &'a [Child<K, V>],
        index: usize,
    },
    InternalDrop,
    InternalPromoteNestedEntry,
    InternalPromoteSiblingEntry {
        sibling: &'a Arc<Entry<K, V>>,
    },
    BitmapRemove {
        bitmap: u16,
        children: &'a [Child<K, V>],
        index: usize,
        target_len: usize,
    },
    BitmapReplace {
        bitmap: u16,
        children: &'a [Child<K, V>],
        index: usize,
    },
}

struct PointRemovePlan<'a, K, V> {
    layers: [Option<RemoveLayerPlan<'a, K, V>>; LEVELS],
    len: usize,
    leaf: RemoveLeafPlan<'a, K, V>,
    removed_len: usize,
}

fn plan_point_remove<K, V, E>(
    map_len: usize,
    probe: PointRemoveProbe<'_, K, V>,
) -> Result<PointRemovePlan<'_, K, V>, OtpHamtError<E>> {
    let removed_len = map_len
        .checked_sub(1)
        .ok_or(OtpHamtError::Invariant("point-remove map length underflow"))?;
    let (leaf, mut shape) = match probe.leaf {
        RemoveProbeLeaf::Entry { removed } => {
            (RemoveLeafPlan::Entry { removed }, RemoveChildShape::Absent)
        }
        RemoveProbeLeaf::Collision {
            collision,
            index,
            removed,
        } => {
            if index >= collision.entries.len() {
                return Err(OtpHamtError::Invariant(
                    "point-remove collision index is invalid",
                ));
            }
            let target_len =
                collision
                    .entries
                    .len()
                    .checked_sub(1)
                    .ok_or(OtpHamtError::Invariant(
                        "point-remove collision length underflow",
                    ))?;
            if target_len == 1 {
                let survivor_index = 1 - index;
                let survivor =
                    collision
                        .entries
                        .get(survivor_index)
                        .ok_or(OtpHamtError::Invariant(
                            "point-remove collision survivor is absent",
                        ))?;
                (
                    RemoveLeafPlan::CollisionToEntry { removed, survivor },
                    RemoveChildShape::Entry,
                )
            } else {
                (
                    RemoveLeafPlan::Collision {
                        hash: collision.hash,
                        entries: &collision.entries,
                        index,
                        removed,
                        target_len,
                    },
                    RemoveChildShape::Other,
                )
            }
        }
    };
    if probe.path.len == 0 {
        return Err(OtpHamtError::Invariant(
            "point-remove found a leaf without its head",
        ));
    }
    let mut layers = std::array::from_fn(|_| None);
    for position in (0..probe.path.len).rev() {
        let borrowed = probe.path.layers[position]
            .as_ref()
            .ok_or(OtpHamtError::Invariant(
                "point-remove borrowed path has a hole",
            ))?;
        let is_head = position == 0;
        let plan =
            match borrowed {
                BorrowedLayer::HeadBitmap { node, index } => {
                    if !is_head || *index >= node.children.len() {
                        return Err(OtpHamtError::Invariant(
                            "point-remove head bitmap path is invalid",
                        ));
                    }
                    match shape {
                        RemoveChildShape::Absent if node.children.len() == 1 => {
                            RemoveLayerPlan::HeadEmpty
                        }
                        RemoveChildShape::Absent => {
                            let target_len = node.children.len().checked_sub(1).ok_or(
                                OtpHamtError::Invariant("point-remove head length underflow"),
                            )?;
                            let bit = 1_u16 << route_index_from_bit(node.bitmap, *index)?;
                            RemoveLayerPlan::HeadBitmapRemove {
                                bitmap: node.bitmap & !bit,
                                children: &node.children,
                                index: *index,
                                target_len,
                            }
                        }
                        RemoveChildShape::Entry | RemoveChildShape::Other => {
                            RemoveLayerPlan::HeadBitmapReplace {
                                bitmap: node.bitmap,
                                children: &node.children,
                                index: *index,
                            }
                        }
                    }
                }
                BorrowedLayer::HeadArray16 { children, index } => {
                    if !is_head || children.len() != FANOUT || *index >= children.len() {
                        return Err(OtpHamtError::Invariant(
                            "point-remove array path is invalid",
                        ));
                    }
                    match shape {
                        RemoveChildShape::Absent => RemoveLayerPlan::HeadArrayRemove {
                            bitmap: FULL_BITMAP & !(1_u16 << *index),
                            children,
                            index: *index,
                        },
                        RemoveChildShape::Entry | RemoveChildShape::Other => {
                            RemoveLayerPlan::HeadArrayReplace {
                                children,
                                index: *index,
                            }
                        }
                    }
                }
                BorrowedLayer::Bitmap { node, index } => {
                    if is_head || *index >= node.children.len() {
                        return Err(OtpHamtError::Invariant(
                            "point-remove bitmap path is invalid",
                        ));
                    }
                    match shape {
                        RemoveChildShape::Absent if node.children.len() == 1 => {
                            shape = RemoveChildShape::Absent;
                            RemoveLayerPlan::InternalDrop
                        }
                        RemoveChildShape::Absent if node.children.len() == 2 => {
                            let sibling_index = 1 - *index;
                            match node
                                .children
                                .get(sibling_index)
                                .ok_or(OtpHamtError::Invariant("point-remove sibling is absent"))?
                            {
                                Child::Entry(sibling) => {
                                    shape = RemoveChildShape::Entry;
                                    RemoveLayerPlan::InternalPromoteSiblingEntry { sibling }
                                }
                                Child::Node(_) | Child::Collision(_) => {
                                    let target_len = 1;
                                    shape = RemoveChildShape::Other;
                                    RemoveLayerPlan::BitmapRemove {
                                        bitmap: node.bitmap
                                            & !(1_u16
                                                << route_index_from_bit(node.bitmap, *index)?),
                                        children: &node.children,
                                        index: *index,
                                        target_len,
                                    }
                                }
                            }
                        }
                        RemoveChildShape::Absent => {
                            let target_len = node.children.len().checked_sub(1).ok_or(
                                OtpHamtError::Invariant("point-remove bitmap length underflow"),
                            )?;
                            shape = RemoveChildShape::Other;
                            RemoveLayerPlan::BitmapRemove {
                                bitmap: node.bitmap
                                    & !(1_u16 << route_index_from_bit(node.bitmap, *index)?),
                                children: &node.children,
                                index: *index,
                                target_len,
                            }
                        }
                        RemoveChildShape::Entry if node.children.len() == 1 => {
                            shape = RemoveChildShape::Entry;
                            RemoveLayerPlan::InternalPromoteNestedEntry
                        }
                        RemoveChildShape::Entry | RemoveChildShape::Other => {
                            shape = RemoveChildShape::Other;
                            RemoveLayerPlan::BitmapReplace {
                                bitmap: node.bitmap,
                                children: &node.children,
                                index: *index,
                            }
                        }
                    }
                }
            };
        layers[position] = Some(plan);
    }
    Ok(PointRemovePlan {
        layers,
        len: probe.path.len,
        leaf,
        removed_len,
    })
}

fn route_index_from_bit<E>(bitmap: u16, packed: usize) -> Result<usize, OtpHamtError<E>> {
    let mut remaining = packed;
    for route in 0..FANOUT {
        if bitmap & (1_u16 << route) != 0 {
            if remaining == 0 {
                return Ok(route);
            }
            remaining -= 1;
        }
    }
    Err(OtpHamtError::Invariant(
        "point-remove packed route index is invalid",
    ))
}

enum PreparedRemoveLeaf<K, V> {
    Entry,
    CollisionToEntry {
        survivor: Arc<Entry<K, V>>,
    },
    Collision {
        hash: MapKeyHash64,
        entries: CollisionSequence<K, V>,
    },
}

enum PreparedRemoveLayer<K, V> {
    HeadEmpty,
    HeadBitmapRemove {
        bitmap: u16,
        children: Vec<Child<K, V>>,
    },
    HeadBitmapReplace {
        bitmap: u16,
        children: Vec<Child<K, V>>,
        index: usize,
    },
    HeadArrayRemove {
        bitmap: u16,
        children: Vec<Child<K, V>>,
    },
    HeadArrayReplace {
        children: Vec<Child<K, V>>,
        index: usize,
    },
    InternalDrop,
    InternalPromoteNestedEntry,
    InternalPromoteSiblingEntry {
        sibling: Arc<Entry<K, V>>,
    },
    BitmapRemove {
        bitmap: u16,
        children: Vec<Child<K, V>>,
    },
    BitmapReplace {
        bitmap: u16,
        children: Vec<Child<K, V>>,
        index: usize,
    },
}

struct PreparedRemovePath<K, V> {
    layers: [Option<PreparedRemoveLayer<K, V>>; LEVELS],
    len: usize,
}

impl<K, V> PreparedRemovePath<K, V> {
    fn pop(&mut self) -> Option<PreparedRemoveLayer<K, V>> {
        self.len = self.len.checked_sub(1)?;
        self.layers[self.len].take()
    }
}

enum PreparedRemoveAssembly<K, V> {
    Child(Option<Child<K, V>>),
    Head(Option<Arc<HeadNode<K, V>>>),
}

struct PreparedPointRemove<K, V> {
    path: PreparedRemovePath<K, V>,
    leaf: PreparedRemoveLeaf<K, V>,
    removed: Arc<Entry<K, V>>,
    len: usize,
    report: OtpHamtPointReport,
}

impl<K, V> PreparedPointRemove<K, V> {
    /// Commit owns no fallible collection operation. `Arc::new` control blocks
    /// remain Rust's ordinary allocator-abort boundary.
    fn commit(self) -> OtpHamtRemoval<K, V> {
        let selected = self.commit_selected();
        OtpHamtRemoval {
            map: selected.map,
            removed: Some(selected.removed),
            report: selected.report,
        }
    }

    fn commit_selected(mut self) -> OtpHamtSelectedRemoval<K, V> {
        let child = match self.leaf {
            PreparedRemoveLeaf::Entry => None,
            PreparedRemoveLeaf::CollisionToEntry { survivor } => Some(Child::Entry(survivor)),
            PreparedRemoveLeaf::Collision { hash, entries } => {
                Some(Child::Collision(Arc::new(CollisionNode { hash, entries })))
            }
        };
        let mut assembly = PreparedRemoveAssembly::Child(child);
        while let Some(layer) = self.path.pop() {
            assembly = match layer {
                PreparedRemoveLayer::HeadEmpty => {
                    let PreparedRemoveAssembly::Child(None) = assembly else {
                        panic!("prepared empty head requires an absent child");
                    };
                    PreparedRemoveAssembly::Head(None)
                }
                PreparedRemoveLayer::HeadBitmapRemove { bitmap, children } => {
                    let PreparedRemoveAssembly::Child(None) = assembly else {
                        panic!("prepared head removal requires an absent child");
                    };
                    PreparedRemoveAssembly::Head(Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    }))))
                }
                PreparedRemoveLayer::HeadBitmapReplace {
                    bitmap,
                    mut children,
                    index,
                } => {
                    let PreparedRemoveAssembly::Child(Some(child)) = assembly else {
                        panic!("prepared head replacement requires a child");
                    };
                    children[index] = child;
                    PreparedRemoveAssembly::Head(Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    }))))
                }
                PreparedRemoveLayer::HeadArrayRemove { bitmap, children } => {
                    let PreparedRemoveAssembly::Child(None) = assembly else {
                        panic!("prepared array removal requires an absent child");
                    };
                    PreparedRemoveAssembly::Head(Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    }))))
                }
                PreparedRemoveLayer::HeadArrayReplace {
                    mut children,
                    index,
                } => {
                    let PreparedRemoveAssembly::Child(Some(child)) = assembly else {
                        panic!("prepared array replacement requires a child");
                    };
                    children[index] = child;
                    PreparedRemoveAssembly::Head(Some(Arc::new(HeadNode::Array16(
                        finish_prepared_box(children),
                    ))))
                }
                PreparedRemoveLayer::InternalDrop => {
                    let PreparedRemoveAssembly::Child(None) = assembly else {
                        panic!("prepared node drop requires an absent child");
                    };
                    PreparedRemoveAssembly::Child(None)
                }
                PreparedRemoveLayer::InternalPromoteNestedEntry => {
                    let PreparedRemoveAssembly::Child(Some(Child::Entry(entry))) = assembly else {
                        panic!("prepared nested promotion requires an entry");
                    };
                    PreparedRemoveAssembly::Child(Some(Child::Entry(entry)))
                }
                PreparedRemoveLayer::InternalPromoteSiblingEntry { sibling } => {
                    let PreparedRemoveAssembly::Child(None) = assembly else {
                        panic!("prepared sibling promotion requires an absent child");
                    };
                    PreparedRemoveAssembly::Child(Some(Child::Entry(sibling)))
                }
                PreparedRemoveLayer::BitmapRemove { bitmap, children } => {
                    let PreparedRemoveAssembly::Child(None) = assembly else {
                        panic!("prepared bitmap removal requires an absent child");
                    };
                    PreparedRemoveAssembly::Child(Some(Child::Node(Arc::new(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    }))))
                }
                PreparedRemoveLayer::BitmapReplace {
                    bitmap,
                    mut children,
                    index,
                } => {
                    let PreparedRemoveAssembly::Child(Some(child)) = assembly else {
                        panic!("prepared bitmap replacement requires a child");
                    };
                    children[index] = child;
                    PreparedRemoveAssembly::Child(Some(Child::Node(Arc::new(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    }))))
                }
            };
        }
        let PreparedRemoveAssembly::Head(root) = assembly else {
            panic!("prepared point remove did not rebuild its head");
        };
        OtpHamtSelectedRemoval {
            map: OtpHamtMap {
                root,
                len: self.len,
            },
            removed: self.removed,
            report: self.report,
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the prepared transaction must not add an untyped box allocation"
)]
enum PointRemovePreparation<K, V> {
    Missing(OtpHamtPointReport),
    Found(PreparedPointRemove<K, V>),
}

fn clone_remove_children<K, V, E>(
    children: &[Child<K, V>],
    index: usize,
    target_len: usize,
    stage: &'static str,
    control: &mut RemovePrepareControl,
) -> Result<Vec<Child<K, V>>, OtpHamtError<E>> {
    debug_assert_eq!(children.len() - 1, target_len);
    debug_assert!(index < children.len());
    let mut prepared = control.reserve(target_len, stage)?;
    prepared.extend_from_slice(&children[..index]);
    prepared.extend_from_slice(&children[index + 1..]);
    Ok(prepared)
}

fn clone_remove_path<K, V, E>(
    plan: &RemoveLayerPlan<'_, K, V>,
    control: &mut RemovePrepareControl,
) -> Result<PreparedRemoveLayer<K, V>, OtpHamtError<E>> {
    Ok(match plan {
        RemoveLayerPlan::HeadEmpty => PreparedRemoveLayer::HeadEmpty,
        RemoveLayerPlan::HeadBitmapRemove {
            bitmap,
            children,
            index,
            target_len,
        } => PreparedRemoveLayer::HeadBitmapRemove {
            bitmap: *bitmap,
            children: clone_remove_children(
                children,
                *index,
                *target_len,
                "point-remove head bitmap",
                control,
            )?,
        },
        RemoveLayerPlan::HeadBitmapReplace {
            bitmap,
            children,
            index,
        } => PreparedRemoveLayer::HeadBitmapReplace {
            bitmap: *bitmap,
            children: clone_children_with_remove_control(
                children,
                "point-remove head path",
                control,
            )?,
            index: *index,
        },
        RemoveLayerPlan::HeadArrayRemove {
            bitmap,
            children,
            index,
        } => PreparedRemoveLayer::HeadArrayRemove {
            bitmap: *bitmap,
            children: clone_remove_children(
                children,
                *index,
                FANOUT - 1,
                "point-remove array head",
                control,
            )?,
        },
        RemoveLayerPlan::HeadArrayReplace { children, index } => {
            PreparedRemoveLayer::HeadArrayReplace {
                children: clone_children_with_remove_control(
                    children,
                    "point-remove array path",
                    control,
                )?,
                index: *index,
            }
        }
        RemoveLayerPlan::InternalDrop => PreparedRemoveLayer::InternalDrop,
        RemoveLayerPlan::InternalPromoteNestedEntry => {
            PreparedRemoveLayer::InternalPromoteNestedEntry
        }
        RemoveLayerPlan::InternalPromoteSiblingEntry { sibling } => {
            PreparedRemoveLayer::InternalPromoteSiblingEntry {
                sibling: (*sibling).clone(),
            }
        }
        RemoveLayerPlan::BitmapRemove {
            bitmap,
            children,
            index,
            target_len,
        } => PreparedRemoveLayer::BitmapRemove {
            bitmap: *bitmap,
            children: clone_remove_children(
                children,
                *index,
                *target_len,
                "point-remove bitmap",
                control,
            )?,
        },
        RemoveLayerPlan::BitmapReplace {
            bitmap,
            children,
            index,
        } => PreparedRemoveLayer::BitmapReplace {
            bitmap: *bitmap,
            children: clone_children_with_remove_control(
                children,
                "point-remove bitmap path",
                control,
            )?,
            index: *index,
        },
    })
}

fn clone_children_with_remove_control<K, V, E>(
    children: &[Child<K, V>],
    stage: &'static str,
    control: &mut RemovePrepareControl,
) -> Result<Vec<Child<K, V>>, OtpHamtError<E>> {
    let mut prepared = control.reserve(children.len(), stage)?;
    prepared.extend_from_slice(children);
    Ok(prepared)
}

fn prepare_point_remove<K, V, S>(
    map: &OtpHamtMap<K, V>,
    hash: MapKeyHash64,
    key: &K,
    semantics: &S,
    workspace: &mut S::Workspace,
    control: &mut RemovePrepareControl,
) -> Result<PointRemovePreparation<K, V>, OtpHamtError<S::Error>>
where
    S: KeySemantics<K>,
{
    if map.root.is_none() != (map.len == 0) {
        return Err(OtpHamtError::Invariant(
            "point-remove root and length disagree",
        ));
    }
    let probe = match probe_point_remove(map, hash, key, semantics, workspace)? {
        PointRemoveProbeResult::Missing(report) => {
            return Ok(PointRemovePreparation::Missing(report));
        }
        PointRemoveProbeResult::Found(probe) => probe,
    };
    prepare_point_remove_probe(map.len, probe, control).map(PointRemovePreparation::Found)
}

fn prepare_point_remove_probe<K, V, E>(
    map_len: usize,
    probe: PointRemoveProbe<'_, K, V>,
    control: &mut RemovePrepareControl,
) -> Result<PreparedPointRemove<K, V>, OtpHamtError<E>> {
    let report = probe.report;
    let plan = plan_point_remove(map_len, probe)?;
    let (leaf, removed) = match plan.leaf {
        RemoveLeafPlan::Entry { removed } => (PreparedRemoveLeaf::Entry, removed.clone()),
        RemoveLeafPlan::CollisionToEntry { removed, survivor } => (
            PreparedRemoveLeaf::CollisionToEntry {
                survivor: survivor.clone(),
            },
            removed.clone(),
        ),
        RemoveLeafPlan::Collision {
            hash,
            entries,
            index,
            removed,
            target_len: _,
        } => (
            PreparedRemoveLeaf::Collision {
                hash,
                entries: entries.remove(index, control)?,
            },
            removed.clone(),
        ),
    };
    let path = prepare_remove_path(&plan, control)?;
    Ok(PreparedPointRemove {
        path,
        leaf,
        removed,
        len: plan.removed_len,
        report,
    })
}

fn prepare_remove_path<K, V, E>(
    plan: &PointRemovePlan<'_, K, V>,
    control: &mut RemovePrepareControl,
) -> Result<PreparedRemovePath<K, V>, OtpHamtError<E>> {
    let mut path = PreparedRemovePath {
        layers: std::array::from_fn(|_| None),
        len: plan.len,
    };
    for position in (0..plan.len).rev() {
        let layer = plan.layers[position]
            .as_ref()
            .expect("validated point-remove plan has every layer");
        path.layers[position] = Some(clone_remove_path(layer, control)?);
    }
    Ok(path)
}

fn prepare_selected_point_remove<K, V, E>(
    map_len: usize,
    probe: PointRemoveProbe<'_, K, V>,
    control: &mut RemovePrepareControl,
) -> Result<PreparedPointRemove<K, V>, OtpHamtError<E>> {
    let report = probe.report;
    let plan = plan_point_remove(map_len, probe)?;
    let path = prepare_remove_path(&plan, control)?;
    let state = match plan.leaf {
        RemoveLeafPlan::Entry { removed } => PreparedPointRemove {
            path,
            leaf: PreparedRemoveLeaf::Entry,
            removed: Arc::clone(removed),
            len: plan.removed_len,
            report,
        },
        RemoveLeafPlan::CollisionToEntry { removed, survivor } => PreparedPointRemove {
            path,
            leaf: PreparedRemoveLeaf::CollisionToEntry {
                survivor: Arc::clone(survivor),
            },
            removed: Arc::clone(removed),
            len: plan.removed_len,
            report,
        },
        RemoveLeafPlan::Collision {
            hash,
            entries,
            index,
            removed,
            target_len: _,
        } => PreparedPointRemove {
            path,
            leaf: PreparedRemoveLeaf::Collision {
                hash,
                entries: entries.remove(index, control)?,
            },
            removed: Arc::clone(removed),
            len: plan.removed_len,
            report,
        },
    };
    Ok(state)
}

fn stable_merge_sort_indices<E, F>(
    indices: &mut [usize],
    scratch: &mut [usize],
    mut compare: F,
) -> Result<(), OtpHamtError<E>>
where
    F: FnMut(usize, usize) -> Result<Ordering, OtpHamtError<E>>,
{
    if indices.len() != scratch.len() {
        return Err(OtpHamtError::Invariant(
            "bulk sort workspace lengths disagree",
        ));
    }
    let mut width = 1_usize;
    while width < indices.len() {
        let stride = width
            .checked_mul(2)
            .ok_or(OtpHamtError::Invariant("bulk sort width overflow"))?;
        let mut start = 0;
        while start < indices.len() {
            let middle = start.saturating_add(width).min(indices.len());
            let end = start.saturating_add(stride).min(indices.len());
            let mut left = start;
            let mut right = middle;
            let mut output = start;
            while left < middle && right < end {
                let take_left = compare(indices[left], indices[right])? != Ordering::Greater;
                scratch[output] = if take_left {
                    let value = indices[left];
                    left += 1;
                    value
                } else {
                    let value = indices[right];
                    right += 1;
                    value
                };
                output += 1;
            }
            while left < middle {
                scratch[output] = indices[left];
                left += 1;
                output += 1;
            }
            while right < end {
                scratch[output] = indices[right];
                right += 1;
                output += 1;
            }
            start = end;
        }
        indices.copy_from_slice(scratch);
        width = stride;
    }
    Ok(())
}

pub(crate) fn nibble_reversed_route(hash: MapKeyHash64) -> u64 {
    let mut reversed = 0_u64;
    for depth in 0..LEVELS {
        let nibble = route_index(hash, depth) as u64;
        reversed |= nibble << (60 - depth as u32 * BITS_PER_LEVEL);
    }
    reversed
}

/// Return the existing canonical trie route order for one exact-key hash.
#[doc(hidden)]
#[must_use]
pub fn selected_map_iteration_route_order(hash: u64) -> u64 {
    nibble_reversed_route(MapKeyHash64::from_raw(hash))
}

fn validate_bulk_strict_rows<K, V, B>(
    rows: &[PreplannedRow<K, V>],
    strict_indices: &[usize],
    semantics: &B,
    workspace: &mut B::Workspace,
    control: &mut BulkPrepareControl,
) -> Result<(), OtpHamtError<B::Error>>
where
    B: BulkKeySemantics<K>,
{
    for pair in strict_indices.windows(2) {
        control.strict_validation_visits =
            control
                .strict_validation_visits
                .checked_add(1)
                .ok_or(OtpHamtError::Invariant(
                    "bulk strict-validation counter overflow",
                ))?;
        let left = &rows[pair[0]];
        let right = &rows[pair[1]];
        let order = semantics
            .strict_total_compare(left.key(), right.key(), workspace)
            .map_err(OtpHamtError::Semantic)?;
        let reverse = semantics
            .strict_total_compare(right.key(), left.key(), workspace)
            .map_err(OtpHamtError::Semantic)?;
        let strict_equal = semantics
            .strict_eq(left.key(), right.key(), workspace)
            .map_err(OtpHamtError::Semantic)?;
        if order == Ordering::Greater {
            return Err(OtpHamtError::SemanticContract(
                "strict-sorted neighbors are descending",
            ));
        }
        if reverse != order.reverse() {
            return Err(OtpHamtError::SemanticContract(
                "strict total order is not antisymmetric",
            ));
        }
        if (order == Ordering::Equal) != strict_equal {
            return Err(OtpHamtError::SemanticContract(
                "strict total order Equal disagrees with strict equality",
            ));
        }
        if strict_equal && left.hash() != right.hash() {
            return Err(OtpHamtError::SemanticContract(
                "strict-equal keys have different preplanned hashes",
            ));
        }
        if strict_equal {
            return Err(OtpHamtError::DuplicateKey);
        }
    }
    Ok(())
}

fn validate_bulk_hamt_rows<K, V, B>(
    rows: &[PreplannedRow<K, V>],
    route_indices: &[usize],
    semantics: &B,
    workspace: &mut B::Workspace,
    control: &mut BulkPrepareControl,
) -> Result<(), OtpHamtError<B::Error>>
where
    B: BulkKeySemantics<K>,
{
    for pair in route_indices.windows(2) {
        let left = &rows[pair[0]];
        let right = &rows[pair[1]];
        if left.hash() != right.hash() {
            continue;
        }
        control.hamt_validation_visits =
            control
                .hamt_validation_visits
                .checked_add(1)
                .ok_or(OtpHamtError::Invariant(
                    "bulk HAMT-validation counter overflow",
                ))?;
        let forward = semantics
            .compare(left.key(), right.key(), workspace)
            .map_err(OtpHamtError::Semantic)?;
        let reverse = semantics
            .compare(right.key(), left.key(), workspace)
            .map_err(OtpHamtError::Semantic)?;
        if forward == Ordering::Greater {
            return Err(OtpHamtError::SemanticContract(
                "full-hash collision rows are not comparator-nondecreasing",
            ));
        }
        let expected_reverse = forward.reverse();
        if reverse != expected_reverse {
            return Err(OtpHamtError::SemanticContract(
                "HAMT comparator is not a total preorder",
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum BulkChildSource {
    Entry(usize),
    Node(usize),
}

struct BulkChildSources {
    items: [Option<BulkChildSource>; FANOUT],
    len: usize,
}

impl BulkChildSources {
    fn new() -> Self {
        Self {
            items: [None; FANOUT],
            len: 0,
        }
    }

    fn push<E>(&mut self, source: BulkChildSource) -> Result<(), OtpHamtError<E>> {
        let slot = self
            .items
            .get_mut(self.len)
            .ok_or(OtpHamtError::Invariant("bulk node exceeds 16 children"))?;
        *slot = Some(source);
        self.len += 1;
        Ok(())
    }
}

struct PreparedBulkCollisionSequenceLevel<K, V> {
    groups: Vec<Vec<Arc<CollisionSequenceNode<K, V>>>>,
    nodes: Vec<Arc<CollisionSequenceNode<K, V>>>,
}

struct PreparedBulkCollisionSequence<K, V> {
    len: usize,
    leaf_groups: Vec<Vec<Arc<Entry<K, V>>>>,
    leaf_nodes: Vec<Arc<CollisionSequenceNode<K, V>>>,
    branch_levels: Vec<PreparedBulkCollisionSequenceLevel<K, V>>,
}

impl<K, V> PreparedBulkCollisionSequence<K, V> {
    fn prepare<E>(len: usize, control: &mut BulkPrepareControl) -> Result<Self, OtpHamtError<E>> {
        if len < 2 {
            return Err(OtpHamtError::Invariant(
                "bulk collision sequence requires at least two entries",
            ));
        }
        let leaf_count = len.div_ceil(COLLISION_SEQUENCE_FANOUT);
        let leaf_base = len / leaf_count;
        let leaf_remainder = len % leaf_count;
        if leaf_count > 1 && leaf_base < COLLISION_SEQUENCE_MIN_OCCUPANCY {
            return Err(OtpHamtError::Invariant(
                "bulk collision leaf partition is underfull",
            ));
        }
        let mut leaf_groups = control.reserve(leaf_count, "bulk collision leaf groups")?;
        for group in 0..leaf_count {
            leaf_groups.push(control.reserve(
                leaf_base + usize::from(group < leaf_remainder),
                "bulk collision leaf entries",
            )?);
        }
        let leaf_nodes = control.reserve(leaf_count, "bulk collision leaf nodes")?;

        let mut level_counts = [0usize; COLLISION_SEQUENCE_STACK_CAPACITY];
        let mut level_count = 0;
        let mut child_count = leaf_count;
        while child_count > 1 {
            let parent_count = child_count.div_ceil(COLLISION_SEQUENCE_FANOUT);
            let slot = level_counts
                .get_mut(level_count)
                .ok_or(OtpHamtError::Invariant(
                    "bulk collision sequence exceeds fixed depth",
                ))?;
            *slot = child_count;
            level_count += 1;
            child_count = parent_count;
        }
        let mut branch_levels = control.reserve(level_count, "bulk collision branch levels")?;
        for child_count in level_counts.into_iter().take(level_count) {
            let group_count = child_count.div_ceil(COLLISION_SEQUENCE_FANOUT);
            let base = child_count / group_count;
            let remainder = child_count % group_count;
            if group_count > 1 && base < COLLISION_SEQUENCE_MIN_OCCUPANCY {
                return Err(OtpHamtError::Invariant(
                    "bulk collision branch partition is underfull",
                ));
            }
            let mut groups = control.reserve(group_count, "bulk collision branch groups")?;
            for group in 0..group_count {
                groups.push(control.reserve(
                    base + usize::from(group < remainder),
                    "bulk collision branch children",
                )?);
            }
            branch_levels.push(PreparedBulkCollisionSequenceLevel {
                groups,
                nodes: control.reserve(group_count, "bulk collision branch nodes")?,
            });
        }
        Ok(Self {
            len,
            leaf_groups,
            leaf_nodes,
            branch_levels,
        })
    }

    fn commit(mut self, entries: Vec<Arc<Entry<K, V>>>) -> CollisionSequence<K, V> {
        assert_eq!(entries.len(), self.len);
        let mut entries = entries.into_iter();
        for mut group in self.leaf_groups {
            while group.len() < group.capacity() {
                group.push(
                    entries
                        .next()
                        .expect("bulk collision leaf consumes every prepared entry"),
                );
            }
            self.leaf_nodes.push(Arc::new(CollisionSequenceNode::Leaf {
                entries: finish_prepared_box(group),
            }));
        }
        assert!(entries.next().is_none());
        let mut nodes = self.leaf_nodes;
        for mut level in self.branch_levels {
            let mut children = nodes.into_iter();
            for mut group in level.groups {
                while group.len() < group.capacity() {
                    group.push(
                        children
                            .next()
                            .expect("bulk collision branch consumes every child"),
                    );
                }
                level.nodes.push(
                    collision_sequence_branch::<K, V, core::convert::Infallible>(group)
                        .expect("a prepared bulk collision branch remains valid"),
                );
            }
            assert!(children.next().is_none());
            nodes = level.nodes;
        }
        let root = nodes
            .pop()
            .expect("a prepared bulk collision sequence has one root");
        assert!(nodes.is_empty());
        CollisionSequence {
            len: self.len,
            root,
        }
    }
}

enum BulkPlanNode<K, V> {
    Collision {
        hash: MapKeyHash64,
        route_start: usize,
        route_len: usize,
        entries: Vec<Arc<Entry<K, V>>>,
        sequence: PreparedBulkCollisionSequence<K, V>,
    },
    Bitmap {
        bitmap: u16,
        sources: BulkChildSources,
        children: Vec<Child<K, V>>,
    },
    HeadBitmap {
        bitmap: u16,
        sources: BulkChildSources,
        children: Vec<Child<K, V>>,
    },
    HeadArray16 {
        sources: BulkChildSources,
        children: Vec<Child<K, V>>,
    },
}

fn bulk_group_end<K, V>(
    rows: &[PreplannedRow<K, V>],
    route_indices: &[usize],
    start: usize,
    end: usize,
    depth: usize,
) -> usize {
    let route = route_index(rows[route_indices[start]].hash(), depth);
    let mut cursor = start + 1;
    while cursor < end && route_index(rows[route_indices[cursor]].hash(), depth) == route {
        cursor += 1;
    }
    cursor
}

fn count_bulk_child_nodes<K, V, E>(
    rows: &[PreplannedRow<K, V>],
    route_indices: &[usize],
    start: usize,
    end: usize,
    depth: usize,
    control: &mut BulkPrepareControl,
) -> Result<usize, OtpHamtError<E>> {
    control.topology_visits =
        control
            .topology_visits
            .checked_add(end - start)
            .ok_or(OtpHamtError::Invariant(
                "bulk topology visit counter overflow",
            ))?;
    if end - start == 1 {
        return Ok(0);
    }
    let first_hash = rows[route_indices[start]].hash();
    let last_hash = rows[route_indices[end - 1]].hash();
    if first_hash == last_hash {
        return Ok(1);
    }
    if depth >= LEVELS {
        return Err(OtpHamtError::Invariant(
            "distinct bulk hashes exhausted their route",
        ));
    }
    let mut count = 1_usize;
    let mut cursor = start;
    while cursor < end {
        let group_end = bulk_group_end(rows, route_indices, cursor, end, depth);
        count = count
            .checked_add(count_bulk_child_nodes(
                rows,
                route_indices,
                cursor,
                group_end,
                depth + 1,
                control,
            )?)
            .ok_or(OtpHamtError::Invariant("bulk plan node count overflow"))?;
        cursor = group_end;
    }
    Ok(count)
}

fn count_bulk_plan_nodes<K, V, E>(
    rows: &[PreplannedRow<K, V>],
    route_indices: &[usize],
    control: &mut BulkPrepareControl,
) -> Result<usize, OtpHamtError<E>> {
    if rows.is_empty() {
        return Ok(0);
    }
    control.topology_visits =
        control
            .topology_visits
            .checked_add(rows.len())
            .ok_or(OtpHamtError::Invariant(
                "bulk head topology visit counter overflow",
            ))?;
    let mut count = 1_usize;
    let mut cursor = 0;
    while cursor < route_indices.len() {
        let end = bulk_group_end(rows, route_indices, cursor, route_indices.len(), 0);
        count = count
            .checked_add(count_bulk_child_nodes(
                rows,
                route_indices,
                cursor,
                end,
                1,
                control,
            )?)
            .ok_or(OtpHamtError::Invariant("bulk head plan count overflow"))?;
        cursor = end;
    }
    Ok(count)
}

fn emit_bulk_child<K, V, E>(
    rows: &[PreplannedRow<K, V>],
    route_indices: &[usize],
    start: usize,
    end: usize,
    depth: usize,
    plans: &mut Vec<BulkPlanNode<K, V>>,
    control: &mut BulkPrepareControl,
) -> Result<BulkChildSource, OtpHamtError<E>> {
    control.topology_emission_visits = control
        .topology_emission_visits
        .checked_add(end - start)
        .ok_or(OtpHamtError::Invariant(
            "bulk topology emission counter overflow",
        ))?;
    if end - start == 1 {
        return Ok(BulkChildSource::Entry(route_indices[start]));
    }
    let first_hash = rows[route_indices[start]].hash();
    let last_hash = rows[route_indices[end - 1]].hash();
    if first_hash == last_hash {
        let route_len = end - start;
        let entries = control.reserve(route_len, "bulk collision entries")?;
        let sequence = PreparedBulkCollisionSequence::prepare(route_len, control)?;
        let index = plans.len();
        plans.push(BulkPlanNode::Collision {
            hash: first_hash,
            route_start: start,
            route_len,
            entries,
            sequence,
        });
        return Ok(BulkChildSource::Node(index));
    }
    if depth >= LEVELS {
        return Err(OtpHamtError::Invariant(
            "distinct bulk hashes exhausted their emitted route",
        ));
    }
    let mut bitmap = 0_u16;
    let mut sources = BulkChildSources::new();
    let mut cursor = start;
    while cursor < end {
        let group_end = bulk_group_end(rows, route_indices, cursor, end, depth);
        bitmap |= route_bit(rows[route_indices[cursor]].hash(), depth);
        sources.push(emit_bulk_child(
            rows,
            route_indices,
            cursor,
            group_end,
            depth + 1,
            plans,
            control,
        )?)?;
        cursor = group_end;
    }
    let children = control.reserve(sources.len, "bulk bitmap children")?;
    let index = plans.len();
    plans.push(BulkPlanNode::Bitmap {
        bitmap,
        sources,
        children,
    });
    Ok(BulkChildSource::Node(index))
}

fn emit_bulk_plan<K, V, E>(
    rows: &[PreplannedRow<K, V>],
    route_indices: &[usize],
    plans: &mut Vec<BulkPlanNode<K, V>>,
    control: &mut BulkPrepareControl,
) -> Result<(), OtpHamtError<E>> {
    if rows.is_empty() {
        return Ok(());
    }
    control.topology_emission_visits = control
        .topology_emission_visits
        .checked_add(route_indices.len())
        .ok_or(OtpHamtError::Invariant(
            "bulk head topology emission counter overflow",
        ))?;
    let mut bitmap = 0_u16;
    let mut sources = BulkChildSources::new();
    let mut cursor = 0;
    while cursor < route_indices.len() {
        let end = bulk_group_end(rows, route_indices, cursor, route_indices.len(), 0);
        bitmap |= route_bit(rows[route_indices[cursor]].hash(), 0);
        sources.push(emit_bulk_child(
            rows,
            route_indices,
            cursor,
            end,
            1,
            plans,
            control,
        )?)?;
        cursor = end;
    }
    let children = control.reserve(sources.len, "bulk head children")?;
    if bitmap == FULL_BITMAP {
        plans.push(BulkPlanNode::HeadArray16 { sources, children });
    } else {
        plans.push(BulkPlanNode::HeadBitmap {
            bitmap,
            sources,
            children,
        });
    }
    Ok(())
}

enum BulkAssembly<K, V> {
    Child(Child<K, V>),
    Head(Arc<HeadNode<K, V>>),
}

struct PreparedBulkBuild<K, V> {
    route_indices: Vec<usize>,
    plans: Vec<BulkPlanNode<K, V>>,
    entry_slots: Vec<Option<Arc<Entry<K, V>>>>,
    assemblies: Vec<Option<BulkAssembly<K, V>>>,
    len: usize,
    #[cfg(test)]
    commit_visit_total: usize,
}

const _: () = {
    assert!(size_of::<PreplannedRow<u64, u64>>() == 24);
    assert!(align_of::<PreplannedRow<u64, u64>>() == 8);
};

impl<K, V> PreparedBulkBuild<K, V> {
    fn take_source(
        source: BulkChildSource,
        entries: &mut [Option<Arc<Entry<K, V>>>],
        assemblies: &mut [Option<BulkAssembly<K, V>>],
    ) -> Child<K, V> {
        match source {
            BulkChildSource::Entry(index) => Child::Entry(
                entries[index]
                    .take()
                    .expect("bulk entry source is consumed exactly once"),
            ),
            BulkChildSource::Node(index) => {
                let BulkAssembly::Child(child) = assemblies[index]
                    .take()
                    .expect("bulk child plan is consumed exactly once")
                else {
                    panic!("bulk child source references its head");
                };
                child
            }
        }
    }

    fn fill_sources(
        sources: BulkChildSources,
        children: &mut Vec<Child<K, V>>,
        entries: &mut [Option<Arc<Entry<K, V>>>],
        assemblies: &mut [Option<BulkAssembly<K, V>>],
    ) {
        for source in sources.items.into_iter().take(sources.len) {
            children.push(Self::take_source(
                source.expect("bulk child source prefix is complete"),
                entries,
                assemblies,
            ));
        }
    }

    /// Commit performs no comparison, hashing, reserve, or returned error.
    /// `Arc::new` control blocks remain Rust's allocator-abort boundary.
    fn commit(
        mut self,
        rows: Vec<PreplannedRow<K, V>>,
        _control: &mut BulkPrepareControl,
    ) -> OtpHamtMap<K, V> {
        for row in rows {
            self.entry_slots.push(Some(Arc::new(Entry {
                hash: row.hash,
                key: row.key,
                value: row.value,
            })));
        }
        for plan in self.plans {
            let assembly = match plan {
                BulkPlanNode::Collision {
                    hash,
                    route_start,
                    route_len,
                    mut entries,
                    sequence,
                } => {
                    for route_position in route_start..route_start + route_len {
                        let row_index = self.route_indices[route_position];
                        entries.push(
                            self.entry_slots[row_index]
                                .take()
                                .expect("bulk collision consumes each entry once"),
                        );
                    }
                    BulkAssembly::Child(Child::Collision(Arc::new(CollisionNode {
                        hash,
                        entries: sequence.commit(entries),
                    })))
                }
                BulkPlanNode::Bitmap {
                    bitmap,
                    sources,
                    mut children,
                } => {
                    Self::fill_sources(
                        sources,
                        &mut children,
                        &mut self.entry_slots,
                        &mut self.assemblies,
                    );
                    BulkAssembly::Child(Child::Node(Arc::new(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    })))
                }
                BulkPlanNode::HeadBitmap {
                    bitmap,
                    sources,
                    mut children,
                } => {
                    Self::fill_sources(
                        sources,
                        &mut children,
                        &mut self.entry_slots,
                        &mut self.assemblies,
                    );
                    BulkAssembly::Head(Arc::new(HeadNode::Bitmap(BitmapNode {
                        bitmap,
                        children: finish_prepared_box(children),
                    })))
                }
                BulkPlanNode::HeadArray16 {
                    sources,
                    mut children,
                } => {
                    Self::fill_sources(
                        sources,
                        &mut children,
                        &mut self.entry_slots,
                        &mut self.assemblies,
                    );
                    BulkAssembly::Head(Arc::new(HeadNode::Array16(finish_prepared_box(children))))
                }
            };
            self.assemblies.push(Some(assembly));
        }
        let root = if self.len == 0 {
            None
        } else {
            let BulkAssembly::Head(head) = self
                .assemblies
                .last_mut()
                .and_then(Option::take)
                .expect("nonempty bulk plan finishes with a head")
            else {
                panic!("bulk plan terminal is not a head");
            };
            Some(head)
        };
        assert!(self.entry_slots.iter().all(Option::is_none));
        assert!(self.assemblies.iter().all(Option::is_none));
        #[cfg(test)]
        {
            _control.commit_visits = self.commit_visit_total;
        }
        OtpHamtMap {
            root,
            len: self.len,
        }
    }
}

fn prepare_bulk_build<K, V, B>(
    rows: &[PreplannedRow<K, V>],
    semantics: &B,
    workspace: &mut B::Workspace,
    control: &mut BulkPrepareControl,
) -> Result<PreparedBulkBuild<K, V>, OtpHamtError<B::Error>>
where
    B: BulkKeySemantics<K>,
{
    let len = rows.len();
    let mut indices = control.reserve(len, "bulk strict index workspace")?;
    indices.extend(0..len);
    let mut scratch = control.reserve(len, "bulk merge scratch")?;
    scratch.resize(len, 0);
    stable_merge_sort_indices(&mut indices, &mut scratch, |left, right| {
        control.strict_sort_comparisons =
            control
                .strict_sort_comparisons
                .checked_add(1)
                .ok_or(OtpHamtError::Invariant(
                    "bulk strict-sort comparison counter overflow",
                ))?;
        semantics
            .strict_total_compare(rows[left].key(), rows[right].key(), workspace)
            .map_err(OtpHamtError::Semantic)
    })?;
    validate_bulk_strict_rows(rows, &indices, semantics, workspace, control)?;

    let mut route_indices = scratch;
    for (index, slot) in route_indices.iter_mut().enumerate() {
        *slot = index;
    }
    let mut route_scratch = indices;
    stable_merge_sort_indices(&mut route_indices, &mut route_scratch, |left, right| {
        control.route_sort_comparisons =
            control
                .route_sort_comparisons
                .checked_add(1)
                .ok_or(OtpHamtError::Invariant(
                    "bulk route-sort comparison counter overflow",
                ))?;
        Ok(nibble_reversed_route(rows[left].hash())
            .cmp(&nibble_reversed_route(rows[right].hash()))
            .then_with(|| left.cmp(&right)))
    })?;
    validate_bulk_hamt_rows(rows, &route_indices, semantics, workspace, control)?;

    let plan_count = count_bulk_plan_nodes(rows, &route_indices, control)?;
    let mut plans = control.reserve(plan_count, "bulk plan nodes")?;
    emit_bulk_plan(rows, &route_indices, &mut plans, control)?;
    if plans.len() != plans.capacity() {
        return Err(OtpHamtError::Storage("bulk plan nodes"));
    }
    let entry_slots = control.reserve(len, "bulk entry slots")?;
    let assemblies = control.reserve(plan_count, "bulk assembly slots")?;
    #[cfg(test)]
    let commit_visit_total = len
        .checked_add(plan_count)
        .ok_or(OtpHamtError::Invariant("bulk commit visit count overflow"))?;
    Ok(PreparedBulkBuild {
        route_indices,
        plans,
        entry_slots,
        assemblies,
        len,
        #[cfg(test)]
        commit_visit_total,
    })
}

fn route_index(hash: MapKeyHash64, depth: usize) -> usize {
    debug_assert!(depth < LEVELS);
    ((hash.get() >> (depth as u32 * BITS_PER_LEVEL)) & 0xf) as usize
}

fn route_bit(hash: MapKeyHash64, depth: usize) -> u16 {
    1_u16 << route_index(hash, depth)
}

fn packed_index(bitmap: u16, bit: u16) -> usize {
    (bitmap & bit.wrapping_sub(1)).count_ones() as usize
}

fn exact_vec<T, E>(len: usize, stage: &'static str) -> Result<Vec<T>, OtpHamtError<E>> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).map_err(storage(stage))?;
    if values.capacity() != len {
        return Err(OtpHamtError::Storage(stage));
    }
    Ok(values)
}

fn bitmap_child<K, V, E>(
    node: &BitmapNode<K, V>,
    hash: MapKeyHash64,
    depth: usize,
) -> Result<Option<&Child<K, V>>, OtpHamtError<E>> {
    let bit = route_bit(hash, depth);
    if node.bitmap & bit == 0 {
        return Ok(None);
    }
    node.children
        .get(packed_index(node.bitmap, bit))
        .map(Some)
        .ok_or(OtpHamtError::Invariant("bitmap child is absent"))
}

fn head_child<K, V, E>(
    head: &HeadNode<K, V>,
    hash: MapKeyHash64,
    depth: usize,
) -> Result<Option<&Child<K, V>>, OtpHamtError<E>> {
    match head {
        HeadNode::Bitmap(node) => bitmap_child(node, hash, depth),
        HeadNode::Array16(children) => children
            .get(route_index(hash, depth))
            .map(Some)
            .ok_or(OtpHamtError::Invariant("array head child is absent")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IterDirection {
    Forward,
    Reverse,
}

struct CollisionSequenceIterFrame<'a, K, V> {
    node: &'a CollisionSequenceNode<K, V>,
    next: usize,
}

struct CollisionSequenceIter<'a, K, V> {
    stack: [Option<CollisionSequenceIterFrame<'a, K, V>>; COLLISION_SEQUENCE_STACK_CAPACITY],
    stack_len: usize,
    direction: IterDirection,
    remaining: usize,
}

type CollisionSequenceIterNext<'a, K, V> =
    Result<Option<&'a Arc<Entry<K, V>>>, OtpHamtError<core::convert::Infallible>>;

impl<'a, K, V> CollisionSequenceIter<'a, K, V> {
    fn new(
        sequence: &'a CollisionSequence<K, V>,
        direction: IterDirection,
        consumed: usize,
    ) -> Result<Self, OtpHamtError<core::convert::Infallible>> {
        if consumed > sequence.len {
            return Err(OtpHamtError::Invariant(
                "collision sequence root length is invalid",
            ));
        }
        let mut iter = Self {
            stack: std::array::from_fn(|_| None),
            stack_len: 0,
            direction,
            remaining: sequence.len - consumed,
        };
        if consumed == sequence.len {
            return Ok(iter);
        }
        validate_collision_sequence_root(sequence).map_err(OtpHamtError::Invariant)?;
        let mut ordinal = match direction {
            IterDirection::Forward => consumed,
            IterDirection::Reverse => sequence.len - consumed - 1,
        };
        let mut node = sequence.root.as_ref();
        loop {
            match node {
                CollisionSequenceNode::Leaf { entries } => {
                    if ordinal >= entries.len() {
                        return Err(OtpHamtError::Invariant(
                            "collision sequence leaf ordinal is invalid",
                        ));
                    }
                    let next = match direction {
                        IterDirection::Forward => ordinal,
                        IterDirection::Reverse => entries.len() - ordinal - 1,
                    };
                    iter.push(node, next, core::ptr::eq(node, sequence.root.as_ref()))?;
                    break;
                }
                CollisionSequenceNode::Branch { children, .. } => {
                    let mut selected = None;
                    for (index, child) in children.iter().enumerate() {
                        validate_collision_sequence_node(child.as_ref(), false)
                            .map_err(OtpHamtError::Invariant)?;
                        if ordinal < child.len() {
                            selected = Some((index, child));
                            break;
                        }
                        ordinal =
                            ordinal
                                .checked_sub(child.len())
                                .ok_or(OtpHamtError::Invariant(
                                    "collision sequence branch ordinal underflow",
                                ))?;
                    }
                    let (selected, child) = selected.ok_or(OtpHamtError::Invariant(
                        "collision sequence branch ordinal is absent",
                    ))?;
                    let next = match direction {
                        IterDirection::Forward => selected + 1,
                        IterDirection::Reverse => children.len() - selected,
                    };
                    iter.push(node, next, core::ptr::eq(node, sequence.root.as_ref()))?;
                    node = child.as_ref();
                }
            }
        }
        Ok(iter)
    }

    fn push(
        &mut self,
        node: &'a CollisionSequenceNode<K, V>,
        next: usize,
        root: bool,
    ) -> Result<(), OtpHamtError<core::convert::Infallible>> {
        validate_collision_sequence_node(node, root).map_err(OtpHamtError::Invariant)?;
        let slot = self
            .stack
            .get_mut(self.stack_len)
            .ok_or(OtpHamtError::Invariant(
                "collision sequence exceeds its fixed iterator stack",
            ))?;
        *slot = Some(CollisionSequenceIterFrame { node, next });
        self.stack_len += 1;
        Ok(())
    }

    fn descend_edge(
        &mut self,
        mut node: &'a CollisionSequenceNode<K, V>,
    ) -> Result<(), OtpHamtError<core::convert::Infallible>> {
        loop {
            match node {
                CollisionSequenceNode::Leaf { entries } => {
                    let _ = entries;
                    return self.push(node, 0, false);
                }
                CollisionSequenceNode::Branch { children, .. } => {
                    let selected = match self.direction {
                        IterDirection::Forward => 0,
                        IterDirection::Reverse => {
                            children
                                .len()
                                .checked_sub(1)
                                .ok_or(OtpHamtError::Invariant(
                                    "collision sequence branch is empty",
                                ))?
                        }
                    };
                    self.push(node, 1, false)?;
                    node = children
                        .get(selected)
                        .ok_or(OtpHamtError::Invariant(
                            "collision sequence edge child is absent",
                        ))?
                        .as_ref();
                }
            }
        }
    }

    fn next_checked(&mut self) -> CollisionSequenceIterNext<'a, K, V> {
        if self.remaining == 0 {
            if self.stack_len != 0 {
                return Err(OtpHamtError::Invariant(
                    "collision sequence iterator retained an exhausted path",
                ));
            }
            return Ok(None);
        }
        loop {
            let frame_index = self
                .stack_len
                .checked_sub(1)
                .ok_or(OtpHamtError::Invariant(
                    "collision sequence iterator lost its path",
                ))?;
            let frame = self.stack[frame_index]
                .as_mut()
                .expect("a collision sequence iterator path is contiguous");
            match frame.node {
                CollisionSequenceNode::Leaf { entries } => {
                    let Some(index) = self.direction.index(frame.next, entries.len()) else {
                        self.stack_len -= 1;
                        self.stack[self.stack_len] = None;
                        continue;
                    };
                    frame.next = frame.next.checked_add(1).ok_or(OtpHamtError::Invariant(
                        "collision sequence leaf cursor overflow",
                    ))?;
                    self.remaining -= 1;
                    if self.remaining == 0 {
                        self.stack = std::array::from_fn(|_| None);
                        self.stack_len = 0;
                    }
                    return Ok(Some(&entries[index]));
                }
                CollisionSequenceNode::Branch { children, .. } => {
                    let Some(index) = self.direction.index(frame.next, children.len()) else {
                        self.stack_len -= 1;
                        self.stack[self.stack_len] = None;
                        continue;
                    };
                    frame.next = frame.next.checked_add(1).ok_or(OtpHamtError::Invariant(
                        "collision sequence branch cursor overflow",
                    ))?;
                    let child = children[index].as_ref();
                    self.descend_edge(child)?;
                }
            }
        }
    }
}

impl<'a, K, V> Iterator for CollisionSequenceIter<'a, K, V> {
    type Item = &'a Arc<Entry<K, V>>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_checked()
            .expect("a private collision sequence remains valid")
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> ExactSizeIterator for CollisionSequenceIter<'_, K, V> {}

struct CollisionSequenceOwnedIterFrame<K, V> {
    node: Arc<CollisionSequenceNode<K, V>>,
    next: usize,
}

struct CollisionSequenceOwnedIter<K, V> {
    stack: [Option<CollisionSequenceOwnedIterFrame<K, V>>; COLLISION_SEQUENCE_STACK_CAPACITY],
    stack_len: usize,
    direction: IterDirection,
    remaining: usize,
}

impl<K, V> CollisionSequenceOwnedIter<K, V> {
    fn new(
        sequence: &CollisionSequence<K, V>,
        direction: IterDirection,
        consumed: usize,
    ) -> Result<Self, CursorCoreError> {
        if consumed > sequence.len {
            return Err(CursorCoreError::Invariant(
                "collision sequence cursor position is invalid",
            ));
        }
        let mut iter = Self {
            stack: std::array::from_fn(|_| None),
            stack_len: 0,
            direction,
            remaining: sequence.len - consumed,
        };
        if consumed == sequence.len {
            return Ok(iter);
        }
        validate_collision_sequence_root(sequence).map_err(CursorCoreError::Invariant)?;
        let mut ordinal = match direction {
            IterDirection::Forward => consumed,
            IterDirection::Reverse => sequence.len - consumed - 1,
        };
        let mut node = Arc::clone(&sequence.root);
        loop {
            match node.as_ref() {
                CollisionSequenceNode::Leaf { entries } => {
                    if ordinal >= entries.len() {
                        return Err(CursorCoreError::Invariant(
                            "collision sequence leaf ordinal is invalid",
                        ));
                    }
                    let next = match direction {
                        IterDirection::Forward => ordinal,
                        IterDirection::Reverse => entries.len() - ordinal - 1,
                    };
                    let root = Arc::ptr_eq(&node, &sequence.root);
                    iter.push(node, next, root)?;
                    break;
                }
                CollisionSequenceNode::Branch { children, .. } => {
                    let mut selected = None;
                    for (index, child) in children.iter().enumerate() {
                        validate_collision_sequence_node(child.as_ref(), false)
                            .map_err(CursorCoreError::Invariant)?;
                        if ordinal < child.len() {
                            selected = Some((index, Arc::clone(child)));
                            break;
                        }
                        ordinal =
                            ordinal
                                .checked_sub(child.len())
                                .ok_or(CursorCoreError::Invariant(
                                    "collision sequence branch ordinal underflow",
                                ))?;
                    }
                    let (selected, child) = selected.ok_or(CursorCoreError::Invariant(
                        "collision sequence branch ordinal is absent",
                    ))?;
                    let next = match direction {
                        IterDirection::Forward => selected + 1,
                        IterDirection::Reverse => children.len() - selected,
                    };
                    let root = Arc::ptr_eq(&node, &sequence.root);
                    iter.push(node, next, root)?;
                    node = child;
                }
            }
        }
        Ok(iter)
    }

    fn push(
        &mut self,
        node: Arc<CollisionSequenceNode<K, V>>,
        next: usize,
        root: bool,
    ) -> Result<(), CursorCoreError> {
        validate_collision_sequence_node(node.as_ref(), root)
            .map_err(CursorCoreError::Invariant)?;
        let slot = self
            .stack
            .get_mut(self.stack_len)
            .ok_or(CursorCoreError::Invariant(
                "collision sequence exceeds its fixed cursor stack",
            ))?;
        *slot = Some(CollisionSequenceOwnedIterFrame { node, next });
        self.stack_len += 1;
        Ok(())
    }

    fn descend_edge(
        &mut self,
        mut node: Arc<CollisionSequenceNode<K, V>>,
    ) -> Result<(), CursorCoreError> {
        loop {
            match node.as_ref() {
                CollisionSequenceNode::Leaf { .. } => return self.push(node, 0, false),
                CollisionSequenceNode::Branch { children, .. } => {
                    let selected = match self.direction {
                        IterDirection::Forward => 0,
                        IterDirection::Reverse => {
                            children
                                .len()
                                .checked_sub(1)
                                .ok_or(CursorCoreError::Invariant(
                                    "collision sequence branch is empty",
                                ))?
                        }
                    };
                    let child = children
                        .get(selected)
                        .ok_or(CursorCoreError::Invariant(
                            "collision sequence edge child is absent",
                        ))?
                        .clone();
                    self.push(node, 1, false)?;
                    node = child;
                }
            }
        }
    }

    fn next_checked(&mut self) -> Result<Option<Arc<Entry<K, V>>>, CursorCoreError> {
        if self.remaining == 0 {
            if self.stack_len != 0 {
                return Err(CursorCoreError::Invariant(
                    "collision sequence cursor retained an exhausted path",
                ));
            }
            return Ok(None);
        }
        loop {
            let frame_index = self
                .stack_len
                .checked_sub(1)
                .ok_or(CursorCoreError::Invariant(
                    "collision sequence cursor lost its path",
                ))?;
            let frame = self.stack[frame_index]
                .as_mut()
                .expect("a collision sequence cursor path is contiguous");
            match frame.node.as_ref() {
                CollisionSequenceNode::Leaf { entries } => {
                    let Some(index) = self.direction.index(frame.next, entries.len()) else {
                        self.stack_len -= 1;
                        self.stack[self.stack_len] = None;
                        continue;
                    };
                    frame.next = frame.next.checked_add(1).ok_or(CursorCoreError::Invariant(
                        "collision sequence leaf cursor overflow",
                    ))?;
                    self.remaining -= 1;
                    let entry = Arc::clone(&entries[index]);
                    if self.remaining == 0 {
                        self.stack = std::array::from_fn(|_| None);
                        self.stack_len = 0;
                    }
                    return Ok(Some(entry));
                }
                CollisionSequenceNode::Branch { children, .. } => {
                    let Some(index) = self.direction.index(frame.next, children.len()) else {
                        self.stack_len -= 1;
                        self.stack[self.stack_len] = None;
                        continue;
                    };
                    frame.next = frame.next.checked_add(1).ok_or(CursorCoreError::Invariant(
                        "collision sequence branch cursor overflow",
                    ))?;
                    let child = Arc::clone(&children[index]);
                    self.descend_edge(child)?;
                }
            }
        }
    }
}

const ITER_STACK_CAPACITY: usize = LEVELS + 1;
const PHYSICAL_STACK_CAPACITY: usize = ITER_STACK_CAPACITY + COLLISION_SEQUENCE_STACK_CAPACITY;

const CURSOR_CHECKPOINT_VERSION: u64 = 0x4452_4d01_0000_0000;
const CURSOR_CHECKPOINT_VERSION_MASK: u64 = 0xffff_ffff_0000_0000;
const CURSOR_CHECKPOINT_DIRECTION_BIT: u64 = 1;
const CURSOR_CHECKPOINT_COLLISION_BIT: u64 = 1 << 1;
const CURSOR_CHECKPOINT_DEPTH_SHIFT: u32 = 2;
const CURSOR_CHECKPOINT_DEPTH_MASK: u64 = 0x1f << CURSOR_CHECKPOINT_DEPTH_SHIFT;
const CURSOR_CHECKPOINT_LOW_MASK: u64 = CURSOR_CHECKPOINT_DIRECTION_BIT
    | CURSOR_CHECKPOINT_COLLISION_BIT
    | CURSOR_CHECKPOINT_DEPTH_MASK;

/// Opaque physical position for one current entry in an immutable HAMT.
///
/// The token is a path capability, not map-version identity. A compatible
/// immutable map may accept a token created from another map with the same
/// physical coordinate. The future Term-map iterator retains its exact map
/// separately, matching OTP's `[Path | Map]` protocol.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OtpHamtCursorCheckpoint {
    control: u64,
    expected_len: u64,
    visited: u64,
    packed_path: u64,
    collision_ordinal: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorCheckpointKind {
    Direct,
    Collision,
}

#[derive(Clone, Copy)]
struct DecodedCursorCheckpoint {
    direction: IterDirection,
    kind: CursorCheckpointKind,
    route_depth: usize,
    expected_len: usize,
    visited: usize,
    packed_path: u64,
    collision_ordinal: usize,
}

/// Failure while restoring or advancing an untrusted physical checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OtpHamtResumeError {
    InvalidCheckpoint(&'static str),
    Invariant(&'static str),
}

impl fmt::Display for OtpHamtResumeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCheckpoint(message) => {
                write!(formatter, "invalid HAMT cursor checkpoint: {message}")
            }
            Self::Invariant(message) => write!(formatter, "invalid HAMT invariant: {message}"),
        }
    }
}

impl std::error::Error for OtpHamtResumeError {}

impl OtpHamtCursorCheckpoint {
    /// Conservative route probes for one borrowed representation selection.
    pub(crate) const fn snapshot_route_work_bound() -> usize {
        4 * ITER_STACK_CAPACITY * FANOUT
    }

    /// Conservative collision child-validation probes for that selection.
    pub(crate) const fn snapshot_collision_work_bound() -> usize {
        4 * COLLISION_SEQUENCE_STACK_CAPACITY
            * COLLISION_SEQUENCE_FANOUT
            * COLLISION_SEQUENCE_FANOUT
    }

    /// Decode an inert physical checkpoint without following any source edge.
    pub(crate) fn snapshot_is_collision(&self) -> Result<bool, OtpHamtResumeError> {
        Ok(matches!(
            self.decode()?.kind,
            CursorCheckpointKind::Collision
        ))
    }

    /// Canonical little-endian number limbs.
    ///
    /// The control word is the nonzero most-significant limb. Requiring exactly
    /// five limbs prevents alternate integer encodings of one checkpoint.
    pub(crate) const fn to_number_limbs(self) -> [u64; 5] {
        [
            self.collision_ordinal,
            self.packed_path,
            self.visited,
            self.expected_len,
            self.control,
        ]
    }

    pub(crate) fn from_number_limbs(limbs: &[u64]) -> Result<Self, OtpHamtResumeError> {
        let [
            collision_ordinal,
            packed_path,
            visited,
            expected_len,
            control,
        ] = limbs
        else {
            return Err(OtpHamtResumeError::InvalidCheckpoint(
                "checkpoint integer must contain exactly five limbs",
            ));
        };
        let checkpoint = Self {
            control: *control,
            expected_len: *expected_len,
            visited: *visited,
            packed_path: *packed_path,
            collision_ordinal: *collision_ordinal,
        };
        checkpoint.decode()?;
        Ok(checkpoint)
    }

    fn new(
        direction: IterDirection,
        kind: CursorCheckpointKind,
        route_depth: usize,
        expected_len: usize,
        visited: usize,
        packed_path: u64,
        collision_ordinal: usize,
    ) -> Self {
        debug_assert!((1..=LEVELS).contains(&route_depth));
        let control = CURSOR_CHECKPOINT_VERSION
            | match direction {
                IterDirection::Forward => 0,
                IterDirection::Reverse => CURSOR_CHECKPOINT_DIRECTION_BIT,
            }
            | match kind {
                CursorCheckpointKind::Direct => 0,
                CursorCheckpointKind::Collision => CURSOR_CHECKPOINT_COLLISION_BIT,
            }
            | ((route_depth as u64) << CURSOR_CHECKPOINT_DEPTH_SHIFT);
        Self {
            control,
            expected_len: expected_len as u64,
            visited: visited as u64,
            packed_path,
            collision_ordinal: collision_ordinal as u64,
        }
    }

    fn decode(self) -> Result<DecodedCursorCheckpoint, OtpHamtResumeError> {
        if self.control & CURSOR_CHECKPOINT_VERSION_MASK != CURSOR_CHECKPOINT_VERSION {
            return Err(OtpHamtResumeError::InvalidCheckpoint(
                "checkpoint version is absent or unsupported",
            ));
        }
        if self.control & !(CURSOR_CHECKPOINT_VERSION_MASK | CURSOR_CHECKPOINT_LOW_MASK) != 0 {
            return Err(OtpHamtResumeError::InvalidCheckpoint(
                "checkpoint control contains noncanonical reserved bits",
            ));
        }
        let route_depth = ((self.control & CURSOR_CHECKPOINT_DEPTH_MASK)
            >> CURSOR_CHECKPOINT_DEPTH_SHIFT) as usize;
        if !(1..=LEVELS).contains(&route_depth) {
            return Err(OtpHamtResumeError::InvalidCheckpoint(
                "checkpoint route depth is outside the 64-bit trie",
            ));
        }
        if route_depth < LEVELS && self.packed_path >> (route_depth * BITS_PER_LEVEL as usize) != 0
        {
            return Err(OtpHamtResumeError::InvalidCheckpoint(
                "checkpoint path contains unused high nibbles",
            ));
        }
        let expected_len = usize::try_from(self.expected_len).map_err(|_| {
            OtpHamtResumeError::InvalidCheckpoint("checkpoint map length exceeds this target")
        })?;
        let visited = usize::try_from(self.visited).map_err(|_| {
            OtpHamtResumeError::InvalidCheckpoint("checkpoint visit count exceeds this target")
        })?;
        if expected_len == 0 || visited == 0 || visited > expected_len {
            return Err(OtpHamtResumeError::InvalidCheckpoint(
                "checkpoint counts do not name a current entry",
            ));
        }
        let kind = if self.control & CURSOR_CHECKPOINT_COLLISION_BIT == 0 {
            if self.collision_ordinal != 0 {
                return Err(OtpHamtResumeError::InvalidCheckpoint(
                    "direct checkpoint has a collision ordinal",
                ));
            }
            CursorCheckpointKind::Direct
        } else {
            CursorCheckpointKind::Collision
        };
        let collision_ordinal = usize::try_from(self.collision_ordinal).map_err(|_| {
            OtpHamtResumeError::InvalidCheckpoint("collision ordinal exceeds this target")
        })?;
        Ok(DecodedCursorCheckpoint {
            direction: if self.control & CURSOR_CHECKPOINT_DIRECTION_BIT == 0 {
                IterDirection::Forward
            } else {
                IterDirection::Reverse
            },
            kind,
            route_depth,
            expected_len,
            visited,
            packed_path: self.packed_path,
            collision_ordinal,
        })
    }
}

impl IterDirection {
    fn index(self, consumed: usize, len: usize) -> Option<usize> {
        if consumed >= len {
            return None;
        }
        match self {
            Self::Forward => Some(consumed),
            Self::Reverse => len.checked_sub(consumed)?.checked_sub(1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorCoreError {
    InvalidCheckpoint(&'static str),
    Invariant(&'static str),
}

impl CursorCoreError {
    fn trusted(self) -> OtpHamtError<core::convert::Infallible> {
        match self {
            Self::Invariant(message) => OtpHamtError::Invariant(message),
            Self::InvalidCheckpoint(_) => OtpHamtError::Invariant(
                "trusted HAMT cursor unexpectedly carried checkpoint provenance",
            ),
        }
    }

    fn resumed(self) -> OtpHamtResumeError {
        match self {
            Self::InvalidCheckpoint(message) => OtpHamtResumeError::InvalidCheckpoint(message),
            Self::Invariant(message) => OtpHamtResumeError::Invariant(message),
        }
    }
}

impl From<CursorCoreError> for OtpHamtError<core::convert::Infallible> {
    fn from(error: CursorCoreError) -> Self {
        error.trusted()
    }
}

#[derive(Clone, Copy)]
enum CursorProvenance {
    Fresh,
    Resumed,
}

impl CursorProvenance {
    fn count_error(self, message: &'static str) -> CursorCoreError {
        match self {
            Self::Fresh => CursorCoreError::Invariant(message),
            Self::Resumed => CursorCoreError::InvalidCheckpoint(message),
        }
    }
}

enum CursorContainerRef<'a, K, V> {
    Head(&'a HeadNode<K, V>),
    Bitmap(&'a BitmapNode<K, V>),
}

enum CursorTransitionRef<'a, K, V> {
    Entry(&'a Arc<Entry<K, V>>),
    Bitmap(&'a Arc<BitmapNode<K, V>>, usize),
    Collision(&'a Arc<CollisionNode<K, V>>),
    Exhausted,
}

fn cursor_transition<'a, K, V>(
    container: CursorContainerRef<'a, K, V>,
    consumed: usize,
    internal_depth: usize,
    direction: IterDirection,
) -> Result<CursorTransitionRef<'a, K, V>, CursorCoreError> {
    let children = match container {
        CursorContainerRef::Head(node) => match node {
            HeadNode::Bitmap(bitmap) => {
                validate_cursor_bitmap(bitmap, "invalid cursor head bitmap")?;
                bitmap.children.as_ref()
            }
            HeadNode::Array16(children) => {
                if children.len() != FANOUT {
                    return Err(CursorCoreError::Invariant(
                        "cursor array head is not exactly sixteen children",
                    ));
                }
                children.as_ref()
            }
        },
        CursorContainerRef::Bitmap(node) => {
            validate_cursor_bitmap(node, "invalid cursor internal bitmap")?;
            node.children.as_ref()
        }
    };
    let Some(index) = direction.index(consumed, children.len()) else {
        return Ok(CursorTransitionRef::Exhausted);
    };
    match &children[index] {
        Child::Entry(entry) => Ok(CursorTransitionRef::Entry(entry)),
        Child::Node(node) => {
            let next_depth = internal_depth
                .checked_add(1)
                .ok_or(CursorCoreError::Invariant("cursor route depth overflow"))?;
            if next_depth >= LEVELS {
                return Err(CursorCoreError::Invariant(
                    "cursor bitmap exceeds the 64-bit route",
                ));
            }
            Ok(CursorTransitionRef::Bitmap(node, next_depth))
        }
        Child::Collision(node) => Ok(CursorTransitionRef::Collision(node)),
    }
}

struct BorrowedCollisionCursor<'a, K, V> {
    node: &'a CollisionNode<K, V>,
    hash: MapKeyHash64,
    len: usize,
    iter: CollisionSequenceIter<'a, K, V>,
}

impl<'a, K, V> BorrowedCollisionCursor<'a, K, V> {
    fn new(
        node: &'a CollisionNode<K, V>,
        direction: IterDirection,
        consumed: usize,
    ) -> Result<Self, CursorCoreError> {
        validate_collision_sequence_root(&node.entries).map_err(CursorCoreError::Invariant)?;
        let iter = CollisionSequenceIter::new(&node.entries, direction, consumed)
            .map_err(|_| CursorCoreError::Invariant("invalid cursor collision sequence"))?;
        Ok(Self {
            node,
            hash: node.hash,
            len: node.entries.len(),
            iter,
        })
    }

    fn next(&mut self, consumed: usize) -> Result<Option<&'a Entry<K, V>>, CursorCoreError> {
        if self.len.checked_sub(self.iter.remaining) != Some(consumed) {
            return Err(CursorCoreError::Invariant(
                "collision sequence cursor position disagrees with its frame",
            ));
        }
        let entry = self
            .iter
            .next_checked()
            .map_err(|_| CursorCoreError::Invariant("invalid cursor collision sequence"))?;
        if let Some(entry) = entry {
            #[cfg(test)]
            CURSOR_COLLISION_VALIDATION_VISITS.with(|visits| {
                visits.set(
                    visits
                        .get()
                        .checked_add(1)
                        .expect("test cursor validation counter stays bounded"),
                );
            });
            if entry.hash != self.hash {
                return Err(CursorCoreError::Invariant("invalid cursor collision node"));
            }
        }
        Ok(entry.map(Arc::as_ref))
    }
}

struct OwningCollisionCursor<K, V> {
    node: Arc<CollisionNode<K, V>>,
    len: usize,
    iter: CollisionSequenceOwnedIter<K, V>,
}

impl<K, V> OwningCollisionCursor<K, V> {
    fn new(
        node: Arc<CollisionNode<K, V>>,
        direction: IterDirection,
        consumed: usize,
    ) -> Result<Self, CursorCoreError> {
        validate_collision_sequence_root(&node.entries).map_err(CursorCoreError::Invariant)?;
        let iter = CollisionSequenceOwnedIter::new(&node.entries, direction, consumed)?;
        let len = node.entries.len();
        Ok(Self { node, len, iter })
    }

    fn next(&mut self, consumed: usize) -> Result<Option<Arc<Entry<K, V>>>, CursorCoreError> {
        if self.len.checked_sub(self.iter.remaining) != Some(consumed) {
            return Err(CursorCoreError::Invariant(
                "collision sequence cursor position disagrees with its frame",
            ));
        }
        let entry = self.iter.next_checked()?;
        if let Some(entry) = entry.as_ref() {
            #[cfg(test)]
            CURSOR_COLLISION_VALIDATION_VISITS.with(|visits| {
                visits.set(
                    visits
                        .get()
                        .checked_add(1)
                        .expect("test cursor validation counter stays bounded"),
                );
            });
            if entry.hash != self.node.hash {
                return Err(CursorCoreError::Invariant("invalid cursor collision node"));
            }
        }
        Ok(entry)
    }
}

enum BorrowedCursorContainer<'a, K, V> {
    Head(&'a HeadNode<K, V>),
    Bitmap(&'a BitmapNode<K, V>),
}

enum OwningCursorContainer<K, V> {
    Head(Arc<HeadNode<K, V>>),
    Bitmap(Arc<BitmapNode<K, V>>),
}

enum CursorAccessStep<C, D, I> {
    Entry(I),
    Descend(C, usize),
    Collision(D),
    Exhausted,
}

type CursorAccessTransition<C, D, I> = Result<CursorAccessStep<C, D, I>, CursorCoreError>;

trait CursorAccess<K, V> {
    type Container;
    type Collision;
    type Item;

    fn transition(
        container: &mut Self::Container,
        consumed: usize,
        internal_depth: usize,
        direction: IterDirection,
    ) -> CursorAccessTransition<Self::Container, Self::Collision, Self::Item>;

    fn collision_next(
        collision: &mut Self::Collision,
        consumed: usize,
    ) -> Result<Option<Self::Item>, CursorCoreError>;

    fn collision_seek(
        collision: &mut Self::Collision,
        consumed: usize,
        direction: IterDirection,
    ) -> Result<(), CursorCoreError>;
}

struct BorrowedCursorAccess<'a>(core::marker::PhantomData<&'a ()>);
struct OwningCursorAccess;

impl<'a, K: 'a, V: 'a> CursorAccess<K, V> for BorrowedCursorAccess<'a> {
    type Container = BorrowedCursorContainer<'a, K, V>;
    type Collision = BorrowedCollisionCursor<'a, K, V>;
    type Item = &'a Entry<K, V>;

    fn transition(
        container: &mut Self::Container,
        consumed: usize,
        internal_depth: usize,
        direction: IterDirection,
    ) -> Result<CursorAccessStep<Self::Container, Self::Collision, Self::Item>, CursorCoreError>
    {
        let view = match container {
            BorrowedCursorContainer::Head(node) => CursorContainerRef::Head(node),
            BorrowedCursorContainer::Bitmap(node) => CursorContainerRef::Bitmap(node),
        };
        Ok(
            match cursor_transition(view, consumed, internal_depth, direction)? {
                CursorTransitionRef::Entry(entry) => CursorAccessStep::Entry(entry),
                CursorTransitionRef::Bitmap(node, depth) => {
                    CursorAccessStep::Descend(BorrowedCursorContainer::Bitmap(node), depth)
                }
                CursorTransitionRef::Collision(node) => {
                    CursorAccessStep::Collision(BorrowedCollisionCursor::new(node, direction, 0)?)
                }
                CursorTransitionRef::Exhausted => CursorAccessStep::Exhausted,
            },
        )
    }

    fn collision_next(
        collision: &mut Self::Collision,
        consumed: usize,
    ) -> Result<Option<Self::Item>, CursorCoreError> {
        collision.next(consumed)
    }

    fn collision_seek(
        collision: &mut Self::Collision,
        consumed: usize,
        direction: IterDirection,
    ) -> Result<(), CursorCoreError> {
        *collision = BorrowedCollisionCursor::new(collision.node, direction, consumed)?;
        Ok(())
    }
}

impl<K, V> CursorAccess<K, V> for OwningCursorAccess {
    type Container = OwningCursorContainer<K, V>;
    type Collision = OwningCollisionCursor<K, V>;
    type Item = Arc<Entry<K, V>>;

    fn transition(
        container: &mut Self::Container,
        consumed: usize,
        internal_depth: usize,
        direction: IterDirection,
    ) -> Result<CursorAccessStep<Self::Container, Self::Collision, Self::Item>, CursorCoreError>
    {
        let view = match container {
            OwningCursorContainer::Head(node) => CursorContainerRef::Head(node),
            OwningCursorContainer::Bitmap(node) => CursorContainerRef::Bitmap(node),
        };
        Ok(
            match cursor_transition(view, consumed, internal_depth, direction)? {
                CursorTransitionRef::Entry(entry) => CursorAccessStep::Entry(entry.clone()),
                CursorTransitionRef::Bitmap(node, depth) => {
                    CursorAccessStep::Descend(OwningCursorContainer::Bitmap(node.clone()), depth)
                }
                CursorTransitionRef::Collision(node) => CursorAccessStep::Collision(
                    OwningCollisionCursor::new(node.clone(), direction, 0)?,
                ),
                CursorTransitionRef::Exhausted => CursorAccessStep::Exhausted,
            },
        )
    }

    fn collision_next(
        collision: &mut Self::Collision,
        consumed: usize,
    ) -> Result<Option<Self::Item>, CursorCoreError> {
        collision.next(consumed)
    }

    fn collision_seek(
        collision: &mut Self::Collision,
        consumed: usize,
        direction: IterDirection,
    ) -> Result<(), CursorCoreError> {
        let node = Arc::clone(&collision.node);
        *collision = OwningCollisionCursor::new(node, direction, consumed)?;
        Ok(())
    }
}

struct CursorFrame<C> {
    container: C,
    next: usize,
    internal_depth: usize,
}

struct CursorCore<A, K, V>
where
    A: CursorAccess<K, V>,
{
    stack: [Option<CursorFrame<A::Container>>; ITER_STACK_CAPACITY],
    stack_len: usize,
    collision: Option<A::Collision>,
    collision_next: usize,
    current: Option<A::Item>,
    direction: IterDirection,
    expected_len: usize,
    visited: usize,
    provenance: CursorProvenance,
}

impl<A, K, V> CursorCore<A, K, V>
where
    A: CursorAccess<K, V>,
{
    fn new(
        root: Option<A::Container>,
        expected_len: usize,
        direction: IterDirection,
    ) -> Result<Self, CursorCoreError> {
        let mut core = Self {
            stack: std::array::from_fn(|_| None),
            stack_len: 0,
            collision: None,
            collision_next: 0,
            current: None,
            direction,
            expected_len,
            visited: 0,
            provenance: CursorProvenance::Fresh,
        };
        if let Some(root) = root {
            core.push(root, 0)?;
            core.seek_next()?;
        } else if expected_len != 0 {
            return Err(CursorCoreError::Invariant(
                "cursor root and length disagree",
            ));
        }
        Ok(core)
    }

    fn push(
        &mut self,
        container: A::Container,
        internal_depth: usize,
    ) -> Result<(), CursorCoreError> {
        let slot = self
            .stack
            .get_mut(self.stack_len)
            .ok_or(CursorCoreError::Invariant(
                "cursor exceeds the fixed physical route depth",
            ))?;
        *slot = Some(CursorFrame {
            container,
            next: 0,
            internal_depth,
        });
        self.stack_len += 1;
        Ok(())
    }

    fn advance(&mut self) -> Result<bool, CursorCoreError> {
        self.current = None;
        self.seek_next()
    }

    fn seek_next(&mut self) -> Result<bool, CursorCoreError> {
        loop {
            if let Some(collision) = self.collision.as_mut() {
                let entry = A::collision_next(collision, self.collision_next)?;
                let Some(entry) = entry else {
                    self.collision = None;
                    self.collision_next = 0;
                    continue;
                };
                self.collision_next =
                    self.collision_next
                        .checked_add(1)
                        .ok_or(CursorCoreError::Invariant(
                            "cursor collision position overflow",
                        ))?;
                self.visited = self
                    .visited
                    .checked_add(1)
                    .ok_or(self.provenance.count_error("cursor entry count overflow"))?;
                if self.visited > self.expected_len {
                    return Err(self
                        .provenance
                        .count_error("cursor found more entries than map length"));
                }
                self.current = Some(entry);
                return Ok(true);
            }
            let Some(frame) = self
                .stack_len
                .checked_sub(1)
                .and_then(|index| self.stack.get_mut(index))
                .and_then(Option::as_mut)
            else {
                if self.visited != self.expected_len {
                    return Err(self
                        .provenance
                        .count_error("cursor entry count disagrees with map length"));
                }
                return Ok(false);
            };
            let step = A::transition(
                &mut frame.container,
                frame.next,
                frame.internal_depth,
                self.direction,
            )?;
            if !matches!(step, CursorAccessStep::Exhausted) {
                frame.next = frame
                    .next
                    .checked_add(1)
                    .ok_or(CursorCoreError::Invariant("cursor position overflow"))?;
            }
            match step {
                CursorAccessStep::Entry(entry) => {
                    self.visited = self
                        .visited
                        .checked_add(1)
                        .ok_or(self.provenance.count_error("cursor entry count overflow"))?;
                    if self.visited > self.expected_len {
                        return Err(self
                            .provenance
                            .count_error("cursor found more entries than map length"));
                    }
                    self.current = Some(entry);
                    return Ok(true);
                }
                CursorAccessStep::Descend(container, internal_depth) => {
                    self.push(container, internal_depth)?;
                }
                CursorAccessStep::Collision(collision) => {
                    self.collision = Some(collision);
                    self.collision_next = 0;
                }
                CursorAccessStep::Exhausted => {
                    self.stack_len -= 1;
                    self.stack[self.stack_len] = None;
                }
            }
        }
    }
}

impl<K, V> CursorCore<OwningCursorAccess, K, V> {
    fn resume(
        map: &OtpHamtMap<K, V>,
        checkpoint: DecodedCursorCheckpoint,
    ) -> Result<Self, CursorCoreError> {
        if map.root.is_none() != (map.len == 0) {
            return Err(CursorCoreError::Invariant(
                "cursor root and length disagree",
            ));
        }
        if map.len != checkpoint.expected_len {
            return Err(CursorCoreError::InvalidCheckpoint(
                "checkpoint map length does not match the supplied map",
            ));
        }
        let root = map.root.as_ref().ok_or(CursorCoreError::InvalidCheckpoint(
            "checkpoint cannot resume in an empty map",
        ))?;
        let mut core = Self {
            stack: std::array::from_fn(|_| None),
            stack_len: 0,
            collision: None,
            collision_next: 0,
            current: None,
            direction: checkpoint.direction,
            expected_len: checkpoint.expected_len,
            visited: checkpoint.visited,
            provenance: CursorProvenance::Resumed,
        };
        core.push(OwningCursorContainer::Head(root.clone()), 0)?;

        for level in 0..checkpoint.route_depth {
            let ordinal = ((checkpoint.packed_path >> (level * BITS_PER_LEVEL as usize))
                & (FANOUT as u64 - 1)) as usize;
            let frame_index = core
                .stack_len
                .checked_sub(1)
                .ok_or(CursorCoreError::Invariant(
                    "resumed cursor lost its root frame",
                ))?;
            let step = {
                let frame = core.stack[frame_index]
                    .as_mut()
                    .ok_or(CursorCoreError::Invariant("resumed cursor frame is absent"))?;
                OwningCursorAccess::transition(
                    &mut frame.container,
                    ordinal,
                    frame.internal_depth,
                    checkpoint.direction,
                )?
            };
            core.stack[frame_index]
                .as_mut()
                .expect("the resumed frame was just validated")
                .next = ordinal
                .checked_add(1)
                .ok_or(CursorCoreError::InvalidCheckpoint(
                    "checkpoint child ordinal overflow",
                ))?;

            let final_route_level = level + 1 == checkpoint.route_depth;
            if !final_route_level {
                match step {
                    CursorAccessStep::Descend(container, internal_depth)
                        if matches!(&container, OwningCursorContainer::Bitmap(_)) =>
                    {
                        core.push(container, internal_depth)?;
                    }
                    CursorAccessStep::Entry(_)
                    | CursorAccessStep::Descend(_, _)
                    | CursorAccessStep::Collision(_)
                    | CursorAccessStep::Exhausted => {
                        return Err(CursorCoreError::InvalidCheckpoint(
                            "checkpoint path ends before its declared route depth",
                        ));
                    }
                }
                continue;
            }

            match (checkpoint.kind, step) {
                (CursorCheckpointKind::Direct, CursorAccessStep::Entry(entry)) => {
                    core.current = Some(entry);
                }
                (CursorCheckpointKind::Collision, CursorAccessStep::Collision(mut collision)) => {
                    if checkpoint.collision_ordinal >= collision.len {
                        return Err(CursorCoreError::InvalidCheckpoint(
                            "checkpoint collision ordinal is absent",
                        ));
                    }
                    OwningCursorAccess::collision_seek(
                        &mut collision,
                        checkpoint.collision_ordinal,
                        checkpoint.direction,
                    )?;
                    let entry = OwningCursorAccess::collision_next(
                        &mut collision,
                        checkpoint.collision_ordinal,
                    )?
                    .ok_or(CursorCoreError::InvalidCheckpoint(
                        "checkpoint collision ordinal is absent",
                    ))?;
                    core.collision_next = checkpoint.collision_ordinal.checked_add(1).ok_or(
                        CursorCoreError::InvalidCheckpoint("checkpoint collision ordinal overflow"),
                    )?;
                    core.collision = Some(collision);
                    core.current = Some(entry);
                }
                (CursorCheckpointKind::Direct, _) | (CursorCheckpointKind::Collision, _) => {
                    return Err(CursorCoreError::InvalidCheckpoint(
                        "checkpoint kind does not match its physical coordinate",
                    ));
                }
            }
        }
        Ok(core)
    }

    fn checkpoint(&self) -> Option<OtpHamtCursorCheckpoint> {
        self.current.as_ref()?;
        let mut packed_path = 0_u64;
        let mut route_depth = 0_usize;
        let mut kind = CursorCheckpointKind::Direct;
        let mut collision_ordinal = 0_usize;

        for frame in &self.stack[..self.stack_len] {
            let frame = frame
                .as_ref()
                .expect("a live private cursor has a contiguous frame stack");
            let ordinal = frame
                .next
                .checked_sub(1)
                .expect("a current private cursor consumed every retained frame");
            assert!(
                route_depth < LEVELS && ordinal < FANOUT,
                "a private cursor coordinate fits the 64-bit physical route"
            );
            packed_path |= (ordinal as u64) << (route_depth * BITS_PER_LEVEL as usize);
            route_depth += 1;
        }
        if self.collision.is_some() {
            kind = CursorCheckpointKind::Collision;
            collision_ordinal = self
                .collision_next
                .checked_sub(1)
                .expect("a current collision cursor consumed one entry");
        }
        Some(OtpHamtCursorCheckpoint::new(
            self.direction,
            kind,
            route_depth,
            self.expected_len,
            self.visited,
            packed_path,
            collision_ordinal,
        ))
    }
}

/// Borrowed physical DFS over valid private map entries.
pub(crate) struct OtpHamtIter<'a, K: 'a, V: 'a> {
    core: CursorCore<BorrowedCursorAccess<'a>, K, V>,
}

impl<'a, K, V> OtpHamtIter<'a, K, V> {
    fn new(map: &'a OtpHamtMap<K, V>, direction: IterDirection) -> Self {
        let root = map.root.as_deref().map(BorrowedCursorContainer::Head);
        Self {
            core: CursorCore::new(root, map.len, direction)
                .expect("private HAMT iterator encountered invalid topology"),
        }
    }
}

impl<'a, K: 'a, V: 'a> Iterator for OtpHamtIter<'a, K, V> {
    type Item = &'a Entry<K, V>;

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.core.current.take()?;
        self.core
            .advance()
            .expect("private HAMT iterator encountered invalid topology");
        Some(current)
    }
}

fn validate_cursor_bitmap<K, V>(
    node: &BitmapNode<K, V>,
    message: &'static str,
) -> Result<(), CursorCoreError> {
    if node.bitmap == 0 || node.children.len() != node.bitmap.count_ones() as usize {
        return Err(CursorCoreError::Invariant(message));
    }
    Ok(())
}

/// Owning allocation-free cursor over one immutable physical map version.
pub(crate) struct OtpHamtCursor<K, V> {
    core: CursorCore<OwningCursorAccess, K, V>,
}

impl<K, V> OtpHamtCursor<K, V> {
    fn new(
        map: &OtpHamtMap<K, V>,
        direction: IterDirection,
    ) -> Result<Self, OtpHamtError<core::convert::Infallible>> {
        if map.root.is_none() != (map.len == 0) {
            return Err(OtpHamtError::Invariant("cursor root and length disagree"));
        }
        let root = map
            .root
            .as_ref()
            .map(|root| OwningCursorContainer::Head(root.clone()));
        Ok(Self {
            core: CursorCore::new(root, map.len, direction)?,
        })
    }

    pub(crate) fn current(&self) -> Option<&Entry<K, V>> {
        self.core.current.as_deref()
    }

    pub(crate) fn advance(&mut self) -> Result<bool, OtpHamtError<core::convert::Infallible>> {
        self.core.advance().map_err(CursorCoreError::trusted)
    }

    pub(crate) fn checkpoint(&self) -> Option<OtpHamtCursorCheckpoint> {
        self.core.checkpoint()
    }

    pub(crate) const fn stack_depth(&self) -> usize {
        self.core.stack_len + self.core.collision.is_some() as usize
    }

    pub(crate) const fn heap_reserved_bytes(&self) -> usize {
        0
    }
}

/// Owning cursor restored from an untrusted physical checkpoint.
///
/// Keeping this wrapper distinct preserves precise attribution if a forged
/// visit count is detectable only when the cursor later reaches exhaustion.
pub(crate) struct OtpHamtResumedCursor<K, V> {
    core: CursorCore<OwningCursorAccess, K, V>,
}

impl<K, V> OtpHamtResumedCursor<K, V> {
    fn new(
        map: &OtpHamtMap<K, V>,
        checkpoint: OtpHamtCursorCheckpoint,
    ) -> Result<Self, OtpHamtResumeError> {
        let checkpoint = checkpoint.decode()?;
        Ok(Self {
            core: CursorCore::resume(map, checkpoint).map_err(CursorCoreError::resumed)?,
        })
    }

    pub(crate) fn current(&self) -> Option<&Entry<K, V>> {
        self.core.current.as_deref()
    }

    pub(crate) fn advance(&mut self) -> Result<bool, OtpHamtResumeError> {
        self.core.advance().map_err(CursorCoreError::resumed)
    }

    pub(crate) fn checkpoint(&self) -> Option<OtpHamtCursorCheckpoint> {
        self.core.checkpoint()
    }

    pub(crate) const fn stack_depth(&self) -> usize {
        self.core.stack_len + self.core.collision.is_some() as usize
    }

    pub(crate) const fn heap_reserved_bytes(&self) -> usize {
        0
    }
}

/// Allocation-free physical traversal event.
///
/// Start and end events preserve every node and collision boundary. Entries
/// expose only their borrowed route hash, key, and value through [`Entry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OtpHamtAllocationIdentity {
    address: usize,
    kind: u8,
}

pub(crate) enum OtpHamtPhysicalEvent<'a, K, V> {
    Empty,
    HeadBitmapStart {
        identity: OtpHamtAllocationIdentity,
        bitmap: u16,
        child_count: usize,
        child_bytes: usize,
        node_bytes: usize,
    },
    HeadArray16Start {
        identity: OtpHamtAllocationIdentity,
        child_count: usize,
        child_bytes: usize,
        node_bytes: usize,
    },
    BitmapStart {
        identity: OtpHamtAllocationIdentity,
        bitmap: u16,
        child_count: usize,
        child_bytes: usize,
        node_bytes: usize,
    },
    CollisionStart {
        identity: OtpHamtAllocationIdentity,
        hash: MapKeyHash64,
        len: usize,
        node_bytes: usize,
    },
    CollisionSequenceLeafStart {
        identity: OtpHamtAllocationIdentity,
        entry_count: usize,
        entry_bytes: usize,
        node_bytes: usize,
    },
    CollisionSequenceBranchStart {
        identity: OtpHamtAllocationIdentity,
        child_count: usize,
        child_bytes: usize,
        node_bytes: usize,
    },
    Entry(&'a Entry<K, V>),
    HeadEnd,
    BitmapEnd,
    CollisionEnd,
    CollisionSequenceEnd,
}

impl<K, V> OtpHamtPhysicalEvent<'_, K, V> {
    pub(crate) fn allocation_identity(&self) -> Option<OtpHamtAllocationIdentity> {
        match self {
            Self::HeadBitmapStart { identity, .. }
            | Self::HeadArray16Start { identity, .. }
            | Self::BitmapStart { identity, .. }
            | Self::CollisionStart { identity, .. }
            | Self::CollisionSequenceLeafStart { identity, .. }
            | Self::CollisionSequenceBranchStart { identity, .. } => Some(*identity),
            Self::Entry(entry) => Some(OtpHamtAllocationIdentity {
                address: (*entry as *const Entry<K, V>).addr(),
                kind: 3,
            }),
            Self::Empty
            | Self::HeadEnd
            | Self::BitmapEnd
            | Self::CollisionEnd
            | Self::CollisionSequenceEnd => None,
        }
    }
}

#[derive(Clone, Copy)]
enum PhysicalPhase {
    Start,
    Items,
    End,
}

enum PhysicalContainer<'a, K, V> {
    HeadBitmap {
        bitmap: u16,
        children: &'a [Child<K, V>],
    },
    HeadArray16 {
        children: &'a [Child<K, V>],
    },
    Bitmap {
        bitmap: u16,
        children: &'a [Child<K, V>],
    },
    Collision {
        identity: OtpHamtAllocationIdentity,
        hash: MapKeyHash64,
        len: usize,
        root: &'a Arc<CollisionSequenceNode<K, V>>,
    },
    CollisionSequenceLeaf {
        identity: OtpHamtAllocationIdentity,
        entries: &'a [Arc<Entry<K, V>>],
    },
    CollisionSequenceBranch {
        identity: OtpHamtAllocationIdentity,
        children: &'a [Arc<CollisionSequenceNode<K, V>>],
    },
}

struct PhysicalFrame<'a, K, V> {
    container: PhysicalContainer<'a, K, V>,
    next: usize,
    phase: PhysicalPhase,
}

enum PhysicalStep<'a, K, V> {
    Event(OtpHamtPhysicalEvent<'a, K, V>),
    Push(PhysicalFrame<'a, K, V>),
    Continue,
}

impl<'a, K, V> PhysicalFrame<'a, K, V> {
    fn head(head: &'a HeadNode<K, V>) -> Self {
        let container = match head {
            HeadNode::Bitmap(node) => PhysicalContainer::HeadBitmap {
                bitmap: node.bitmap,
                children: &node.children,
            },
            HeadNode::Array16(children) => PhysicalContainer::HeadArray16 { children },
        };
        Self {
            container,
            next: 0,
            phase: PhysicalPhase::Start,
        }
    }

    fn bitmap(node: &'a BitmapNode<K, V>) -> Self {
        Self {
            container: PhysicalContainer::Bitmap {
                bitmap: node.bitmap,
                children: &node.children,
            },
            next: 0,
            phase: PhysicalPhase::Start,
        }
    }

    fn collision(node: &'a Arc<CollisionNode<K, V>>) -> Self {
        Self {
            container: PhysicalContainer::Collision {
                identity: OtpHamtAllocationIdentity {
                    address: Arc::as_ptr(node).addr(),
                    kind: 2,
                },
                hash: node.hash,
                len: node.entries.len,
                root: &node.entries.root,
            },
            next: 0,
            phase: PhysicalPhase::Start,
        }
    }

    fn collision_sequence(node: &'a Arc<CollisionSequenceNode<K, V>>) -> Self {
        let container = match node.as_ref() {
            CollisionSequenceNode::Leaf { entries } => PhysicalContainer::CollisionSequenceLeaf {
                identity: OtpHamtAllocationIdentity {
                    address: Arc::as_ptr(node).addr(),
                    kind: 4,
                },
                entries,
            },
            CollisionSequenceNode::Branch { children, .. } => {
                PhysicalContainer::CollisionSequenceBranch {
                    identity: OtpHamtAllocationIdentity {
                        address: Arc::as_ptr(node).addr(),
                        kind: 5,
                    },
                    children,
                }
            }
        };
        Self {
            container,
            next: 0,
            phase: PhysicalPhase::Start,
        }
    }

    fn advance(&mut self) -> PhysicalStep<'a, K, V> {
        match self.phase {
            PhysicalPhase::Start => {
                self.phase = PhysicalPhase::Items;
                PhysicalStep::Event(match &self.container {
                    PhysicalContainer::HeadBitmap { bitmap, children } => {
                        OtpHamtPhysicalEvent::HeadBitmapStart {
                            identity: OtpHamtAllocationIdentity {
                                address: children.as_ptr().addr(),
                                kind: 0,
                            },
                            bitmap: *bitmap,
                            child_count: children.len(),
                            child_bytes: size_of_val(*children),
                            node_bytes: size_of::<HeadNode<K, V>>(),
                        }
                    }
                    PhysicalContainer::HeadArray16 { children } => {
                        OtpHamtPhysicalEvent::HeadArray16Start {
                            identity: OtpHamtAllocationIdentity {
                                address: children.as_ptr().addr(),
                                kind: 0,
                            },
                            child_count: children.len(),
                            child_bytes: size_of_val(*children),
                            node_bytes: size_of::<HeadNode<K, V>>(),
                        }
                    }
                    PhysicalContainer::Bitmap { bitmap, children } => {
                        OtpHamtPhysicalEvent::BitmapStart {
                            identity: OtpHamtAllocationIdentity {
                                address: children.as_ptr().addr(),
                                kind: 1,
                            },
                            bitmap: *bitmap,
                            child_count: children.len(),
                            child_bytes: size_of_val(*children),
                            node_bytes: size_of::<BitmapNode<K, V>>(),
                        }
                    }
                    PhysicalContainer::Collision {
                        identity,
                        hash,
                        len,
                        ..
                    } => OtpHamtPhysicalEvent::CollisionStart {
                        identity: *identity,
                        hash: *hash,
                        len: *len,
                        node_bytes: size_of::<CollisionNode<K, V>>(),
                    },
                    PhysicalContainer::CollisionSequenceLeaf { identity, entries } => {
                        OtpHamtPhysicalEvent::CollisionSequenceLeafStart {
                            identity: *identity,
                            entry_count: entries.len(),
                            entry_bytes: size_of_val(*entries),
                            node_bytes: size_of::<CollisionSequenceNode<K, V>>(),
                        }
                    }
                    PhysicalContainer::CollisionSequenceBranch { identity, children } => {
                        OtpHamtPhysicalEvent::CollisionSequenceBranchStart {
                            identity: *identity,
                            child_count: children.len(),
                            child_bytes: size_of_val(*children),
                            node_bytes: size_of::<CollisionSequenceNode<K, V>>(),
                        }
                    }
                })
            }
            PhysicalPhase::Items => match &self.container {
                PhysicalContainer::HeadBitmap { children, .. }
                | PhysicalContainer::HeadArray16 { children, .. }
                | PhysicalContainer::Bitmap { children, .. } => {
                    let Some(child) = children.get(self.next) else {
                        self.phase = PhysicalPhase::End;
                        return PhysicalStep::Continue;
                    };
                    self.next += 1;
                    match child {
                        Child::Entry(entry) => {
                            PhysicalStep::Event(OtpHamtPhysicalEvent::Entry(entry))
                        }
                        Child::Node(node) => PhysicalStep::Push(Self::bitmap(node)),
                        Child::Collision(collision) => {
                            PhysicalStep::Push(Self::collision(collision))
                        }
                    }
                }
                PhysicalContainer::Collision { root, .. } => {
                    if self.next != 0 {
                        self.phase = PhysicalPhase::End;
                        return PhysicalStep::Continue;
                    }
                    self.next = 1;
                    PhysicalStep::Push(Self::collision_sequence(root))
                }
                PhysicalContainer::CollisionSequenceLeaf { entries, .. } => {
                    let Some(entry) = entries.get(self.next) else {
                        self.phase = PhysicalPhase::End;
                        return PhysicalStep::Continue;
                    };
                    self.next += 1;
                    PhysicalStep::Event(OtpHamtPhysicalEvent::Entry(entry))
                }
                PhysicalContainer::CollisionSequenceBranch { children, .. } => {
                    let Some(child) = children.get(self.next) else {
                        self.phase = PhysicalPhase::End;
                        return PhysicalStep::Continue;
                    };
                    self.next += 1;
                    PhysicalStep::Push(Self::collision_sequence(child))
                }
            },
            PhysicalPhase::End => PhysicalStep::Event(match &self.container {
                PhysicalContainer::HeadBitmap { .. } | PhysicalContainer::HeadArray16 { .. } => {
                    OtpHamtPhysicalEvent::HeadEnd
                }
                PhysicalContainer::Bitmap { .. } => OtpHamtPhysicalEvent::BitmapEnd,
                PhysicalContainer::Collision { .. } => OtpHamtPhysicalEvent::CollisionEnd,
                PhysicalContainer::CollisionSequenceLeaf { .. }
                | PhysicalContainer::CollisionSequenceBranch { .. } => {
                    OtpHamtPhysicalEvent::CollisionSequenceEnd
                }
            }),
        }
    }
}

/// Fixed-inline forward traversal of the complete physical HAMT shape.
pub(crate) struct OtpHamtPhysicalEvents<'a, K, V> {
    stack: [Option<PhysicalFrame<'a, K, V>>; PHYSICAL_STACK_CAPACITY],
    stack_len: usize,
    empty_pending: bool,
}

impl<'a, K, V> OtpHamtPhysicalEvents<'a, K, V> {
    fn new(head: Option<&'a HeadNode<K, V>>) -> Self {
        let mut events = Self {
            stack: std::array::from_fn(|_| None),
            stack_len: 0,
            empty_pending: head.is_none(),
        };
        if let Some(head) = head {
            events.push(PhysicalFrame::head(head));
        }
        events
    }

    fn push(&mut self, frame: PhysicalFrame<'a, K, V>) {
        assert!(
            self.stack_len < PHYSICAL_STACK_CAPACITY,
            "physical HAMT iterator exceeds the fixed route depth"
        );
        self.stack[self.stack_len] = Some(frame);
        self.stack_len += 1;
    }

    fn pop(&mut self) {
        self.stack_len = self
            .stack_len
            .checked_sub(1)
            .expect("physical HAMT iterator stack is nonempty");
        self.stack[self.stack_len] = None;
    }

    /// Skip the children of the container whose start event was just yielded.
    ///
    /// The caller still receives the matching end event. This is the narrow
    /// deduplication seam for a multi-root physical census; it exposes no HAMT
    /// node, entry, or owner handle.
    pub(crate) fn skip_current_container(&mut self) {
        let frame = self
            .stack
            .get_mut(
                self.stack_len
                    .checked_sub(1)
                    .expect("physical HAMT census has a current container"),
            )
            .and_then(Option::as_mut)
            .expect("physical HAMT census current container is live");
        assert!(
            matches!(frame.phase, PhysicalPhase::Items) && frame.next == 0,
            "physical HAMT subtree skip follows its start event"
        );
        frame.phase = PhysicalPhase::End;
    }
}

impl<'a, K, V> Iterator for OtpHamtPhysicalEvents<'a, K, V> {
    type Item = OtpHamtPhysicalEvent<'a, K, V>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.empty_pending {
            self.empty_pending = false;
            return Some(OtpHamtPhysicalEvent::Empty);
        }
        loop {
            let frame = self.stack.get_mut(self.stack_len.checked_sub(1)?)?;
            let step = frame.as_mut()?.advance();
            match step {
                PhysicalStep::Event(event) => {
                    if matches!(
                        event,
                        OtpHamtPhysicalEvent::HeadEnd
                            | OtpHamtPhysicalEvent::BitmapEnd
                            | OtpHamtPhysicalEvent::CollisionEnd
                            | OtpHamtPhysicalEvent::CollisionSequenceEnd
                    ) {
                        self.pop();
                    }
                    return Some(event);
                }
                PhysicalStep::Push(frame) => self.push(frame),
                PhysicalStep::Continue => {}
            }
        }
    }
}

const _: () = {
    assert!(size_of::<MapKeyHash64>() == 8);
    assert!(align_of::<MapKeyHash64>() == 8);
    assert!(size_of::<Entry<u64, u64>>() == 24);
    assert!(align_of::<Entry<u64, u64>>() == 8);
    assert!(size_of::<Child<u64, u64>>() == 16);
    assert!(align_of::<Child<u64, u64>>() == 8);
    assert!(size_of::<HeadNode<u64, u64>>() == 24);
    assert!(align_of::<HeadNode<u64, u64>>() == 8);
    assert!(size_of::<OtpHamtMap<u64, u64>>() == 16);
    assert!(align_of::<OtpHamtMap<u64, u64>>() == 8);
    assert!(size_of::<BitmapNode<u64, u64>>() == 24);
    assert!(align_of::<BitmapNode<u64, u64>>() == 8);
    assert!(size_of::<CollisionNode<u64, u64>>() == 24);
    assert!(align_of::<CollisionNode<u64, u64>>() == 8);
    assert!(size_of::<OtpHamtPhysicalEvent<'static, u64, u64>>() == 48);
    assert!(align_of::<OtpHamtPhysicalEvent<'static, u64, u64>>() == 8);
    assert!(size_of::<OtpHamtPhysicalEvents<'static, u64, u64>>() == 2_448);
    assert!(align_of::<OtpHamtPhysicalEvents<'static, u64, u64>>() == 8);
    assert!(size_of::<OtpHamtCursorCheckpoint>() == 40);
    assert!(align_of::<OtpHamtCursorCheckpoint>() == 8);
};

#[cfg(test)]
mod tests {
    use super::*;
    use core::convert::Infallible;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct U64Semantics;

    struct U64ValueIdentity;

    #[derive(Default)]
    struct BulkU64Workspace {
        strict_total_calls: usize,
        strict_eq_calls: usize,
        compare_calls: usize,
        armed: bool,
        fail_compare_at: Option<usize>,
    }

    struct BulkU64Semantics {
        comparator_equal: bool,
    }

    impl KeySemantics<u64> for BulkU64Semantics {
        type Error = &'static str;
        type Workspace = BulkU64Workspace;

        fn strict_eq(
            &self,
            left: &u64,
            right: &u64,
            workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            assert!(!workspace.armed, "strict equality ran during commit");
            workspace.strict_eq_calls += 1;
            Ok(left == right)
        }

        fn compare(
            &self,
            left: &u64,
            right: &u64,
            workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            assert!(!workspace.armed, "HAMT comparison ran during commit");
            let call = workspace.compare_calls;
            workspace.compare_calls += 1;
            if workspace.fail_compare_at == Some(call) {
                return Err("armed bulk comparison failure");
            }
            Ok(if self.comparator_equal {
                Ordering::Equal
            } else {
                left.cmp(right)
            })
        }
    }

    impl BulkKeySemantics<u64> for BulkU64Semantics {
        fn strict_total_compare(
            &self,
            left: &u64,
            right: &u64,
            workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            assert!(!workspace.armed, "strict total order ran during commit");
            workspace.strict_total_calls += 1;
            Ok(left.cmp(right))
        }
    }

    #[derive(Debug)]
    struct TrackedOwner {
        identity: u64,
        semantic: u64,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for TrackedOwner {
        fn drop(&mut self) {
            self.drops.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }

    struct TrackedSemantics;

    impl KeySemantics<TrackedOwner> for TrackedSemantics {
        type Error = Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            Ok(left.semantic == right.semantic)
        }

        fn compare(
            &self,
            left: &TrackedOwner,
            right: &TrackedOwner,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(left.semantic.cmp(&right.semantic))
        }
    }

    struct TrackedValueIdentity;

    impl ValueIdentity<TrackedOwner> for TrackedValueIdentity {
        fn identical(&self, left: &TrackedOwner, right: &TrackedOwner) -> bool {
            left.identity == right.identity
        }
    }

    fn tracked(identity: u64, semantic: u64, drops: &Arc<AtomicUsize>) -> TrackedOwner {
        TrackedOwner {
            identity,
            semantic,
            drops: drops.clone(),
        }
    }

    fn tracked_entry_arc_counts(
        map: &OtpHamtMap<TrackedOwner, TrackedOwner>,
    ) -> Vec<(*const Entry<TrackedOwner, TrackedOwner>, usize)> {
        fn visit(
            child: &Child<TrackedOwner, TrackedOwner>,
            counts: &mut Vec<(*const Entry<TrackedOwner, TrackedOwner>, usize)>,
        ) {
            match child {
                Child::Entry(entry) => {
                    counts.push((Arc::as_ptr(entry), Arc::strong_count(entry)));
                }
                Child::Node(node) => {
                    for child in &node.children {
                        visit(child, counts);
                    }
                }
                Child::Collision(collision) => {
                    for entry in &collision.entries {
                        counts.push((Arc::as_ptr(entry), Arc::strong_count(entry)));
                    }
                }
            }
        }

        let mut counts = Vec::new();
        match map.root.as_deref() {
            None => {}
            Some(HeadNode::Bitmap(head)) => {
                for child in &head.children {
                    visit(child, &mut counts);
                }
            }
            Some(HeadNode::Array16(children)) => {
                for child in children {
                    visit(child, &mut counts);
                }
            }
        }
        counts
    }

    impl ValueIdentity<u64> for U64ValueIdentity {
        fn identical(&self, stored: &u64, incoming: &u64) -> bool {
            stored == incoming
        }
    }

    fn insert_u64(
        map: &OtpHamtMap<u64, u64>,
        route: MapKeyHash64,
        key: u64,
        value: u64,
        policy: InsertPolicy,
    ) -> Result<OtpHamtMutation<u64, u64>, OtpHamtInsertError<u64, u64, Infallible>> {
        map.insert(
            route,
            key,
            value,
            policy,
            &U64Semantics,
            &mut (),
            &U64ValueIdentity,
        )
    }

    fn bulk_rows(rows: &[(u64, u64)]) -> Vec<PreplannedRow<u64, u64>> {
        rows.iter()
            .map(|(route, key)| PreplannedRow::new(hash(*route), *key, *key + 100))
            .collect()
    }

    fn sequential_rows(rows: &[(u64, u64)]) -> OtpHamtMap<u64, u64> {
        let mut map = OtpHamtMap::new();
        for (route, key) in rows {
            map = insert_u64(&map, hash(*route), *key, *key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        map
    }

    fn bulk_ok<K, V, E>(
        result: Result<OtpHamtMap<K, V>, OtpHamtBulkError<K, V, E>>,
    ) -> OtpHamtMap<K, V> {
        match result {
            Ok(map) => map,
            Err(_) => panic!("bulk build must succeed"),
        }
    }

    fn bulk_error<K, V, E>(
        result: Result<OtpHamtMap<K, V>, OtpHamtBulkError<K, V, E>>,
    ) -> OtpHamtBulkError<K, V, E> {
        match result {
            Err(error) => error,
            Ok(_) => panic!("bulk build must fail"),
        }
    }

    impl KeySemantics<u64> for U64Semantics {
        type Error = core::convert::Infallible;
        type Workspace = ();

        fn strict_eq(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<bool, Self::Error> {
            Ok(left == right)
        }

        fn compare(
            &self,
            left: &u64,
            right: &u64,
            _workspace: &mut Self::Workspace,
        ) -> Result<Ordering, Self::Error> {
            Ok(left.cmp(right))
        }
    }

    fn hash(value: u64) -> MapKeyHash64 {
        MapKeyHash64::from_raw(value)
    }

    fn test_collision_sequence<K, V>(entries: Vec<Arc<Entry<K, V>>>) -> CollisionSequence<K, V> {
        CollisionSequence::from_ordered_entries::<Infallible, _>(
            &entries,
            &mut InsertPrepareControl::default(),
        )
        .expect("test collision sequence is valid")
    }

    fn test_u64_collision_leaf(
        route: MapKeyHash64,
        start: u64,
        len: usize,
    ) -> Arc<CollisionSequenceNode<u64, u64>> {
        Arc::new(CollisionSequenceNode::Leaf {
            entries: (0..len)
                .map(|offset| {
                    let key = start + offset as u64;
                    Arc::new(Entry {
                        hash: route,
                        key,
                        value: key + 100,
                    })
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        })
    }

    fn test_collision_branch(
        len: usize,
        height: usize,
        children: Vec<Arc<CollisionSequenceNode<u64, u64>>>,
    ) -> Arc<CollisionSequenceNode<u64, u64>> {
        Arc::new(CollisionSequenceNode::Branch {
            len,
            height,
            children: children.into_boxed_slice(),
        })
    }

    fn test_collision_map(
        route: MapKeyHash64,
        sequence: CollisionSequence<u64, u64>,
    ) -> OtpHamtMap<u64, u64> {
        let len = sequence.len;
        OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1 << route_index(route, 0),
                children: vec![Child::Collision(Arc::new(CollisionNode {
                    hash: route,
                    entries: sequence,
                }))]
                .into_boxed_slice(),
            }))),
            len,
        }
    }

    fn test_u64_collision_sequence(route: MapKeyHash64, len: usize) -> CollisionSequence<u64, u64> {
        test_collision_sequence(
            (0..len)
                .map(|key| {
                    Arc::new(Entry {
                        hash: route,
                        key: key as u64,
                        value: key as u64 + 100,
                    })
                })
                .collect(),
        )
    }

    fn test_u64_two_level_collision_sequence(
        route: MapKeyHash64,
        branch_occupancies: &[usize],
    ) -> CollisionSequence<u64, u64> {
        let mut next_key = 0_u64;
        let children = branch_occupancies
            .iter()
            .map(|occupancy| {
                let leaves = (0..*occupancy)
                    .map(|_| {
                        let leaf = test_u64_collision_leaf(route, next_key, 8);
                        next_key += 8;
                        leaf
                    })
                    .collect::<Vec<_>>();
                test_collision_branch(occupancy * 8, 1, leaves)
            })
            .collect::<Vec<_>>();
        CollisionSequence {
            len: next_key as usize,
            root: test_collision_branch(next_key as usize, 2, children),
        }
    }

    #[test]
    fn topology_rewrite_memo_visits_shared_version_entries_once() {
        let mut current = sequential_rows(
            &(0_u64..128)
                .map(|key| (key.wrapping_mul(0x9e37_79b9), key))
                .collect::<Vec<_>>(),
        );
        let mut versions = vec![current.clone()];
        for generation in 0_u64..96 {
            let key = generation % 128;
            current = insert_u64(
                &current,
                hash(key.wrapping_mul(0x9e37_79b9)),
                key,
                10_000 + generation,
                InsertPolicy::Put,
            )
            .unwrap()
            .map;
            versions.push(current.clone());
        }

        let unique_source_allocations = versions
            .iter()
            .flat_map(OtpHamtMap::physical_events)
            .filter_map(|event| event.allocation_identity())
            .collect::<HashSet<_>>();
        let unique_count = |kind| {
            unique_source_allocations
                .iter()
                .filter(|identity| identity.kind == kind)
                .count()
        };
        let unique_source_entries = unique_count(3);
        let mut transforms = 0_usize;
        let mut memo = OtpHamtTopologyRewriteMemo::default();
        let rewritten = versions
            .iter()
            .map(|map| {
                map.rewrite_shared_topology(&mut memo, &mut |key, value| {
                    transforms += 1;
                    Ok::<_, Infallible>((*key, value + 1))
                })
                .unwrap()
            })
            .collect::<Vec<_>>();

        assert_eq!(transforms, unique_source_entries);
        assert_eq!(memo.heads.len(), unique_count(0));
        assert_eq!(memo.bitmaps.len(), unique_count(1));
        assert_eq!(memo.collisions.len(), unique_count(2));
        assert_eq!(memo.entries.len(), unique_source_entries);
        for (source, destination) in versions.iter().zip(&rewritten) {
            assert_eq!(source.len(), destination.len());
            for entry in source.iter() {
                let lookup = destination
                    .get(entry.hash(), entry.key(), &U64Semantics, &mut ())
                    .unwrap()
                    .entry
                    .unwrap();
                assert_eq!(*lookup.value(), entry.value() + 1);
            }
        }
    }

    #[test]
    fn topology_rewrite_memo_preserves_shared_collision_sequence_nodes() {
        let route = hash(7);
        let source = sequential_rows(&(0_u64..257).map(|key| (7, key)).collect::<Vec<_>>());
        let changed = insert_u64(&source, route, 128, 90_128, InsertPolicy::Put)
            .unwrap()
            .map;

        let identities = |map: &OtpHamtMap<u64, u64>, kind| {
            map.physical_events()
                .filter_map(|event| event.allocation_identity())
                .filter(|identity| identity.kind == kind)
                .collect::<HashSet<_>>()
        };
        let source_leaves = identities(&source, 4);
        let changed_leaves = identities(&changed, 4);
        let source_branches = identities(&source, 5);
        let changed_branches = identities(&changed, 5);
        assert!(!source_leaves.is_empty());
        assert!(!source_branches.is_empty());
        let shared_leaves = source_leaves.intersection(&changed_leaves).count();
        let shared_branches = source_branches.intersection(&changed_branches).count();
        assert!(shared_leaves > 0);
        assert!(shared_branches > 0);

        let unique_leaves = source_leaves.union(&changed_leaves).count();
        let unique_branches = source_branches.union(&changed_branches).count();
        let unique_entries = [&source, &changed]
            .into_iter()
            .flat_map(|map| map.physical_events())
            .filter_map(|event| event.allocation_identity())
            .filter(|identity| identity.kind == 3)
            .collect::<HashSet<_>>()
            .len();
        let mut transforms = 0_usize;
        let mut memo = OtpHamtTopologyRewriteMemo::default();
        let rewritten_source = source
            .rewrite_shared_topology(&mut memo, &mut |key, value| {
                transforms += 1;
                Ok::<_, Infallible>((*key, value + 1))
            })
            .unwrap();
        let rewritten_changed = changed
            .rewrite_shared_topology(&mut memo, &mut |key, value| {
                transforms += 1;
                Ok::<_, Infallible>((*key, value + 1))
            })
            .unwrap();

        assert_eq!(transforms, unique_entries);
        assert_eq!(memo.collision_leaves.len(), unique_leaves);
        assert_eq!(memo.collision_branches.len(), unique_branches);
        let rewritten_source_leaves = identities(&rewritten_source, 4);
        let rewritten_changed_leaves = identities(&rewritten_changed, 4);
        let rewritten_source_branches = identities(&rewritten_source, 5);
        let rewritten_changed_branches = identities(&rewritten_changed, 5);
        assert_eq!(
            rewritten_source_leaves
                .intersection(&rewritten_changed_leaves)
                .count(),
            shared_leaves
        );
        assert_eq!(
            rewritten_source_branches
                .intersection(&rewritten_changed_branches)
                .count(),
            shared_branches
        );
        assert_eq!(
            *rewritten_source
                .get(route, &128, &U64Semantics, &mut ())
                .unwrap()
                .entry
                .unwrap()
                .value(),
            229
        );
        assert_eq!(
            *rewritten_changed
                .get(route, &128, &U64Semantics, &mut ())
                .unwrap()
                .entry
                .unwrap()
                .value(),
            90_129
        );
    }

    #[test]
    fn selected_query_retries_path_allocation_without_semantic_replay() {
        let source = sequential_rows(&[(7, 1), (7, 2), (7, 3)]);
        let route = source.prepare_query_route(hash(7)).unwrap();
        assert_eq!(route.candidate_count(), 3);
        assert_eq!(route.report().route_depth, 1);
        assert_eq!(*route.candidate(1).unwrap().unwrap().key(), 2);

        let selected = route.select(1).unwrap();
        assert_eq!(
            (*selected.key().unwrap(), *selected.value().unwrap()),
            (2, 102)
        );
        let error = match selected.try_prepare_remove_with_reserve_fault(0) {
            Ok(_) => panic!("the selected path-copy reservation must reject"),
            Err(error) => error,
        };
        let (cause, selected) = error.into_parts();
        assert!(matches!(cause, OtpHamtError::Storage(_)));
        assert_eq!(
            (*selected.key().unwrap(), *selected.value().unwrap()),
            (2, 102)
        );

        let prepared = match selected.try_prepare_remove() {
            Ok(prepared) => prepared,
            Err(_) => panic!("the selected path-copy retry must succeed"),
        };
        let removed = prepared.commit();
        assert_eq!(source.len(), 3);
        assert_eq!(removed.map.len(), 2);
        let removed_entry = removed.removed;
        assert_eq!((*removed_entry.key(), *removed_entry.value()), (2, 102));
        assert!(
            removed
                .map
                .get(hash(7), &2, &U64Semantics, &mut ())
                .unwrap()
                .entry
                .is_none()
        );
    }

    #[test]
    fn selected_query_removes_through_internal_bitmap_route() {
        let source = sequential_rows(&[(0x0001, 1), (0x0011, 17), (0x0002, 2)]);
        let route = source.prepare_query_route(hash(0x0011)).unwrap();
        assert_eq!(route.candidate_count(), 1);
        assert_eq!(route.report().route_depth, 2);
        assert_eq!(*route.candidate(0).unwrap().unwrap().key(), 17);

        let selected = route.select(0).unwrap();
        let prepared = match selected.try_prepare_remove() {
            Ok(prepared) => prepared,
            Err(_) => panic!("the internal-bitmap removal must prepare"),
        };
        let removed = prepared.commit();

        assert_eq!(source.len(), 3);
        assert_eq!(removed.map.len(), 2);
        assert_eq!(*removed.removed.key(), 17);
        assert!(
            removed
                .map
                .get(hash(0x0011), &17, &U64Semantics, &mut ())
                .unwrap()
                .entry
                .is_none()
        );
        for (route, key) in [(0x0001, 1), (0x0002, 2)] {
            let survivor = removed
                .map
                .get(hash(route), &key, &U64Semantics, &mut ())
                .unwrap()
                .entry
                .unwrap();
            assert_eq!((*survivor.key(), *survivor.value()), (key, key + 100));
        }
    }

    #[test]
    fn selected_query_removes_from_large_collision_by_fixed_depth_path_copy() {
        const ENTRIES: usize = 4096;
        let route_hash = hash(7);
        let mut collision_entries = Vec::with_capacity(ENTRIES);
        for key in 0..ENTRIES {
            collision_entries.push(Arc::new(Entry {
                hash: route_hash,
                key,
                value: key + 10_000,
            }));
        }
        let collision = Arc::new(CollisionNode {
            hash: route_hash,
            entries: test_collision_sequence(collision_entries),
        });
        let route_index = route_index(route_hash, 0);
        let source = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1_u16 << route_index,
                children: vec![Child::Collision(collision)].into_boxed_slice(),
            }))),
            len: ENTRIES,
        };

        let route = source.prepare_query_route(route_hash).unwrap();
        assert_eq!(route.candidate_count(), ENTRIES);
        assert_eq!(
            *route.candidate(ENTRIES - 1).unwrap().unwrap().key(),
            ENTRIES - 1
        );
        let selected = route.select(ENTRIES - 1).unwrap();
        let prepared = match selected.try_prepare_remove() {
            Ok(prepared) => prepared,
            Err(_) => panic!("large collision removal preparation must succeed"),
        };
        let removed = prepared.commit();
        assert_eq!(removed.map.len(), ENTRIES - 1);
        assert_eq!(*removed.removed.key(), ENTRIES - 1);
    }

    #[test]
    fn selected_query_replaces_large_collision_without_semantic_replay() {
        const ENTRIES: usize = 4096;
        let route_hash = hash(7);
        let mut collision_entries = Vec::with_capacity(ENTRIES);
        for key in 0..ENTRIES {
            let key = key as u64;
            collision_entries.push(Arc::new(Entry {
                hash: route_hash,
                key,
                value: key + 10_000,
            }));
        }
        let collision = Arc::new(CollisionNode {
            hash: route_hash,
            entries: test_collision_sequence(collision_entries),
        });
        let route_index = route_index(route_hash, 0);
        let source = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1_u16 << route_index,
                children: vec![Child::Collision(collision)].into_boxed_slice(),
            }))),
            len: ENTRIES,
        };

        let selected = source
            .prepare_query_route(route_hash)
            .unwrap()
            .select(ENTRIES - 1)
            .unwrap();
        let error = match selected.try_prepare_replace_with_reserve_fault(
            (ENTRIES - 1) as u64,
            99_999,
            0,
        ) {
            Ok(_) => panic!("selected replacement reserve must fail"),
            Err(error) => error,
        };
        let (cause, selected, key, value) = error.into_parts();
        assert!(matches!(cause, OtpHamtError::Storage(_)));
        assert_eq!((key, value), ((ENTRIES - 1) as u64, 99_999));

        let prepared = match selected.try_prepare_replace(key, value) {
            Ok(prepared) => prepared,
            Err(_) => panic!("selected replacement retry must succeed"),
        };
        let replaced = prepared.commit();
        assert_eq!(source.len(), ENTRIES);
        assert_eq!(replaced.map.len(), ENTRIES);
        assert!(!replaced.inserted);
        assert_eq!(
            *replaced.previous.unwrap().value(),
            (ENTRIES - 1) as u64 + 10_000
        );
        assert_eq!(
            *replaced
                .map
                .get(route_hash, &((ENTRIES - 1) as u64), &U64Semantics, &mut ())
                .unwrap()
                .entry
                .unwrap()
                .value(),
            99_999
        );
        assert_eq!(
            *source
                .get(route_hash, &((ENTRIES - 1) as u64), &U64Semantics, &mut ())
                .unwrap()
                .entry
                .unwrap()
                .value(),
            (ENTRIES - 1) as u64 + 10_000
        );
    }

    #[test]
    fn proven_collision_order_inserts_by_fixed_depth_path_copy() {
        const ENTRIES: usize = 4096;
        const INSERTION: usize = ENTRIES / 2;
        let route_hash = hash(11);
        let mut collision_entries = Vec::with_capacity(ENTRIES);
        for ordinal in 0..ENTRIES {
            let key = (ordinal as u64) * 2;
            collision_entries.push(Arc::new(Entry {
                hash: route_hash,
                key,
                value: key + 10_000,
            }));
        }
        let collision = Arc::new(CollisionNode {
            hash: route_hash,
            entries: test_collision_sequence(collision_entries),
        });
        let route_index = route_index(route_hash, 0);
        let source = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1_u16 << route_index,
                children: vec![Child::Collision(collision)].into_boxed_slice(),
            }))),
            len: ENTRIES,
        };
        let incoming_key = (INSERTION as u64) * 2 - 1;

        let route = source.prepare_query_route(route_hash).unwrap();
        assert_eq!(route.candidate_count(), ENTRIES);
        let error = match route.try_prepare_missing_insert_with_reserve_fault(
            incoming_key,
            88_888,
            INSERTION,
            0,
        ) {
            Ok(_) => panic!("missing insertion reserve must fail"),
            Err(error) => error,
        };
        let (cause, route, key, value, insertion) = error.into_parts();
        assert!(matches!(cause, OtpHamtError::Storage(_)));
        assert_eq!((key, value, insertion), (incoming_key, 88_888, INSERTION));

        let prepared = match route.try_prepare_missing_insert(key, value, insertion) {
            Ok(prepared) => prepared,
            Err(_) => panic!("missing insertion retry must succeed"),
        };
        let inserted = prepared.commit();
        assert_eq!(source.len(), ENTRIES);
        assert_eq!(inserted.map.len(), ENTRIES + 1);
        assert!(inserted.inserted);
        assert!(inserted.previous.is_none());
        let inserted_route = inserted.map.prepare_query_route(route_hash).unwrap();
        assert_eq!(inserted_route.candidate_count(), ENTRIES + 1);
        assert_eq!(
            *inserted_route.candidate(INSERTION).unwrap().unwrap().key(),
            incoming_key
        );
        assert_eq!(
            *inserted_route
                .candidate(INSERTION + 1)
                .unwrap()
                .unwrap()
                .key(),
            (INSERTION as u64) * 2
        );
        assert_eq!(
            source
                .prepare_query_route(route_hash)
                .unwrap()
                .candidate_count(),
            ENTRIES
        );
    }

    #[test]
    fn proven_missing_insert_matches_generic_point_topology() {
        fn selected_insert(
            source: &OtpHamtMap<u64, u64>,
            route_hash: MapKeyHash64,
            key: u64,
            value: u64,
            insertion: usize,
        ) -> OtpHamtMap<u64, u64> {
            let route = source.prepare_query_route(route_hash).unwrap();
            let prepared = match route.try_prepare_missing_insert(key, value, insertion) {
                Ok(prepared) => prepared,
                Err(_) => panic!("proven missing insert must prepare"),
            };
            prepared.commit().map
        }

        let fixtures = [
            (OtpHamtMap::new(), 7, 10, 0),
            (sequential_rows(&[(7, 10)]), 7, 5, 0),
            (sequential_rows(&[(7, 10)]), 7, 15, 1),
            (sequential_rows(&[(7, 10), (7, 20), (7, 30)]), 7, 5, 0),
            (sequential_rows(&[(7, 10), (7, 20), (7, 30)]), 7, 25, 2),
            (sequential_rows(&[(7, 10), (7, 20), (7, 30)]), 7, 35, 3),
            (sequential_rows(&[(0x0001, 1), (0x0011, 17)]), 0x0021, 33, 0),
            (sequential_rows(&[(0x0001, 1)]), 0x1001, 4097, 0),
        ];
        for (source, route, key, insertion) in fixtures {
            let route_hash = hash(route);
            let selected = selected_insert(&source, route_hash, key, key + 100, insertion);
            let generic = insert_u64(&source, route_hash, key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
            assert_eq!(physical_trace(&selected), physical_trace(&generic));
            assert_eq!(
                *selected
                    .get(route_hash, &key, &U64Semantics, &mut ())
                    .unwrap()
                    .entry
                    .unwrap()
                    .value(),
                key + 100
            );
        }
    }

    #[test]
    fn selected_and_generic_collision_mutations_share_every_boundary_topology() {
        let route = hash(7);
        for width in [16, 256] {
            let source = test_collision_map(route, test_u64_collision_sequence(route, width));
            let selected = source
                .prepare_query_route(route)
                .unwrap()
                .try_prepare_missing_insert(width as u64, width as u64 + 100, width)
                .unwrap_or_else(|_| panic!("selected collision insertion must prepare"))
                .commit()
                .map;
            let generic = insert_u64(
                &source,
                route,
                width as u64,
                width as u64 + 100,
                InsertPolicy::Put,
            )
            .unwrap()
            .map;
            assert_eq!(physical_trace(&selected), physical_trace(&generic));
        }

        let removal_cases = [
            (test_u64_collision_sequence(route, 17), 9),
            (
                CollisionSequence {
                    len: 17,
                    root: test_collision_branch(
                        17,
                        1,
                        vec![
                            test_u64_collision_leaf(route, 0, 8),
                            test_u64_collision_leaf(route, 8, 9),
                        ],
                    ),
                },
                0,
            ),
            (test_u64_two_level_collision_sequence(route, &[8, 9]), 0),
            (test_u64_two_level_collision_sequence(route, &[9, 8]), 9 * 8),
            (test_u64_two_level_collision_sequence(route, &[8, 8]), 0),
        ];
        for (sequence, index) in removal_cases {
            let key = sequence.get(index).unwrap().key;
            let source = test_collision_map(route, sequence);
            let selected = source
                .prepare_query_route(route)
                .unwrap()
                .select(index)
                .unwrap()
                .try_prepare_remove()
                .unwrap_or_else(|_| panic!("selected collision removal must prepare"))
                .commit()
                .map;
            let generic = source
                .remove(route, &key, &U64Semantics, &mut ())
                .unwrap()
                .map;
            assert_eq!(physical_trace(&selected), physical_trace(&generic));
            assert_eq!(
                selected.iter().map(|entry| entry.key).collect::<Vec<_>>(),
                generic.iter().map(|entry| entry.key).collect::<Vec<_>>()
            );
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum PhysicalTrace {
        Empty,
        HeadBitmapStart(u16),
        HeadArray16Start,
        BitmapStart(u16),
        CollisionStart(u64, usize),
        CollisionSequenceLeafStart(usize),
        CollisionSequenceBranchStart(usize),
        Entry(u64, u64, u64),
        HeadEnd,
        BitmapEnd,
        CollisionEnd,
        CollisionSequenceEnd,
    }

    fn physical_trace(map: &OtpHamtMap<u64, u64>) -> Vec<PhysicalTrace> {
        map.physical_events()
            .map(|event| match event {
                OtpHamtPhysicalEvent::Empty => PhysicalTrace::Empty,
                OtpHamtPhysicalEvent::HeadBitmapStart { bitmap, .. } => {
                    PhysicalTrace::HeadBitmapStart(bitmap)
                }
                OtpHamtPhysicalEvent::HeadArray16Start { .. } => PhysicalTrace::HeadArray16Start,
                OtpHamtPhysicalEvent::BitmapStart { bitmap, .. } => {
                    PhysicalTrace::BitmapStart(bitmap)
                }
                OtpHamtPhysicalEvent::CollisionStart { hash, len, .. } => {
                    PhysicalTrace::CollisionStart(hash.get(), len)
                }
                OtpHamtPhysicalEvent::CollisionSequenceLeafStart { entry_count, .. } => {
                    PhysicalTrace::CollisionSequenceLeafStart(entry_count)
                }
                OtpHamtPhysicalEvent::CollisionSequenceBranchStart { child_count, .. } => {
                    PhysicalTrace::CollisionSequenceBranchStart(child_count)
                }
                OtpHamtPhysicalEvent::Entry(entry) => {
                    PhysicalTrace::Entry(entry.hash().get(), *entry.key(), *entry.value())
                }
                OtpHamtPhysicalEvent::HeadEnd => PhysicalTrace::HeadEnd,
                OtpHamtPhysicalEvent::BitmapEnd => PhysicalTrace::BitmapEnd,
                OtpHamtPhysicalEvent::CollisionEnd => PhysicalTrace::CollisionEnd,
                OtpHamtPhysicalEvent::CollisionSequenceEnd => PhysicalTrace::CollisionSequenceEnd,
            })
            .collect()
    }

    fn tracked_physical_trace(map: &OtpHamtMap<TrackedOwner, TrackedOwner>) -> Vec<PhysicalTrace> {
        map.physical_events()
            .map(|event| match event {
                OtpHamtPhysicalEvent::Empty => PhysicalTrace::Empty,
                OtpHamtPhysicalEvent::HeadBitmapStart { bitmap, .. } => {
                    PhysicalTrace::HeadBitmapStart(bitmap)
                }
                OtpHamtPhysicalEvent::HeadArray16Start { .. } => PhysicalTrace::HeadArray16Start,
                OtpHamtPhysicalEvent::BitmapStart { bitmap, .. } => {
                    PhysicalTrace::BitmapStart(bitmap)
                }
                OtpHamtPhysicalEvent::CollisionStart { hash, len, .. } => {
                    PhysicalTrace::CollisionStart(hash.get(), len)
                }
                OtpHamtPhysicalEvent::CollisionSequenceLeafStart { entry_count, .. } => {
                    PhysicalTrace::CollisionSequenceLeafStart(entry_count)
                }
                OtpHamtPhysicalEvent::CollisionSequenceBranchStart { child_count, .. } => {
                    PhysicalTrace::CollisionSequenceBranchStart(child_count)
                }
                OtpHamtPhysicalEvent::Entry(entry) => PhysicalTrace::Entry(
                    entry.hash().get(),
                    entry.key().identity,
                    entry.value().identity,
                ),
                OtpHamtPhysicalEvent::HeadEnd => PhysicalTrace::HeadEnd,
                OtpHamtPhysicalEvent::BitmapEnd => PhysicalTrace::BitmapEnd,
                OtpHamtPhysicalEvent::CollisionEnd => PhysicalTrace::CollisionEnd,
                OtpHamtPhysicalEvent::CollisionSequenceEnd => PhysicalTrace::CollisionSequenceEnd,
            })
            .collect()
    }

    #[test]
    fn kernel_layout_and_inline_iterator_capacity_are_exact() {
        assert_eq!(size_of::<Entry<u64, u64>>(), 24);
        assert_eq!(size_of::<Child<u64, u64>>(), 16);
        assert_eq!(size_of::<HeadNode<u64, u64>>(), 24);
        assert_eq!(size_of::<OtpHamtMap<u64, u64>>(), 16);
        assert_eq!(size_of::<BitmapNode<u64, u64>>(), 24);
        assert_eq!(size_of::<CollisionNode<u64, u64>>(), 24);
        assert_eq!(size_of::<OtpHamtPhysicalEvent<'static, u64, u64>>(), 48);
        assert_eq!(size_of::<OtpHamtPhysicalEvents<'static, u64, u64>>(), 2_448);
        assert_eq!(size_of::<PreparedLayer<u64, u64>>(), 40);
        assert_eq!(size_of::<PreparedPath<u64, u64>>(), 648);
        assert_eq!(size_of::<PreparedSplitLayer<u64, u64>>(), 32);
        assert_eq!(size_of::<PreparedSplit<u64, u64>>(), 520);
        assert_eq!(size_of::<PreparedLeaf<u64, u64>>(), 536);
        assert_eq!(size_of::<OtpHamtPointReport>(), 8);
        assert_eq!(align_of::<OtpHamtPointReport>(), 8);
        assert_eq!(size_of::<OtpHamtLookup<u64, u64>>(), 16);
        assert_eq!(align_of::<OtpHamtLookup<u64, u64>>(), 8);
        assert_eq!(size_of::<OtpHamtMutation<u64, u64>>(), 64);
        assert_eq!(align_of::<OtpHamtMutation<u64, u64>>(), 8);
        assert_eq!(size_of::<OtpHamtRemoval<u64, u64>>(), 32);
        assert_eq!(align_of::<OtpHamtRemoval<u64, u64>>(), 8);
        assert_eq!(size_of::<PreparedPointInsert<u64, u64>>(), 1_224);
        assert_eq!(size_of::<RemoveLayerPlan<'static, u64, u64>>(), 40);
        assert_eq!(size_of::<PointRemovePlan<'static, u64, u64>>(), 704);
        assert_eq!(size_of::<PreparedRemoveLeaf<u64, u64>>(), 32);
        assert_eq!(size_of::<PreparedRemoveLayer<u64, u64>>(), 40);
        assert_eq!(size_of::<PreparedRemovePath<u64, u64>>(), 648);
        assert_eq!(size_of::<PreparedPointRemove<u64, u64>>(), 704);
        assert_eq!(size_of::<BulkChildSources>(), 264);
        assert_eq!(size_of::<BulkPlanNode<u64, u64>>(), 296);
        assert_eq!(size_of::<PreparedBulkBuild<u64, u64>>(), 112);
        assert_eq!(ITER_STACK_CAPACITY, 17);
    }

    fn deepest_collision_map() -> OtpHamtMap<u64, u64> {
        fn singleton_node(child: Child<u64, u64>) -> Child<u64, u64> {
            Child::Node(Arc::new(BitmapNode {
                bitmap: 1,
                children: vec![child].into_boxed_slice(),
            }))
        }

        let first = Arc::new(Entry {
            hash: hash(0),
            key: 1,
            value: 101,
        });
        let second = Arc::new(Entry {
            hash: hash(0),
            key: 2,
            value: 102,
        });
        let mut child = Child::Collision(Arc::new(CollisionNode {
            hash: hash(0),
            entries: test_collision_sequence(vec![first, second]),
        }));
        for _ in 1..LEVELS {
            child = singleton_node(child);
        }
        OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1,
                children: vec![child].into_boxed_slice(),
            }))),
            len: 2,
        }
    }

    #[test]
    fn point_reports_pin_empty_head_collision_and_maximum_routes() {
        let empty = OtpHamtMap::<u64, u64>::new();
        let lookup = empty.get(hash(0), &1, &U64Semantics, &mut ()).unwrap();
        assert!(lookup.entry.is_none());
        assert_eq!(lookup.report.route_depth, 0);
        let removal = empty.remove(hash(0), &1, &U64Semantics, &mut ()).unwrap();
        assert!(removal.removed.is_none());
        assert_eq!(removal.report.route_depth, 0);
        let inserted = insert_u64(&empty, hash(1), 1, 101, InsertPolicy::Put).unwrap();
        assert_eq!(inserted.report.route_depth, 0);

        let head = inserted.map;
        let lookup = head.get(hash(1), &1, &U64Semantics, &mut ()).unwrap();
        assert!(lookup.entry.is_some());
        assert_eq!(lookup.report.route_depth, 1);
        let unchanged = insert_u64(&head, hash(1), 1, 101, InsertPolicy::Put).unwrap();
        assert_eq!(unchanged.report.route_depth, 1);
        assert!(Arc::ptr_eq(
            head.root.as_ref().unwrap(),
            unchanged.map.root.as_ref().unwrap()
        ));
        let removal = head.remove(hash(1), &1, &U64Semantics, &mut ()).unwrap();
        assert_eq!(removal.report.route_depth, 1);

        let deep = deepest_collision_map();
        for key in [1, 9] {
            let lookup = deep.get(hash(0), &key, &U64Semantics, &mut ()).unwrap();
            assert_eq!(lookup.entry.is_some(), key == 1);
            assert_eq!(lookup.report.route_depth, LEVELS);
        }
        let unchanged = insert_u64(&deep, hash(0), 2, 102, InsertPolicy::Put).unwrap();
        assert_eq!(unchanged.report.route_depth, LEVELS);
        assert!(Arc::ptr_eq(
            deep.root.as_ref().unwrap(),
            unchanged.map.root.as_ref().unwrap()
        ));
        let inserted = insert_u64(&deep, hash(0), 9, 109, InsertPolicy::Put).unwrap();
        assert!(inserted.inserted);
        assert_eq!(inserted.report.route_depth, LEVELS);
        let missing = deep.remove(hash(0), &9, &U64Semantics, &mut ()).unwrap();
        assert!(missing.removed.is_none());
        assert_eq!(missing.report.route_depth, LEVELS);
        let removed = deep.remove(hash(0), &2, &U64Semantics, &mut ()).unwrap();
        assert!(removed.removed.is_some());
        assert_eq!(removed.report.route_depth, LEVELS);
    }

    fn cursor_keys(mut cursor: OtpHamtCursor<u64, u64>) -> Vec<u64> {
        let mut keys = Vec::new();
        while let Some(entry) = cursor.current() {
            keys.push(*entry.key());
            cursor.advance().unwrap();
        }
        keys
    }

    fn resumed_cursor_keys(mut cursor: OtpHamtResumedCursor<u64, u64>) -> Vec<u64> {
        let mut keys = Vec::new();
        while let Some(entry) = cursor.current() {
            keys.push(*entry.key());
            cursor.advance().unwrap();
        }
        keys
    }

    fn representative_cursor_map(key_offset: u64) -> OtpHamtMap<u64, u64> {
        let mut map = OtpHamtMap::new();
        for route in 0..FANOUT as u64 {
            let key = key_offset + route;
            map = insert_u64(&map, hash(route), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let internal_key = key_offset + 100;
        map = insert_u64(
            &map,
            hash(0x10),
            internal_key,
            internal_key + 100,
            InsertPolicy::Put,
        )
        .unwrap()
        .map;
        let collision_key = key_offset + 200;
        insert_u64(
            &map,
            hash(7),
            collision_key,
            collision_key + 100,
            InsertPolicy::Put,
        )
        .unwrap()
        .map
    }

    #[test]
    fn owning_cursor_matches_the_sole_entry_dfs_in_both_directions() {
        let empty = OtpHamtMap::<u64, u64>::new();
        let mut empty_cursor = empty.cursor().unwrap();
        assert!(empty_cursor.current().is_none());
        assert_eq!(empty_cursor.stack_depth(), 0);
        assert_eq!(empty_cursor.heap_reserved_bytes(), 0);
        assert!(!empty_cursor.advance().unwrap());
        assert!(!empty_cursor.advance().unwrap());

        let mut maps = Vec::new();
        maps.push(
            insert_u64(&empty, hash(1), 1, 101, InsertPolicy::Put)
                .unwrap()
                .map,
        );
        let mut collision = OtpHamtMap::new();
        for key in [3, 1, 2] {
            collision = insert_u64(&collision, hash(7), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        maps.push(collision);
        let mut mixed = OtpHamtMap::new();
        for (route, key) in [
            (0, 100),
            (0, 101),
            (0x10, 102),
            (0x20, 103),
            (1, 104),
            (2, 105),
        ] {
            mixed = insert_u64(&mixed, hash(route), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        maps.push(mixed);
        let mut array = OtpHamtMap::new();
        for key in 0..FANOUT as u64 {
            array = insert_u64(&array, hash(key), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        assert!(array.head_is_array());
        maps.push(array);
        maps.push(deepest_collision_map());

        for map in maps {
            let forward = map.iter().map(|entry| *entry.key()).collect::<Vec<_>>();
            let reverse = map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>();
            assert_eq!(cursor_keys(map.cursor().unwrap()), forward);
            assert_eq!(cursor_keys(map.cursor_rev().unwrap()), reverse);
            assert_eq!(reverse, forward.into_iter().rev().collect::<Vec<_>>());
        }

        let deep = deepest_collision_map();
        let forward = deep.cursor().unwrap();
        assert_eq!(forward.stack_depth(), ITER_STACK_CAPACITY);
        assert_eq!(forward.current().map(Entry::key), Some(&1));
        let reverse = deep.cursor_rev().unwrap();
        assert_eq!(reverse.stack_depth(), ITER_STACK_CAPACITY);
        assert_eq!(reverse.current().map(Entry::key), Some(&2));
    }

    #[test]
    fn checkpoints_round_trip_every_physical_position_and_compatible_map() {
        let map = representative_cursor_map(1_000);
        let compatible = representative_cursor_map(10_000);
        assert!(map.head_is_array());
        assert!(compatible.head_is_array());

        for reverse in [false, true] {
            let expected = if reverse {
                map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>()
            } else {
                map.iter().map(|entry| *entry.key()).collect::<Vec<_>>()
            };
            let compatible_expected = if reverse {
                compatible
                    .iter_rev()
                    .map(|entry| *entry.key())
                    .collect::<Vec<_>>()
            } else {
                compatible
                    .iter()
                    .map(|entry| *entry.key())
                    .collect::<Vec<_>>()
            };
            let mut cursor = if reverse {
                map.cursor_rev().unwrap()
            } else {
                map.cursor().unwrap()
            };
            for position in 0..expected.len() {
                assert_eq!(cursor.current().map(Entry::key), Some(&expected[position]));
                let checkpoint = cursor.checkpoint().unwrap();
                let limbs = checkpoint.to_number_limbs();
                assert_eq!(
                    OtpHamtCursorCheckpoint::from_number_limbs(&limbs).unwrap(),
                    checkpoint
                );
                let resumed = map.cursor_from_checkpoint(checkpoint).unwrap();
                assert_eq!(resumed.checkpoint(), Some(checkpoint));
                assert_eq!(resumed_cursor_keys(resumed), expected[position..].to_vec());
                let compatible_resumed = compatible.cursor_from_checkpoint(checkpoint).unwrap();
                assert_eq!(
                    compatible_resumed.current().map(Entry::key),
                    Some(&compatible_expected[position])
                );
                cursor.advance().unwrap();
            }
            assert!(cursor.current().is_none());
            assert!(cursor.checkpoint().is_none());
            assert!(!cursor.advance().unwrap());
        }

        let empty = OtpHamtMap::<u64, u64>::new();
        assert!(empty.cursor().unwrap().checkpoint().is_none());
        assert!(empty.cursor_rev().unwrap().checkpoint().is_none());
    }

    #[test]
    fn checkpoint_codec_is_canonical_and_rejects_malformed_coordinates() {
        let singleton = insert_u64(&OtpHamtMap::new(), hash(0), 1, 101, InsertPolicy::Put)
            .unwrap()
            .map;
        let checkpoint = singleton.cursor().unwrap().checkpoint().unwrap();
        assert_eq!(
            checkpoint.to_number_limbs(),
            [0, 0, 1, 1, CURSOR_CHECKPOINT_VERSION | 4]
        );
        for len in [0, 1, 4, 6] {
            assert!(matches!(
                OtpHamtCursorCheckpoint::from_number_limbs(&[0; 6][..len]),
                Err(OtpHamtResumeError::InvalidCheckpoint(_))
            ));
        }

        let mut malformed = checkpoint;
        malformed.control ^= 1 << 32;
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        malformed = checkpoint;
        malformed.control |= 1 << 7;
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        malformed = checkpoint;
        malformed.control &= !CURSOR_CHECKPOINT_DEPTH_MASK;
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        malformed = checkpoint;
        malformed.control = (malformed.control & !CURSOR_CHECKPOINT_DEPTH_MASK)
            | ((LEVELS as u64 + 1) << CURSOR_CHECKPOINT_DEPTH_SHIFT);
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        malformed = checkpoint;
        malformed.packed_path = 1 << BITS_PER_LEVEL;
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        malformed = checkpoint;
        malformed.expected_len = 0;
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        malformed = checkpoint;
        malformed.visited = 0;
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        malformed = checkpoint;
        malformed.visited = 2;
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        malformed = checkpoint;
        malformed.collision_ordinal = 1;
        assert!(matches!(
            malformed.decode(),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));

        let mut absent = checkpoint;
        absent.packed_path = 15;
        assert!(matches!(
            singleton.cursor_from_checkpoint(absent),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
        let mut wrong_kind = checkpoint;
        wrong_kind.control |= CURSOR_CHECKPOINT_COLLISION_BIT;
        assert!(matches!(
            singleton.cursor_from_checkpoint(wrong_kind),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
    }

    #[test]
    fn reverse_checkpoints_use_ordinals_from_the_physical_end() {
        let mut collision = OtpHamtMap::new();
        for key in 1..=3 {
            collision = insert_u64(&collision, hash(7), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let expected = collision
            .iter_rev()
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        let mut cursor = collision.cursor_rev().unwrap();
        for (ordinal, key) in expected.into_iter().enumerate() {
            let checkpoint = cursor.checkpoint().unwrap();
            let decoded = checkpoint.decode().unwrap();
            assert_eq!(decoded.direction, IterDirection::Reverse);
            assert_eq!(decoded.kind, CursorCheckpointKind::Collision);
            assert_eq!(decoded.collision_ordinal, ordinal);
            assert_eq!(cursor.current().map(Entry::key), Some(&key));
            assert_eq!(
                collision
                    .cursor_from_checkpoint(checkpoint)
                    .unwrap()
                    .current()
                    .map(Entry::key),
                Some(&key)
            );
            cursor.advance().unwrap();
        }
    }

    #[test]
    fn deepest_collision_checkpoints_fill_the_fixed_physical_route() {
        let map = deepest_collision_map();
        for reverse in [false, true] {
            let expected = if reverse { vec![2, 1] } else { vec![1, 2] };
            let mut cursor = if reverse {
                map.cursor_rev().unwrap()
            } else {
                map.cursor().unwrap()
            };
            for position in 0..expected.len() {
                assert_eq!(cursor.stack_depth(), ITER_STACK_CAPACITY);
                let checkpoint = cursor.checkpoint().unwrap();
                let decoded = checkpoint.decode().unwrap();
                assert_eq!(decoded.route_depth, LEVELS);
                assert_eq!(decoded.packed_path, 0);
                assert_eq!(decoded.kind, CursorCheckpointKind::Collision);
                assert_eq!(decoded.collision_ordinal, position);
                let resumed = map.cursor_from_checkpoint(checkpoint).unwrap();
                assert_eq!(resumed.stack_depth(), ITER_STACK_CAPACITY);
                assert_eq!(resumed.heap_reserved_bytes(), 0);
                assert_eq!(resumed_cursor_keys(resumed), expected[position..].to_vec());
                cursor.advance().unwrap();
            }
            assert!(cursor.checkpoint().is_none());
        }

        let full_physical_path = {
            let first = Arc::new(Entry {
                hash: hash(u64::MAX),
                key: 11,
                value: 111,
            });
            let second = Arc::new(Entry {
                hash: hash(u64::MAX),
                key: 12,
                value: 112,
            });
            let mut child = Child::Collision(Arc::new(CollisionNode {
                hash: hash(u64::MAX),
                entries: test_collision_sequence(vec![first, second]),
            }));
            let mut next_key = 100_u64;
            for depth in (1..LEVELS).rev() {
                let prefix = (1_u64 << (depth * BITS_PER_LEVEL as usize)) - 1;
                let mut children = Vec::with_capacity(FANOUT);
                for ordinal in 0..FANOUT - 1 {
                    let route = prefix | ((ordinal as u64) << (depth * BITS_PER_LEVEL as usize));
                    children.push(Child::Entry(Arc::new(Entry {
                        hash: hash(route),
                        key: next_key,
                        value: next_key + 1_000,
                    })));
                    next_key += 1;
                }
                children.push(child);
                child = Child::Node(Arc::new(BitmapNode {
                    bitmap: u16::MAX,
                    children: children.into_boxed_slice(),
                }));
            }
            let mut head = Vec::with_capacity(FANOUT);
            for ordinal in 0..FANOUT - 1 {
                head.push(Child::Entry(Arc::new(Entry {
                    hash: hash(ordinal as u64),
                    key: next_key,
                    value: next_key + 1_000,
                })));
                next_key += 1;
            }
            head.push(child);
            OtpHamtMap {
                root: Some(Arc::new(HeadNode::Array16(head.into_boxed_slice()))),
                len: (FANOUT - 1) * LEVELS + 2,
            }
        };
        let mut cursor = full_physical_path.cursor().unwrap();
        for _ in 0..(FANOUT - 1) * LEVELS {
            cursor.advance().unwrap();
        }
        assert_eq!(cursor.current().map(Entry::key), Some(&11));
        let checkpoint = cursor.checkpoint().unwrap();
        let decoded = checkpoint.decode().unwrap();
        assert_eq!(decoded.route_depth, LEVELS);
        assert_eq!(decoded.packed_path, u64::MAX);
        assert_eq!(
            full_physical_path
                .cursor_from_checkpoint(checkpoint)
                .unwrap()
                .current()
                .map(Entry::key),
            Some(&11)
        );
    }

    #[test]
    fn owning_cursor_keeps_its_exact_version_and_current_entry_alive() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut map = OtpHamtMap::new();
        for identity in 1..=3 {
            map = map
                .insert(
                    hash(7),
                    tracked(identity, identity, &drops),
                    tracked(identity + 100, identity + 100, &drops),
                    InsertPolicy::Put,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                )
                .unwrap()
                .map;
        }
        let root = map.root.as_ref().unwrap().clone();
        let root_before = Arc::strong_count(&root);
        let query = tracked(20, 1, &Arc::new(AtomicUsize::new(0)));
        let first = map
            .get(hash(7), &query, &TrackedSemantics, &mut ())
            .unwrap()
            .entry
            .unwrap();
        let entry_before = Arc::strong_count(&first);
        let mut cursor = map.cursor().unwrap();
        assert_eq!(Arc::strong_count(&root), root_before + 1);
        assert_eq!(Arc::strong_count(&first), entry_before + 1);
        let checkpoint = cursor.checkpoint().unwrap();
        let checkpoint_copy = checkpoint;
        let checkpoint_limbs = checkpoint.to_number_limbs();
        assert_eq!(Arc::strong_count(&root), root_before + 1);
        assert_eq!(Arc::strong_count(&first), entry_before + 1);
        let resumed = map.cursor_from_checkpoint(checkpoint_copy).unwrap();
        assert_eq!(
            resumed.current().map(|entry| entry.key().identity),
            cursor.current().map(|entry| entry.key().identity)
        );
        assert_eq!(Arc::strong_count(&root), root_before + 2);
        assert_eq!(Arc::strong_count(&first), entry_before + 2);
        drop((resumed, checkpoint_limbs));
        assert_eq!(Arc::strong_count(&root), root_before + 1);
        assert_eq!(Arc::strong_count(&first), entry_before + 1);

        let removal = map
            .remove(hash(7), &query, &TrackedSemantics, &mut ())
            .unwrap();
        assert_eq!(cursor.current().unwrap().key().identity, 1);
        drop((removal, map));
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(Arc::strong_count(&root), 2);
        assert_eq!(Arc::strong_count(&first), 3);

        assert!(cursor.advance().unwrap());
        assert_eq!(cursor.current().unwrap().key().identity, 2);
        assert_eq!(Arc::strong_count(&first), 2);
        assert!(cursor.advance().unwrap());
        assert_eq!(cursor.current().unwrap().key().identity, 3);
        assert_eq!(Arc::strong_count(&root), 2);
        assert!(!cursor.advance().unwrap());
        assert!(cursor.current().is_none());
        assert_eq!(cursor.stack_depth(), 0);
        assert_eq!(Arc::strong_count(&root), 1);
        drop((cursor, root, first, query));
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
    }

    #[test]
    fn owning_cursor_drop_and_cross_thread_move_release_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        let map = OtpHamtMap::new()
            .insert(
                hash(1),
                tracked(1, 1, &drops),
                tracked(101, 101, &drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
        let cursor = map.cursor().unwrap();
        drop(map);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
        drop(cursor);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 2);

        let map = insert_u64(&OtpHamtMap::new(), hash(1), 1, 101, InsertPolicy::Put)
            .unwrap()
            .map;
        let cursor = map.cursor().unwrap();
        drop(map);
        let key = std::thread::spawn(move || *cursor.current().unwrap().key())
            .join()
            .unwrap();
        assert_eq!(key, 1);
    }

    #[test]
    fn owning_cursor_weakly_proves_replaced_value_and_old_version_retention() {
        struct ArcIdentity;
        impl ValueIdentity<Arc<()>> for ArcIdentity {
            fn identical(&self, left: &Arc<()>, right: &Arc<()>) -> bool {
                Arc::ptr_eq(left, right)
            }
        }

        let old_value = Arc::new(());
        let old_weak = Arc::downgrade(&old_value);
        let map = OtpHamtMap::new()
            .insert(
                hash(1),
                1,
                old_value,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &ArcIdentity,
            )
            .unwrap()
            .map;
        let mut cursor = map.cursor().unwrap();
        let new_value = Arc::new(());
        let new_weak = Arc::downgrade(&new_value);
        let replacement = map
            .insert(
                hash(1),
                1,
                new_value,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &ArcIdentity,
            )
            .unwrap();
        drop((replacement, map));
        assert!(new_weak.upgrade().is_none());
        assert!(old_weak.upgrade().is_some());
        assert_eq!(cursor.current().map(Entry::key), Some(&1));
        assert!(!cursor.advance().unwrap());
        assert!(cursor.current().is_none());
        assert!(old_weak.upgrade().is_none());
    }

    #[test]
    fn owning_cursor_rejects_every_malformed_private_topology() {
        fn singleton_node(child: Child<u64, u64>) -> Child<u64, u64> {
            Child::Node(Arc::new(BitmapNode {
                bitmap: 1,
                children: vec![child].into_boxed_slice(),
            }))
        }

        let entry = || {
            Arc::new(Entry {
                hash: hash(0),
                key: 1,
                value: 101,
            })
        };
        let invalid_root_len = OtpHamtMap::<u64, u64> { root: None, len: 1 };
        assert!(matches!(
            invalid_root_len.cursor(),
            Err(OtpHamtError::Invariant("cursor root and length disagree"))
        ));

        let invalid_bitmap = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 3,
                children: vec![Child::Entry(entry())].into_boxed_slice(),
            }))),
            len: 1,
        };
        assert!(matches!(
            invalid_bitmap.cursor(),
            Err(OtpHamtError::Invariant("invalid cursor head bitmap"))
        ));

        let invalid_array = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Array16(
                vec![Child::Entry(entry())].into_boxed_slice(),
            ))),
            len: 1,
        };
        assert!(matches!(
            invalid_array.cursor_rev(),
            Err(OtpHamtError::Invariant(
                "cursor array head is not exactly sixteen children"
            ))
        ));

        let invalid_collision = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1,
                children: vec![Child::Collision(Arc::new(CollisionNode {
                    hash: hash(0),
                    entries: CollisionSequence {
                        len: 1,
                        root: Arc::new(CollisionSequenceNode::Leaf {
                            entries: vec![entry()].into_boxed_slice(),
                        }),
                    },
                }))]
                .into_boxed_slice(),
            }))),
            len: 1,
        };
        assert!(matches!(
            invalid_collision.cursor(),
            Err(OtpHamtError::Invariant(
                "collision sequence root length is invalid"
            ))
        ));

        let mismatched_collision = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1,
                children: vec![Child::Collision(Arc::new(CollisionNode {
                    hash: hash(7),
                    entries: test_collision_sequence(vec![entry(), entry()]),
                }))]
                .into_boxed_slice(),
            }))),
            len: 2,
        };
        assert!(matches!(
            mismatched_collision.cursor_rev(),
            Err(OtpHamtError::Invariant("invalid cursor collision node"))
        ));

        let invalid_internal = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1,
                children: vec![Child::Node(Arc::new(BitmapNode {
                    bitmap: 3,
                    children: vec![Child::Entry(entry())].into_boxed_slice(),
                }))]
                .into_boxed_slice(),
            }))),
            len: 1,
        };
        assert!(matches!(
            invalid_internal.cursor(),
            Err(OtpHamtError::Invariant("invalid cursor internal bitmap"))
        ));

        let wrong_count = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1,
                children: vec![Child::Entry(entry())].into_boxed_slice(),
            }))),
            len: 2,
        };
        let mut cursor = wrong_count.cursor().unwrap();
        assert!(matches!(
            cursor.advance(),
            Err(OtpHamtError::Invariant(
                "cursor entry count disagrees with map length"
            ))
        ));

        let mut two = OtpHamtMap::new();
        for key in 1..=2 {
            two = insert_u64(&two, hash(key), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let mut overflow = two.cursor().unwrap();
        overflow.core.visited = usize::MAX;
        assert!(matches!(
            overflow.advance(),
            Err(OtpHamtError::Invariant("cursor entry count overflow"))
        ));

        let mut child = Child::Entry(entry());
        for _ in 0..LEVELS {
            child = singleton_node(child);
        }
        for reverse in [false, true] {
            let too_deep = OtpHamtMap {
                root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                    bitmap: 1,
                    children: vec![child.clone()].into_boxed_slice(),
                }))),
                len: 1,
            };
            let result = if reverse {
                too_deep.cursor_rev()
            } else {
                too_deep.cursor()
            };
            assert!(matches!(
                result,
                Err(OtpHamtError::Invariant(
                    "cursor bitmap exceeds the 64-bit route"
                ))
            ));
        }
        assert_eq!(deepest_collision_map().cursor().unwrap().stack_depth(), 17);
    }

    #[test]
    fn collision_sequence_validator_rejects_every_b_plus_invariant() {
        let route = hash(7);
        let leaves = |count: usize, occupancy: usize| {
            (0..count)
                .map(|index| test_u64_collision_leaf(route, (index * occupancy) as u64, occupancy))
                .collect::<Vec<_>>()
        };
        let branch_level = |count: usize, occupancy: usize| {
            (0..count)
                .map(|index| {
                    test_collision_branch(
                        8 * occupancy,
                        1,
                        (0..occupancy)
                            .map(|leaf| {
                                test_u64_collision_leaf(route, (index * 1_000 + leaf * 8) as u64, 8)
                            })
                            .collect(),
                    )
                })
                .collect::<Vec<_>>()
        };

        let malformed = vec![
            (
                CollisionSequence {
                    len: 17,
                    root: test_u64_collision_leaf(route, 0, 16),
                },
                "collision sequence root length is invalid",
            ),
            (
                CollisionSequence {
                    len: 8,
                    root: test_collision_branch(8, 1, leaves(1, 8)),
                },
                "collision sequence node occupancy is invalid",
            ),
            (
                CollisionSequence {
                    len: 17,
                    root: test_u64_collision_leaf(route, 0, 17),
                },
                "collision sequence node occupancy is invalid",
            ),
            (
                CollisionSequence {
                    len: 14,
                    root: test_collision_branch(14, 1, leaves(2, 7)),
                },
                "collision sequence node occupancy is invalid",
            ),
            (
                CollisionSequence {
                    len: 34,
                    root: test_collision_branch(34, 1, leaves(2, 17)),
                },
                "collision sequence node occupancy is invalid",
            ),
            (
                CollisionSequence {
                    len: 2 * 7 * 8,
                    root: test_collision_branch(2 * 7 * 8, 2, branch_level(2, 7)),
                },
                "collision sequence node occupancy is invalid",
            ),
            (
                CollisionSequence {
                    len: 2 * 17 * 8,
                    root: test_collision_branch(2 * 17 * 8, 2, branch_level(2, 17)),
                },
                "collision sequence node occupancy is invalid",
            ),
            (
                CollisionSequence {
                    len: 17,
                    root: test_collision_branch(17, 1, leaves(2, 8)),
                },
                "collision sequence branch child lengths disagree",
            ),
            (
                CollisionSequence {
                    len: 16,
                    root: test_collision_branch(16, 2, leaves(2, 8)),
                },
                "collision sequence branch leaf depths disagree",
            ),
            (
                CollisionSequence {
                    len: 16,
                    root: test_collision_branch(16, 0, leaves(2, 8)),
                },
                "collision sequence branch height is invalid",
            ),
            (
                CollisionSequence {
                    len: 16,
                    root: test_collision_branch(
                        16,
                        COLLISION_SEQUENCE_STACK_CAPACITY,
                        leaves(2, 8),
                    ),
                },
                "collision sequence branch height is invalid",
            ),
            (
                CollisionSequence {
                    len: usize::MAX,
                    root: test_collision_branch(
                        usize::MAX,
                        2,
                        vec![
                            test_collision_branch(usize::MAX, 1, leaves(8, 8)),
                            test_collision_branch(64, 1, leaves(8, 8)),
                        ],
                    ),
                },
                "collision sequence branch length overflow",
            ),
            (
                CollisionSequence {
                    len: 2,
                    root: test_u64_collision_leaf(hash(8), 0, 2),
                },
                "collision sequence entry hash differs from its node",
            ),
        ];

        for (case, (sequence, message)) in malformed.into_iter().enumerate() {
            assert_eq!(
                validate_collision_sequence(&sequence, route),
                Err(message),
                "malformed collision sequence case {case}"
            );
            for reverse in [false, true] {
                let map = test_collision_map(
                    route,
                    CollisionSequence {
                        len: sequence.len,
                        root: Arc::clone(&sequence.root),
                    },
                );
                let result = if reverse {
                    map.cursor_rev()
                } else {
                    map.cursor()
                };
                assert!(matches!(result, Err(OtpHamtError::Invariant(_))));
            }
        }

        let valid = test_collision_map(
            route,
            test_collision_sequence(
                (0..14)
                    .map(|key| {
                        Arc::new(Entry {
                            hash: route,
                            key,
                            value: key + 100,
                        })
                    })
                    .collect(),
            ),
        );
        let forward = valid.cursor().unwrap().checkpoint().unwrap();
        let reverse = valid.cursor_rev().unwrap().checkpoint().unwrap();
        let invalid_path = test_collision_map(
            route,
            CollisionSequence {
                len: 14,
                root: test_collision_branch(14, 1, leaves(2, 7)),
            },
        );
        for checkpoint in [forward, reverse] {
            assert!(matches!(
                invalid_path.entry_from_checkpoint(checkpoint),
                Err(OtpHamtResumeError::Invariant(
                    "checkpoint collision path is structurally invalid"
                ))
            ));
        }
    }

    #[test]
    fn collision_sequence_bulk_boundaries_preserve_occupancy_and_order() {
        let route = hash(7);
        for len in [2, 8, 9, 16, 17, 24, 31, 32, 33, 128, 129, 256, 257] {
            let sequence = test_u64_collision_sequence(route, len);
            assert_eq!(validate_collision_sequence(&sequence, route), Ok(()));
            assert_eq!(sequence.len, len);
            assert_eq!(
                sequence.iter().map(|entry| entry.key).collect::<Vec<_>>(),
                (0..len as u64).collect::<Vec<_>>()
            );
            assert_eq!(
                CollisionSequenceIter::new(&sequence, IterDirection::Reverse, 0)
                    .unwrap()
                    .map(|entry| entry.key)
                    .collect::<Vec<_>>(),
                (0..len as u64).rev().collect::<Vec<_>>()
            );
        }

        let split = test_u64_collision_sequence(route, 17);
        let CollisionSequenceNode::Branch { children, .. } = split.root.as_ref() else {
            panic!("seventeen entries must split the root leaf");
        };
        assert_eq!(
            children
                .iter()
                .map(|child| child.occupancy())
                .collect::<Vec<_>>(),
            vec![9, 8]
        );
        let deep = test_u64_collision_sequence(route, 257);
        assert_eq!(deep.root.height(), 2);
        let CollisionSequenceNode::Branch { children, .. } = deep.root.as_ref() else {
            panic!("two hundred fifty-seven entries must have a branch root");
        };
        assert_eq!(children.len(), 2);
        assert!(
            children
                .iter()
                .all(|child| (8..=9).contains(&child.occupancy()))
        );
    }

    #[test]
    fn collision_sequence_mutation_faults_preserve_source_and_incoming_authority() {
        fn fault_insert(
            source: &CollisionSequence<u64, u64>,
            index: usize,
            incoming: &Arc<Entry<u64, u64>>,
        ) -> CollisionSequence<u64, u64> {
            let source_root = Arc::clone(&source.root);
            for reserve_ordinal in 0..128 {
                let mut control = InsertPrepareControl::fail_reserve(reserve_ordinal);
                let result: Result<_, OtpHamtError<Infallible>> =
                    source.insert(index, incoming, &mut control);
                match result {
                    Ok(sequence) => {
                        assert!(reserve_ordinal > 0);
                        assert!(Arc::ptr_eq(&source.root, &source_root));
                        assert_eq!(Arc::strong_count(incoming), 2);
                        return sequence;
                    }
                    Err(OtpHamtError::Storage(_)) => {
                        assert!(Arc::ptr_eq(&source.root, &source_root));
                        assert_eq!(Arc::strong_count(incoming), 1);
                    }
                    Err(error) => panic!("unexpected insert fault: {error:?}"),
                }
            }
            panic!("collision insertion never passed its final reserve seam");
        }

        fn fault_remove(
            source: &CollisionSequence<u64, u64>,
            index: usize,
        ) -> CollisionSequence<u64, u64> {
            let source_root = Arc::clone(&source.root);
            let removed = Arc::clone(source.get(index).unwrap());
            for reserve_ordinal in 0..128 {
                let mut control = RemovePrepareControl::fail_reserve(reserve_ordinal);
                let result: Result<_, OtpHamtError<Infallible>> =
                    source.remove(index, &mut control);
                match result {
                    Ok(sequence) => {
                        assert!(reserve_ordinal > 0);
                        assert!(Arc::ptr_eq(&source.root, &source_root));
                        assert!(Arc::ptr_eq(source.get(index).unwrap(), &removed));
                        return sequence;
                    }
                    Err(OtpHamtError::Storage(_)) => {
                        assert!(Arc::ptr_eq(&source.root, &source_root));
                        assert!(Arc::ptr_eq(source.get(index).unwrap(), &removed));
                    }
                    Err(error) => panic!("unexpected remove fault: {error:?}"),
                }
            }
            panic!("collision removal never passed its final reserve seam");
        }

        let route = hash(7);
        for width in [16, 256] {
            let source = test_u64_collision_sequence(route, width);
            let incoming = Arc::new(Entry {
                hash: route,
                key: width as u64,
                value: width as u64 + 100,
            });
            let inserted = fault_insert(&source, width, &incoming);
            assert_eq!(inserted.len, width + 1);
            assert_eq!(inserted.get(width).unwrap().key, width as u64);
            assert_eq!(validate_collision_sequence(&inserted, route), Ok(()));
        }

        let leaf_borrow_left = test_u64_collision_sequence(route, 17);
        let leaf_borrow_left = fault_remove(&leaf_borrow_left, 9);
        assert_eq!(
            validate_collision_sequence(&leaf_borrow_left, route),
            Ok(())
        );
        let CollisionSequenceNode::Branch { children, .. } = leaf_borrow_left.root.as_ref() else {
            panic!("leaf borrow must retain the branch root");
        };
        assert_eq!(
            children
                .iter()
                .map(|child| child.occupancy())
                .collect::<Vec<_>>(),
            vec![8, 8]
        );

        let leaf_borrow_right = CollisionSequence {
            len: 17,
            root: test_collision_branch(
                17,
                1,
                vec![
                    test_u64_collision_leaf(route, 0, 8),
                    test_u64_collision_leaf(route, 8, 9),
                ],
            ),
        };
        let leaf_borrow_right = fault_remove(&leaf_borrow_right, 0);
        assert_eq!(
            validate_collision_sequence(&leaf_borrow_right, route),
            Ok(())
        );
        let CollisionSequenceNode::Branch { children, .. } = leaf_borrow_right.root.as_ref() else {
            panic!("leaf borrow must retain the branch root");
        };
        assert_eq!(
            children
                .iter()
                .map(|child| child.occupancy())
                .collect::<Vec<_>>(),
            vec![8, 8]
        );

        let borrow_right = test_u64_two_level_collision_sequence(route, &[8, 9]);
        let borrow_right = fault_remove(&borrow_right, 0);
        assert_eq!(validate_collision_sequence(&borrow_right, route), Ok(()));
        let CollisionSequenceNode::Branch { children, .. } = borrow_right.root.as_ref() else {
            panic!("branch borrow must retain the two-level root");
        };
        assert_eq!(
            children
                .iter()
                .map(|child| child.occupancy())
                .collect::<Vec<_>>(),
            vec![8, 8]
        );

        let borrow_left = test_u64_two_level_collision_sequence(route, &[9, 8]);
        let borrow_left = fault_remove(&borrow_left, 9 * 8);
        assert_eq!(validate_collision_sequence(&borrow_left, route), Ok(()));
        let CollisionSequenceNode::Branch { children, .. } = borrow_left.root.as_ref() else {
            panic!("branch borrow must retain the two-level root");
        };
        assert_eq!(
            children
                .iter()
                .map(|child| child.occupancy())
                .collect::<Vec<_>>(),
            vec![8, 8]
        );

        let merge = test_u64_two_level_collision_sequence(route, &[8, 8]);
        let merged = fault_remove(&merge, 0);
        assert_eq!(validate_collision_sequence(&merged, route), Ok(()));
        assert_eq!(merged.root.height(), 1);
        assert_eq!(merged.root.occupancy(), 15);
    }

    #[test]
    fn resumed_cursor_separates_checkpoint_errors_from_private_invariants() {
        let mut valid_collision = OtpHamtMap::new();
        for key in 1..=2 {
            valid_collision =
                insert_u64(&valid_collision, hash(7), key, key + 100, InsertPolicy::Put)
                    .unwrap()
                    .map;
        }
        let first_checkpoint = valid_collision.cursor().unwrap().checkpoint().unwrap();
        let mut second_cursor = valid_collision.cursor().unwrap();
        second_cursor.advance().unwrap();
        let second_checkpoint = second_cursor.checkpoint().unwrap();

        let valid_first = Arc::new(Entry {
            hash: hash(7),
            key: 1,
            value: 101,
        });
        let invalid_second = Arc::new(Entry {
            hash: hash(8),
            key: 2,
            value: 102,
        });
        let late_corruption = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1 << 7,
                children: vec![Child::Collision(Arc::new(CollisionNode {
                    hash: hash(7),
                    entries: test_collision_sequence(vec![valid_first, invalid_second]),
                }))]
                .into_boxed_slice(),
            }))),
            len: 2,
        };
        let mut resumed = late_corruption
            .cursor_from_checkpoint(first_checkpoint)
            .unwrap();
        assert_eq!(resumed.current().map(Entry::key), Some(&1));
        assert!(matches!(
            resumed.advance(),
            Err(OtpHamtResumeError::Invariant(
                "invalid cursor collision node"
            ))
        ));
        assert!(matches!(
            late_corruption.cursor_from_checkpoint(second_checkpoint),
            Err(OtpHamtResumeError::Invariant(
                "invalid cursor collision node"
            ))
        ));

        let mut absent_collision_entry = first_checkpoint;
        absent_collision_entry.collision_ordinal = 2;
        assert!(matches!(
            valid_collision.cursor_from_checkpoint(absent_collision_entry),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));

        let singleton = insert_u64(&OtpHamtMap::new(), hash(0), 1, 101, InsertPolicy::Put)
            .unwrap()
            .map;
        let singleton_checkpoint = singleton.cursor().unwrap().checkpoint().unwrap();
        let malformed_root = OtpHamtMap::<u64, u64> { root: None, len: 2 };
        assert!(matches!(
            malformed_root.cursor_from_checkpoint(singleton_checkpoint),
            Err(OtpHamtResumeError::Invariant(
                "cursor root and length disagree"
            ))
        ));
        let malformed_bitmap = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 3,
                children: vec![Child::Entry(Arc::new(Entry {
                    hash: hash(0),
                    key: 1,
                    value: 101,
                }))]
                .into_boxed_slice(),
            }))),
            len: 1,
        };
        assert!(matches!(
            malformed_bitmap.cursor_from_checkpoint(singleton_checkpoint),
            Err(OtpHamtResumeError::Invariant("invalid cursor head bitmap"))
        ));

        let mut two_slots = OtpHamtMap::new();
        for key in 0..2 {
            two_slots = insert_u64(&two_slots, hash(key), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let mut second_slot = two_slots.cursor().unwrap();
        second_slot.advance().unwrap();
        let second_slot_checkpoint = second_slot.checkpoint().unwrap();
        assert!(matches!(
            valid_collision.cursor_from_checkpoint(second_slot_checkpoint),
            Err(OtpHamtResumeError::InvalidCheckpoint(_))
        ));
    }

    #[test]
    fn forged_resume_visit_counts_fail_as_invalid_checkpoints() {
        let mut map = OtpHamtMap::new();
        for key in 0..2 {
            map = insert_u64(&map, hash(key), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }

        let mut first = map.cursor().unwrap();
        let mut ahead = first.checkpoint().unwrap();
        ahead.visited = 2;
        let mut resumed_ahead = map.cursor_from_checkpoint(ahead).unwrap();
        assert!(matches!(
            resumed_ahead.advance(),
            Err(OtpHamtResumeError::InvalidCheckpoint(
                "cursor found more entries than map length"
            ))
        ));

        first.advance().unwrap();
        let mut behind = first.checkpoint().unwrap();
        behind.visited = 1;
        let mut resumed_behind = map.cursor_from_checkpoint(behind).unwrap();
        assert!(matches!(
            resumed_behind.advance(),
            Err(OtpHamtResumeError::InvalidCheckpoint(
                "cursor entry count disagrees with map length"
            ))
        ));
    }

    #[test]
    fn owning_cursor_has_fixed_storage_and_no_allocation_vocabulary() {
        assert_eq!(size_of::<OwningCursorContainer<u64, u64>>(), 16);
        assert_eq!(align_of::<OwningCursorContainer<u64, u64>>(), 8);
        assert_eq!(
            size_of::<CursorFrame<OwningCursorContainer<u64, u64>>>(),
            32
        );
        assert_eq!(
            align_of::<CursorFrame<OwningCursorContainer<u64, u64>>>(),
            8
        );
        assert_eq!(
            size_of::<
                CursorAccessStep<
                    OwningCursorContainer<u64, u64>,
                    OwningCollisionCursor<u64, u64>,
                    Arc<Entry<u64, u64>>,
                >,
            >(),
            376
        );
        assert_eq!(
            align_of::<
                CursorAccessStep<
                    OwningCursorContainer<u64, u64>,
                    OwningCollisionCursor<u64, u64>,
                    Arc<Entry<u64, u64>>,
                >,
            >(),
            8
        );
        assert!(core::mem::needs_drop::<
            CursorFrame<OwningCursorContainer<u64, u64>>,
        >());
        assert!(core::mem::needs_drop::<OtpHamtCursor<u64, u64>>());
        assert_eq!(size_of::<OtpHamtCursor<u64, u64>>(), 968);
        assert_eq!(align_of::<OtpHamtCursor<u64, u64>>(), 8);
        assert_eq!(size_of::<OtpHamtResumedCursor<u64, u64>>(), 968);
        assert_eq!(align_of::<OtpHamtResumedCursor<u64, u64>>(), 8);
        assert_eq!(size_of::<OtpHamtIter<'static, u64, u64>>(), 976);
        assert_eq!(align_of::<OtpHamtIter<'static, u64, u64>>(), 8);
        assert_eq!(size_of::<OtpHamtCursorCheckpoint>(), 40);
        assert_eq!(align_of::<OtpHamtCursorCheckpoint>(), 8);
        assert!(!core::mem::needs_drop::<OtpHamtCursorCheckpoint>());
        assert_eq!(size_of::<OtpHamtResumeError>(), 24);
        assert_eq!(align_of::<OtpHamtResumeError>(), 8);
        assert!(core::mem::needs_drop::<OtpHamtResumedCursor<u64, u64>>());

        let source = include_str!("otp_hamt.rs");
        let start = source.find("const CURSOR_CHECKPOINT_VERSION").unwrap();
        let end = source
            .find("/// Allocation-free physical traversal event.")
            .unwrap();
        let cursor_source = &source[start..end];
        for forbidden in [
            "Vec<",
            "SmallVec",
            "Box<",
            "Arc::new",
            "reserve(",
            "snapshot",
            "cache",
            "KeySemantics",
            "ValueIdentity",
            ".strict_eq(",
            ".compare(",
        ] {
            assert!(
                !cursor_source.contains(forbidden),
                "owning cursor contains forbidden allocation vocabulary: {forbidden}"
            );
        }
    }

    #[test]
    fn consuming_visitor_reports_inline_and_spilled_frontiers_exactly() {
        assert_eq!(size_of::<OtpHamtConsumingItem<u64, u64>>(), 16);
        assert_eq!(align_of::<OtpHamtConsumingItem<u64, u64>>(), 8);
        assert_eq!(size_of::<OtpHamtConsumingVisitor<u64, u64>>(), 528);
        assert_eq!(align_of::<OtpHamtConsumingVisitor<u64, u64>>(), 8);

        let mut empty = OtpHamtConsumingVisitor::<u64, u64>::new(OtpHamtMap::new());
        let empty_report = empty.drain(|_, _, _| unreachable!());
        assert_eq!(empty_report.visitor_inline_bytes, 528);
        assert_eq!(empty_report.inline_frontier_capacity, 32);
        assert_eq!(empty_report.frontier_peak, 0);
        assert_eq!(empty_report.spill_capacity, 0);
        assert_eq!(empty_report.spill_known_payload_bytes, 0);
        assert_eq!(empty_report.allocator_header_bytes, None);
        assert_eq!(empty_report.rss_bytes, None);

        let mut collision = OtpHamtMap::new();
        for key in 0..65_u64 {
            collision = insert_u64(&collision, hash(7), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let mut visited = Vec::new();
        let mut visitor = OtpHamtConsumingVisitor::new(collision);
        let report = visitor.drain(|key, value, _| visited.push((key, value)));
        visited.sort_unstable();
        assert_eq!(
            visited,
            (0..65).map(|key| (key, key + 100)).collect::<Vec<_>>()
        );
        assert_eq!(report.visitor_inline_bytes, 528);
        assert_eq!(report.inline_frontier_capacity, 32);
        assert_eq!(report.frontier_peak, COLLISION_SEQUENCE_FANOUT);
        assert_eq!(report.spill_capacity, 0);
        assert_eq!(report.spill_known_payload_bytes, 0);
        assert_eq!(report.allocator_header_bytes, None);
        assert_eq!(report.rss_bytes, None);
    }

    #[test]
    fn consuming_visitor_drains_shared_collision_sequence_versions_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut source = OtpHamtMap::new();
        for key in 0..257_u64 {
            source = source
                .insert(
                    hash(7),
                    tracked(key, key, &drops),
                    tracked(1_000 + key, 1_000 + key, &drops),
                    InsertPolicy::Put,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                )
                .unwrap()
                .map;
        }
        let mutation = source
            .insert(
                hash(7),
                tracked(10_128, 128, &drops),
                tracked(20_128, 20_128, &drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap();
        let OtpHamtMutation {
            map: changed,
            previous,
            inserted,
            report: _,
            unused,
        } = mutation;
        assert!(!inserted);
        assert!(unused.is_none());
        drop(previous);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);

        let source_sequence_nodes = source
            .physical_events()
            .filter_map(|event| event.allocation_identity())
            .filter(|identity| matches!(identity.kind, 4 | 5))
            .collect::<HashSet<_>>();
        let changed_sequence_nodes = changed
            .physical_events()
            .filter_map(|event| event.allocation_identity())
            .filter(|identity| matches!(identity.kind, 4 | 5))
            .collect::<HashSet<_>>();
        assert!(
            source_sequence_nodes
                .intersection(&changed_sequence_nodes)
                .count()
                > 0
        );

        let mut visitor = OtpHamtConsumingVisitor::new(source);
        visitor.push_map(changed);
        let mut entries = 0_usize;
        let report = visitor.drain(|_, _, _| entries += 1);
        assert_eq!(entries, 258);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 516);
        assert_eq!(report.frontier_peak, 26);
        assert_eq!(report.spill_capacity, 0);
    }

    #[test]
    fn collision_cursor_validation_and_iteration_work_are_linear() {
        const ROWS: usize = 100_000;
        let entries = (0..ROWS)
            .map(|key| {
                Arc::new(Entry {
                    hash: hash(7),
                    key: key as u64,
                    value: key as u64 + 100,
                })
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let map = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1 << 7,
                children: vec![Child::Collision(Arc::new(CollisionNode {
                    hash: hash(7),
                    entries: test_collision_sequence(entries.into_vec()),
                }))]
                .into_boxed_slice(),
            }))),
            len: ROWS,
        };

        CURSOR_COLLISION_VALIDATION_VISITS.set(0);
        assert_eq!(map.iter().count(), ROWS);
        assert_eq!(CURSOR_COLLISION_VALIDATION_VISITS.get(), ROWS);

        CURSOR_COLLISION_VALIDATION_VISITS.set(0);
        let mut cursor = map.cursor_rev().unwrap();
        let mut count = 0;
        while cursor.current().is_some() {
            count += 1;
            cursor.advance().unwrap();
        }
        assert_eq!(count, ROWS);
        assert_eq!(CURSOR_COLLISION_VALIDATION_VISITS.get(), ROWS);

        for reverse in [false, true] {
            CURSOR_COLLISION_VALIDATION_VISITS.set(0);
            let mut cursor = if reverse {
                map.cursor_rev().unwrap()
            } else {
                map.cursor().unwrap()
            };
            let mut resumed_positions = 0;
            while cursor.current().is_some() {
                let checkpoint = cursor.checkpoint().unwrap();
                let resumed = map.cursor_from_checkpoint(checkpoint).unwrap();
                assert_eq!(
                    resumed.current().map(Entry::key),
                    cursor.current().map(Entry::key)
                );
                drop(resumed);
                resumed_positions += 1;
                cursor.advance().unwrap();
            }
            assert_eq!(resumed_positions, ROWS);
            assert_eq!(CURSOR_COLLISION_VALIDATION_VISITS.get(), ROWS * 2);
        }
    }

    #[test]
    fn one_nonunit_workspace_drives_point_and_bulk_semantics() {
        let semantics = BulkU64Semantics {
            comparator_equal: false,
        };
        let mut workspace = BulkU64Workspace::default();
        let empty = OtpHamtMap::<u64, u64>::new();
        assert_eq!(
            empty
                .get(hash(1), &1, &semantics, &mut workspace)
                .unwrap()
                .report
                .route_depth,
            0
        );
        assert_eq!(
            empty
                .remove(hash(1), &1, &semantics, &mut workspace)
                .unwrap()
                .report
                .route_depth,
            0
        );
        let first = empty
            .insert(
                hash(1),
                1,
                101,
                InsertPolicy::Put,
                &semantics,
                &mut workspace,
                &U64ValueIdentity,
            )
            .unwrap();
        assert_eq!(first.report.route_depth, 0);
        assert_eq!(
            (
                workspace.strict_eq_calls,
                workspace.compare_calls,
                workspace.strict_total_calls,
            ),
            (0, 0, 0)
        );

        let first = first.map;
        let missing = first.get(hash(2), &2, &semantics, &mut workspace).unwrap();
        assert!(missing.entry.is_none());
        assert_eq!(missing.report.route_depth, 1);
        let missing = first
            .remove(hash(2), &2, &semantics, &mut workspace)
            .unwrap();
        assert!(missing.removed.is_none());
        assert_eq!(missing.report.route_depth, 1);
        assert_eq!((workspace.strict_eq_calls, workspace.compare_calls), (0, 0));

        let point_rows = [(7, 1), (7, 2), (0x10, 3), (0x20, 4)];
        let mut point = OtpHamtMap::new();
        for (route, key) in point_rows {
            point = point
                .insert(
                    hash(route),
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &semantics,
                    &mut workspace,
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        let before_bulk = (
            workspace.strict_eq_calls,
            workspace.compare_calls,
            workspace.strict_total_calls,
        );
        let bulk = bulk_ok(OtpHamtMap::build_preplanned(
            bulk_rows(&point_rows),
            &semantics,
            &mut workspace,
        ));
        assert_eq!(physical_trace(&point), physical_trace(&bulk));
        assert!(workspace.strict_total_calls > before_bulk.2);
        assert!(workspace.strict_eq_calls > before_bulk.0);
        assert!(workspace.compare_calls > before_bulk.1);
    }

    #[test]
    fn point_workspace_failures_precede_reserves_and_return_exact_owners() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Failure {
            WorkspaceStorage,
        }

        struct Workspace {
            calls: usize,
            fail_at: usize,
            scratch: Vec<u8>,
        }

        impl Workspace {
            fn touch(&mut self) -> Result<(), Failure> {
                let call = self.calls;
                self.calls += 1;
                if call == self.fail_at {
                    return Err(Failure::WorkspaceStorage);
                }
                self.scratch
                    .try_reserve_exact(1)
                    .map_err(|_| Failure::WorkspaceStorage)?;
                self.scratch.push(0);
                Ok(())
            }
        }

        struct Semantics;
        impl KeySemantics<TrackedOwner> for Semantics {
            type Error = Failure;
            type Workspace = Workspace;

            fn strict_eq(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                workspace.touch()?;
                Ok(left.semantic == right.semantic)
            }

            fn compare(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                workspace.touch()?;
                Ok(left.semantic.cmp(&right.semantic))
            }
        }

        let source_drops = Arc::new(AtomicUsize::new(0));
        let mut map = OtpHamtMap::new();
        for identity in 1..=3 {
            map = map
                .insert(
                    hash(7),
                    tracked(identity, identity, &source_drops),
                    tracked(identity + 100, identity + 100, &source_drops),
                    InsertPolicy::Put,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                )
                .unwrap()
                .map;
        }
        let root = map.root.as_ref().unwrap().clone();
        let root_count = Arc::strong_count(&root);
        let entry_counts = tracked_entry_arc_counts(&map);

        for fail_at in 0..6 {
            let input_drops = Arc::new(AtomicUsize::new(0));
            let key_identity = 20 + fail_at as u64;
            let value_identity = 120 + fail_at as u64;
            let mut workspace = Workspace {
                calls: 0,
                fail_at,
                scratch: Vec::new(),
            };
            let error = match map.insert_with_reserve_fault(
                hash(7),
                tracked(key_identity, 9, &input_drops),
                tracked(value_identity, 109, &input_drops),
                InsertPolicy::Put,
                &Semantics,
                &mut workspace,
                &TrackedValueIdentity,
                0,
            ) {
                Err(error) => error,
                Ok(_) => panic!("workspace failure must precede the armed HAMT reserve"),
            };
            assert!(matches!(
                error.cause(),
                OtpHamtError::Semantic(Failure::WorkspaceStorage)
            ));
            assert_eq!(workspace.calls, fail_at + 1);
            assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
            let (_, key, value) = error.into_parts();
            assert_eq!(
                (key.identity, value.identity),
                (key_identity, value_identity)
            );
            assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
            assert_eq!(Arc::strong_count(&root), root_count);
            assert_eq!(tracked_entry_arc_counts(&map), entry_counts);
            assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
            drop((key, value));
            assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 2);
        }
        drop((root, map));
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 6);
    }

    #[test]
    fn unchanged_point_tail_makes_no_callbacks_after_value_identity() {
        struct Semantics<'a> {
            armed: &'a std::cell::Cell<bool>,
            calls: &'a std::cell::Cell<usize>,
        }
        impl KeySemantics<u64> for Semantics<'_> {
            type Error = Infallible;
            type Workspace = ();

            fn strict_eq(
                &self,
                left: &u64,
                right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                assert!(
                    !self.armed.get(),
                    "strict equality ran after no-op identity"
                );
                self.calls.set(self.calls.get() + 1);
                Ok(left == right)
            }

            fn compare(
                &self,
                left: &u64,
                right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                assert!(!self.armed.get(), "comparison ran after no-op identity");
                self.calls.set(self.calls.get() + 1);
                Ok(left.cmp(right))
            }
        }

        struct ArmIdentity<'a> {
            armed: &'a std::cell::Cell<bool>,
            calls: &'a std::cell::Cell<usize>,
        }
        impl ValueIdentity<u64> for ArmIdentity<'_> {
            fn identical(&self, stored: &u64, incoming: &u64) -> bool {
                self.calls.set(self.calls.get() + 1);
                self.armed.set(true);
                stored == incoming
            }
        }

        let map = insert_u64(&OtpHamtMap::new(), hash(1), 1, 101, InsertPolicy::Put)
            .unwrap()
            .map;
        let source_root = map.root.as_ref().unwrap();
        let armed = std::cell::Cell::new(false);
        let semantic_calls = std::cell::Cell::new(0);
        let identity_calls = std::cell::Cell::new(0);
        let no_op = map
            .insert_with_reserve_fault(
                hash(1),
                1,
                101,
                InsertPolicy::Put,
                &Semantics {
                    armed: &armed,
                    calls: &semantic_calls,
                },
                &mut (),
                &ArmIdentity {
                    armed: &armed,
                    calls: &identity_calls,
                },
                0,
            )
            .expect("unchanged value must bypass the armed reserve");
        assert!(armed.get());
        assert_eq!(semantic_calls.get(), 1);
        assert_eq!(identity_calls.get(), 1);
        assert_eq!(no_op.report.route_depth, 1);
        assert!(Arc::ptr_eq(no_op.map.root.as_ref().unwrap(), source_root));
        assert_eq!(no_op.into_unused(), Some((1, 101)));
    }

    #[test]
    fn point_insert_missing_duplicate_and_unchanged_preserve_sources() {
        let empty = OtpHamtMap::new();
        let missing = match insert_u64(&empty, hash(1), 1, 101, InsertPolicy::UpdateExisting) {
            Err(error) => error,
            Ok(_) => panic!("update on an empty map must be missing"),
        };
        assert!(matches!(missing.cause(), OtpHamtError::MissingKey));
        assert_eq!((*missing.key(), *missing.value()), (1, 101));
        let (cause, key, value) = missing.into_parts();
        assert!(matches!(cause, OtpHamtError::MissingKey));
        assert_eq!((key, value), (1, 101));
        assert!(empty.is_empty());

        let map = insert_u64(&empty, hash(1), 1, 101, InsertPolicy::Put)
            .unwrap()
            .map;
        let root = map.root.as_ref().expect("source root").clone();
        let duplicate = match insert_u64(&map, hash(1), 1, 202, InsertPolicy::RejectExisting) {
            Err(error) => error,
            Ok(_) => panic!("reject-existing must return its source"),
        };
        assert!(matches!(duplicate.cause(), OtpHamtError::DuplicateKey));
        assert_eq!(duplicate.into_parts().1, 1);
        assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));

        let unchanged = insert_u64(&map, hash(1), 1, 101, InsertPolicy::Put).unwrap();
        assert!(Arc::ptr_eq(
            map.root.as_ref().unwrap(),
            unchanged.map.root.as_ref().unwrap()
        ));
        assert_eq!(unchanged.into_unused(), Some((1, 101)));
        assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn collision_noop_bypasses_reserve_and_replacement_uses_incoming_pair() {
        let source_drops = Arc::new(AtomicUsize::new(0));
        let mut map = OtpHamtMap::new();
        for identity in 1..=3 {
            map = map
                .insert(
                    hash(7),
                    tracked(identity, identity, &source_drops),
                    tracked(identity + 100, identity + 100, &source_drops),
                    InsertPolicy::Put,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                )
                .unwrap()
                .map;
        }
        let source_root = map.root.as_ref().unwrap().clone();
        let source_root_count = Arc::strong_count(&source_root);
        let source_entry_counts = tracked_entry_arc_counts(&map);
        let source_trace = tracked_physical_trace(&map);

        let noop_drops = Arc::new(AtomicUsize::new(0));
        let noop = map
            .insert_with_reserve_fault(
                hash(7),
                tracked(22, 2, &noop_drops),
                tracked(102, 999, &noop_drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
                0,
            )
            .expect("unchanged collision value must not reach the armed reserve");
        assert!(!noop.inserted);
        assert!(noop.previous.is_none());
        assert!(Arc::ptr_eq(
            noop.map.root.as_ref().unwrap(),
            map.root.as_ref().unwrap()
        ));
        assert_eq!(tracked_physical_trace(&noop.map), source_trace);
        assert_eq!(tracked_entry_arc_counts(&map), source_entry_counts);
        assert_eq!(Arc::strong_count(&source_root), source_root_count + 1);
        assert_eq!(noop_drops.load(AtomicOrdering::SeqCst), 0);
        let (unused_key, unused_value) = noop.into_unused().unwrap();
        assert_eq!((unused_key.identity, unused_value.identity), (22, 102));
        assert_eq!(noop_drops.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(Arc::strong_count(&source_root), source_root_count);
        drop((unused_key, unused_value));
        assert_eq!(noop_drops.load(AtomicOrdering::SeqCst), 2);

        let replacement_drops = Arc::new(AtomicUsize::new(0));
        let replacement = map
            .insert(
                hash(7),
                tracked(222, 2, &replacement_drops),
                tracked(202, 999, &replacement_drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap();
        assert!(!replacement.inserted);
        assert_eq!(replacement.previous.as_ref().unwrap().key().identity, 2);
        assert_eq!(replacement.previous.as_ref().unwrap().value().identity, 102);
        assert_eq!(
            replacement
                .map
                .iter()
                .map(|entry| (entry.key().identity, entry.value().identity))
                .collect::<Vec<_>>(),
            vec![(1, 101), (222, 202), (3, 103)]
        );
        assert_eq!(replacement_drops.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
        assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &source_root));
        assert_eq!(Arc::strong_count(&source_root), source_root_count);
        let retained_counts = tracked_entry_arc_counts(&map);
        assert_eq!(retained_counts.len(), source_entry_counts.len());
        for ((retained_ptr, retained_count), (source_ptr, source_count)) in
            retained_counts.iter().zip(source_entry_counts.iter())
        {
            assert_eq!(retained_ptr, source_ptr);
            assert_eq!(*retained_count, source_count + 1);
        }
        drop(replacement);
        assert_eq!(replacement_drops.load(AtomicOrdering::SeqCst), 2);
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(tracked_entry_arc_counts(&map), source_entry_counts);
        drop((source_root, map));
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 6);
    }

    #[test]
    fn point_remove_missing_paths_bypass_the_armed_reserve() {
        let empty = OtpHamtMap::<u64, u64>::new();
        let missing = empty
            .remove_with_reserve_fault(hash(1), &1, &U64Semantics, &mut (), 0)
            .unwrap();
        assert!(missing.removed.is_none());
        assert!(missing.map.root.is_none());

        let direct = insert_u64(&empty, hash(1), 1, 101, InsertPolicy::Put)
            .unwrap()
            .map;
        let direct_root = direct.root.as_ref().unwrap();
        for (route, key) in [(hash(2), 2), (hash(1), 9)] {
            let missing = direct
                .remove_with_reserve_fault(route, &key, &U64Semantics, &mut (), 0)
                .unwrap();
            assert!(missing.removed.is_none());
            assert!(Arc::ptr_eq(missing.map.root.as_ref().unwrap(), direct_root));
            assert_eq!(physical_trace(&missing.map), physical_trace(&direct));
        }

        let collision = insert_u64(&direct, hash(1), 2, 102, InsertPolicy::Put)
            .unwrap()
            .map;
        let collision_root = collision.root.as_ref().unwrap();
        let missing = collision
            .remove_with_reserve_fault(hash(1), &3, &U64Semantics, &mut (), 0)
            .unwrap();
        assert!(missing.removed.is_none());
        assert!(Arc::ptr_eq(
            missing.map.root.as_ref().unwrap(),
            collision_root
        ));
        assert_eq!(physical_trace(&missing.map), physical_trace(&collision));
    }

    #[test]
    fn point_remove_normalizes_every_leaf_and_internal_shape() {
        let single = insert_u64(&OtpHamtMap::new(), hash(1), 1, 101, InsertPolicy::Put)
            .unwrap()
            .map;
        let removed = single.remove(hash(1), &1, &U64Semantics, &mut ()).unwrap();
        assert_eq!(*removed.removed.unwrap().key(), 1);
        assert!(removed.map.is_empty());
        assert!(removed.map.root.is_none());

        let mut collision = OtpHamtMap::new();
        for key in 1..=3 {
            collision = insert_u64(&collision, hash(7), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let shortened = collision
            .remove(hash(7), &2, &U64Semantics, &mut ())
            .unwrap();
        assert_eq!(*shortened.removed.as_ref().unwrap().key(), 2);
        assert_eq!(
            shortened
                .map
                .iter()
                .map(|entry| *entry.key())
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
        let Some(HeadNode::Bitmap(head)) = shortened.map.root.as_deref() else {
            panic!("shortened collision retains its bitmap head");
        };
        assert!(matches!(head.children.as_ref(), [Child::Collision(_)]));

        let pair = collision
            .remove(hash(7), &3, &U64Semantics, &mut ())
            .unwrap()
            .map;
        let pair = pair.remove(hash(7), &2, &U64Semantics, &mut ()).unwrap();
        let Some(HeadNode::Bitmap(head)) = pair.map.root.as_deref() else {
            panic!("collision pair retains its bitmap head");
        };
        let [Child::Entry(survivor)] = head.children.as_ref() else {
            panic!("two-entry collision must normalize to its survivor");
        };
        assert_eq!(*survivor.key(), 1);

        let mut internal = OtpHamtMap::new();
        for (route, key) in [(hash(0x10), 1), (hash(0x20), 2)] {
            internal = insert_u64(&internal, route, key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let promoted = internal
            .remove(hash(0x10), &1, &U64Semantics, &mut ())
            .unwrap();
        let Some(HeadNode::Bitmap(head)) = promoted.map.root.as_deref() else {
            panic!("promoted entry retains the bitmap head");
        };
        let [Child::Entry(entry)] = head.children.as_ref() else {
            panic!("a lone internal entry must promote into the head");
        };
        assert_eq!(*entry.key(), 2);

        let mut nested = OtpHamtMap::new();
        for (route, key) in [(hash(0x100), 1), (hash(0x200), 2), (hash(0x10), 3)] {
            nested = insert_u64(&nested, route, key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let retained = nested
            .remove(hash(0x10), &3, &U64Semantics, &mut ())
            .unwrap();
        let Some(HeadNode::Bitmap(head)) = retained.map.root.as_deref() else {
            panic!("nested route retains the bitmap head");
        };
        let [Child::Node(outer)] = head.children.as_ref() else {
            panic!("a lone internal node must not promote through its parent");
        };
        let [Child::Node(inner)] = outer.children.as_ref() else {
            panic!("the retained parent must contain the deeper node");
        };
        assert_eq!(inner.children.len(), 2);

        let mut array = OtpHamtMap::new();
        for key in 0..FANOUT as u64 {
            array = insert_u64(&array, hash(key), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let array = array
            .remove(hash(7), &7, &U64Semantics, &mut ())
            .unwrap()
            .map;
        let Some(HeadNode::Bitmap(head)) = array.root.as_deref() else {
            panic!("a direct array deletion must normalize to a bitmap head");
        };
        assert_eq!(head.bitmap, FULL_BITMAP & !(1_u16 << 7));
        assert_eq!(head.children.len(), FANOUT - 1);
    }

    #[test]
    fn point_remove_collapses_the_deepest_singleton_route_without_reserving() {
        fn singleton_node(child: Child<u64, u64>) -> Child<u64, u64> {
            Child::Node(Arc::new(BitmapNode {
                bitmap: 1,
                children: vec![child].into_boxed_slice(),
            }))
        }

        let first = Arc::new(Entry {
            hash: hash(0),
            key: 1,
            value: 101,
        });
        let second = Arc::new(Entry {
            hash: hash(0),
            key: 2,
            value: 102,
        });
        let mut child = Child::Collision(Arc::new(CollisionNode {
            hash: hash(0),
            entries: test_collision_sequence(vec![first, second]),
        }));
        for _ in 1..LEVELS {
            child = singleton_node(child);
        }
        let map = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1,
                children: vec![child].into_boxed_slice(),
            }))),
            len: 2,
        };
        let error = match map.remove_with_reserve_fault(hash(0), &2, &U64Semantics, &mut (), 0) {
            Err(error) => error,
            Ok(_) => panic!("the deep cascade still reserves its final head path"),
        };
        assert!(matches!(
            error,
            OtpHamtError::Storage("point-remove head path")
        ));
        let removed = map
            .remove_with_reserve_fault(hash(0), &2, &U64Semantics, &mut (), 1)
            .expect("deep promotion uses only the final head-path reserve");
        assert_eq!(*removed.removed.as_ref().unwrap().key(), 2);
        let Some(HeadNode::Bitmap(head)) = removed.map.root.as_deref() else {
            panic!("deep survivor retains a bitmap head");
        };
        let [Child::Entry(entry)] = head.children.as_ref() else {
            panic!("collision survivor must promote through every singleton node");
        };
        assert_eq!(*entry.key(), 1);

        let leaf = Arc::new(Entry {
            hash: hash(0),
            key: 3,
            value: 103,
        });
        let mut child = Child::Entry(leaf);
        for _ in 1..LEVELS {
            child = singleton_node(child);
        }
        let map = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: 1,
                children: vec![child].into_boxed_slice(),
            }))),
            len: 1,
        };
        let removed = map
            .remove_with_reserve_fault(hash(0), &3, &U64Semantics, &mut (), 0)
            .expect("singleton InternalDrop cascade must not reserve");
        assert_eq!(*removed.removed.as_ref().unwrap().key(), 3);
        assert!(removed.map.root.is_none());
        assert!(removed.map.is_empty());
    }

    #[test]
    fn point_remove_rejects_duplicate_strict_collision_keys_before_reserve() {
        let first = Arc::new(Entry {
            hash: hash(7),
            key: 1,
            value: 101,
        });
        let second = Arc::new(Entry {
            hash: hash(7),
            key: 1,
            value: 102,
        });
        let map = OtpHamtMap {
            root: Some(Arc::new(HeadNode::Bitmap(BitmapNode {
                bitmap: route_bit(hash(7), 0),
                children: vec![Child::Collision(Arc::new(CollisionNode {
                    hash: hash(7),
                    entries: test_collision_sequence(vec![first, second]),
                }))]
                .into_boxed_slice(),
            }))),
            len: 2,
        };
        let root = map.root.as_ref().unwrap().clone();
        let error = match map.remove_with_reserve_fault(hash(7), &1, &U64Semantics, &mut (), 0) {
            Err(error) => error,
            Ok(_) => panic!("duplicate strict collision keys must be rejected"),
        };
        assert!(matches!(
            error,
            OtpHamtError::Invariant("collision node contains duplicate strict keys")
        ));
        assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn every_point_remove_reserve_fault_preserves_source_arcs_and_owners() {
        fn build(
            rows: &[(MapKeyHash64, u64)],
        ) -> (OtpHamtMap<TrackedOwner, TrackedOwner>, Arc<AtomicUsize>) {
            let drops = Arc::new(AtomicUsize::new(0));
            let mut map = OtpHamtMap::new();
            for (identity, (route, semantic)) in rows.iter().enumerate() {
                let identity = identity as u64 + 1;
                map = map
                    .insert(
                        *route,
                        tracked(identity, *semantic, &drops),
                        tracked(identity + 100, identity + 100, &drops),
                        InsertPolicy::Put,
                        &TrackedSemantics,
                        &mut (),
                        &TrackedValueIdentity,
                    )
                    .unwrap()
                    .map;
            }
            (map, drops)
        }

        fn assert_faults(
            map: OtpHamtMap<TrackedOwner, TrackedOwner>,
            source_drops: Arc<AtomicUsize>,
            route: MapKeyHash64,
            semantic: u64,
            expected_stages: &[&'static str],
        ) {
            let root = map.root.as_ref().unwrap().clone();
            let root_count = Arc::strong_count(&root);
            let entry_counts = tracked_entry_arc_counts(&map);
            for (ordinal, expected_stage) in expected_stages.iter().enumerate() {
                let query_drops = Arc::new(AtomicUsize::new(0));
                let query = tracked(10_000 + ordinal as u64, semantic, &query_drops);
                let error = match map.remove_with_reserve_fault(
                    route,
                    &query,
                    &TrackedSemantics,
                    &mut (),
                    ordinal,
                ) {
                    Err(error) => error,
                    Ok(_) => panic!("selected point-remove reserve must fail"),
                };
                assert!(matches!(
                    error,
                    OtpHamtError::Storage(stage) if stage == *expected_stage
                ));
                assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 0);
                assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
                assert_eq!(Arc::strong_count(&root), root_count);
                assert_eq!(tracked_entry_arc_counts(&map), entry_counts);
                assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
                drop(query);
                assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 1);
            }
            let query_drops = Arc::new(AtomicUsize::new(0));
            let query = tracked(20_000, semantic, &query_drops);
            let removed = map
                .remove_with_reserve_fault(
                    route,
                    &query,
                    &TrackedSemantics,
                    &mut (),
                    expected_stages.len(),
                )
                .expect("the first ordinal after every reserve seam must succeed");
            assert!(removed.removed.is_some());
            assert_eq!(removed.map.len(), map.len() - 1);
            assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
            drop(removed);
            assert_eq!(tracked_entry_arc_counts(&map), entry_counts);
            assert_eq!(Arc::strong_count(&root), root_count);
            drop(query);
            assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 1);
            let owner_count = map.len() * 2;
            drop((root, map));
            assert_eq!(source_drops.load(AtomicOrdering::SeqCst), owner_count);
        }

        let (head, drops) = build(&[(hash(1), 1), (hash(2), 2)]);
        assert_faults(head, drops, hash(1), 1, &["point-remove head bitmap"]);

        let (collision_pair, drops) = build(&[(hash(7), 1), (hash(7), 2)]);
        assert_faults(
            collision_pair,
            drops,
            hash(7),
            2,
            &["point-remove head path"],
        );

        let (collision, drops) = build(&[(hash(7), 1), (hash(7), 2), (hash(7), 3)]);
        assert_faults(
            collision,
            drops,
            hash(7),
            2,
            &["collision sequence removal leaf", "point-remove head path"],
        );

        let (internal, drops) = build(&[(hash(0x10), 1), (hash(0x20), 2)]);
        assert_faults(internal, drops, hash(0x10), 1, &["point-remove head path"]);

        let (wrapped_collision, drops) =
            build(&[(hash(0), 1), (hash(0), 2), (hash(0), 3), (hash(0x10), 4)]);
        assert_faults(
            wrapped_collision,
            drops,
            hash(0),
            2,
            &[
                "collision sequence removal leaf",
                "point-remove bitmap path",
                "point-remove head path",
            ],
        );

        let (lone_collision, drops) = build(&[(hash(0), 1), (hash(0), 2), (hash(0x10), 3)]);
        assert_faults(
            lone_collision,
            drops,
            hash(0x10),
            3,
            &["point-remove bitmap", "point-remove head path"],
        );

        let array_rows = (0..FANOUT as u64)
            .map(|route| (hash(route), route))
            .collect::<Vec<_>>();
        let (array, drops) = build(&array_rows);
        assert_faults(array, drops, hash(7), 7, &["point-remove array head"]);

        let mut array_collision_rows = vec![(hash(0), 100), (hash(0), 101), (hash(0), 102)];
        array_collision_rows.extend((1..FANOUT as u64).map(|route| (hash(route), route)));
        let (array_collision, drops) = build(&array_collision_rows);
        assert_faults(
            array_collision,
            drops,
            hash(0),
            101,
            &["collision sequence removal leaf", "point-remove array path"],
        );
    }

    #[test]
    fn point_remove_finishes_semantics_before_reserve_and_commit() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum SemanticFailure {
            Armed,
        }

        impl fmt::Display for SemanticFailure {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("armed point-remove semantic failure")
            }
        }

        struct Semantics {
            calls: std::cell::Cell<usize>,
            fail_at: std::cell::Cell<Option<usize>>,
            armed: std::cell::Cell<bool>,
        }

        impl KeySemantics<u64> for Semantics {
            type Error = SemanticFailure;
            type Workspace = ();

            fn strict_eq(
                &self,
                left: &u64,
                right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                assert!(!self.armed.get(), "strict equality ran during commit");
                let call = self.calls.get();
                self.calls.set(call + 1);
                if self.fail_at.get() == Some(call) {
                    return Err(SemanticFailure::Armed);
                }
                Ok(left == right)
            }

            fn compare(
                &self,
                _left: &u64,
                _right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                panic!("point remove must not call comparator ordering")
            }
        }

        let mut map = OtpHamtMap::new();
        for key in 1..=3 {
            map = insert_u64(&map, hash(7), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let source_root = map.root.as_ref().unwrap();
        let source_trace = physical_trace(&map);
        let semantics = Semantics {
            calls: std::cell::Cell::new(0),
            fail_at: std::cell::Cell::new(Some(2)),
            armed: std::cell::Cell::new(false),
        };
        let error = match map.remove_with_reserve_fault(hash(7), &2, &semantics, &mut (), 0) {
            Err(error) => error,
            Ok(_) => panic!("late semantic failure must precede the armed reserve"),
        };
        assert!(matches!(
            error,
            OtpHamtError::Semantic(SemanticFailure::Armed)
        ));
        assert_eq!(semantics.calls.get(), 3);
        assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), source_root));
        assert_eq!(physical_trace(&map), source_trace);

        semantics.calls.set(0);
        semantics.fail_at.set(None);
        let mut control = RemovePrepareControl::default();
        let preparation =
            prepare_point_remove(&map, hash(7), &2, &semantics, &mut (), &mut control)
                .expect("valid collision removal must prepare");
        assert_eq!(semantics.calls.get(), 3);
        let PointRemovePreparation::Found(found) = preparation else {
            panic!("existing collision key must prepare a removal");
        };
        let calls_before_commit = semantics.calls.get();
        semantics.armed.set(true);
        let removed = found.commit();
        assert_eq!(semantics.calls.get(), calls_before_commit);
        assert_eq!(*removed.removed.as_ref().unwrap().key(), 2);
        assert_eq!(
            removed
                .map
                .iter()
                .map(|entry| *entry.key())
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
    }

    #[test]
    fn point_remove_returns_the_exact_stored_owner_and_retires_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut map = OtpHamtMap::new();
        for identity in 1..=3 {
            map = map
                .insert(
                    hash(7),
                    tracked(identity, identity, &drops),
                    tracked(identity + 100, identity + 100, &drops),
                    InsertPolicy::Put,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                )
                .unwrap()
                .map;
        }
        let query_drops = Arc::new(AtomicUsize::new(0));
        let query = tracked(20, 2, &query_drops);
        let source_entry = map
            .get(hash(7), &query, &TrackedSemantics, &mut ())
            .unwrap()
            .entry
            .expect("source middle entry");
        let source_entry_count = Arc::strong_count(&source_entry);
        let source_counts = tracked_entry_arc_counts(&map);
        let removal = map
            .remove(hash(7), &query, &TrackedSemantics, &mut ())
            .unwrap();
        let removed = removal.removed.unwrap();
        let retained_map = removal.map;
        assert!(Arc::ptr_eq(&removed, &source_entry));
        assert_eq!(Arc::strong_count(&source_entry), source_entry_count + 1);
        assert_eq!((removed.key().identity, removed.value().identity), (2, 102));
        let retained_counts = tracked_entry_arc_counts(&map);
        for ((retained_ptr, retained_count), (source_ptr, source_count)) in
            retained_counts.iter().zip(source_counts.iter())
        {
            assert_eq!(retained_ptr, source_ptr);
            assert_eq!(*retained_count, source_count + 1);
        }
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
        drop(map);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
        drop(removed);
        assert_eq!(Arc::strong_count(&source_entry), 1);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
        drop(source_entry);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 2);
        drop(retained_map);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
        assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 0);
        drop(query);
        assert_eq!(query_drops.load(AtomicOrdering::SeqCst), 1);
    }

    #[test]
    fn bulk_empty_is_inert_and_nibble_reversal_matches_point_builds() {
        struct PanicSemantics;
        impl KeySemantics<u64> for PanicSemantics {
            type Error = Infallible;
            type Workspace = ();

            fn strict_eq(
                &self,
                _left: &u64,
                _right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                panic!("empty bulk build must not call strict equality")
            }

            fn compare(
                &self,
                _left: &u64,
                _right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                panic!("empty bulk build must not call HAMT comparison")
            }
        }
        impl BulkKeySemantics<u64> for PanicSemantics {
            fn strict_total_compare(
                &self,
                _left: &u64,
                _right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                panic!("empty bulk build must not call strict total order")
            }
        }

        let mut control = BulkPrepareControl::fail_reserve(0);
        let empty = bulk_ok(OtpHamtMap::<u64, u64>::build_preplanned_with_control(
            Vec::new(),
            &PanicSemantics,
            &mut (),
            &mut control,
        ));
        assert!(empty.is_empty());
        assert_eq!(control.next_reserve, 0);
        assert_eq!(control.commit_visits, 0);
        let error = match OtpHamtMap::build_preplanned_with_control(
            bulk_rows(&[(1, 1)]),
            &BulkU64Semantics {
                comparator_equal: false,
            },
            &mut BulkU64Workspace::default(),
            &mut control,
        ) {
            Err(error) => error,
            Ok(_) => panic!("empty build must leave reserve ordinal zero armed"),
        };
        assert!(matches!(
            error.cause(),
            OtpHamtError::Storage("bulk strict index workspace")
        ));

        let rows = [(0x01, 1), (0x10, 2), (0x100, 3), (0x11, 4), (0x21, 5)];
        let mut workspace = BulkU64Workspace::default();
        let bulk = bulk_ok(OtpHamtMap::build_preplanned(
            bulk_rows(&rows),
            &BulkU64Semantics {
                comparator_equal: false,
            },
            &mut workspace,
        ));
        let point = sequential_rows(&rows);
        assert_eq!(physical_trace(&bulk), physical_trace(&point));
        assert_eq!(
            bulk.iter().map(|entry| *entry.key()).collect::<Vec<_>>(),
            vec![3, 2, 1, 4, 5]
        );
        assert!(nibble_reversed_route(hash(0x10)) < nibble_reversed_route(hash(0x01)));
        assert!(nibble_reversed_route(hash(0x100)) < nibble_reversed_route(hash(0x10)));

        let mut array_rows = [(0_u64, 0_u64); FANOUT];
        for (route, row) in array_rows.iter_mut().enumerate() {
            *row = (route as u64, route as u64);
        }
        let mut workspace = BulkU64Workspace::default();
        let array = bulk_ok(OtpHamtMap::build_preplanned(
            bulk_rows(&array_rows),
            &BulkU64Semantics {
                comparator_equal: false,
            },
            &mut workspace,
        ));
        assert_eq!(
            physical_trace(&array),
            physical_trace(&sequential_rows(&array_rows))
        );
        assert!(array.head_is_array());

        for rows in [
            vec![(0xabc, 1)],
            vec![(0, 1), (1_u64 << 60, 2)],
            vec![(1_u64 << 60, 2), (0, 1)],
        ] {
            let mut workspace = BulkU64Workspace::default();
            let bulk = bulk_ok(OtpHamtMap::build_preplanned(
                bulk_rows(&rows),
                &BulkU64Semantics {
                    comparator_equal: false,
                },
                &mut workspace,
            ));
            assert_eq!(
                physical_trace(&bulk),
                physical_trace(&sequential_rows(&rows))
            );
        }
    }

    #[test]
    fn bulk_collision_preserves_caller_order_and_commit_has_no_callbacks() {
        let rows = [(7, 3), (7, 1), (7, 2)];
        let mut workspace = BulkU64Workspace::default();
        let mut control = BulkPrepareControl::default();
        let prepared = prepare_bulk_build(
            &bulk_rows(&rows),
            &BulkU64Semantics {
                comparator_equal: true,
            },
            &mut workspace,
            &mut control,
        )
        .unwrap();
        assert_eq!(workspace.compare_calls, 4);
        assert_eq!(
            prepared
                .plans
                .iter()
                .filter(|plan| matches!(plan, BulkPlanNode::Collision { .. }))
                .count(),
            1
        );
        let callback_counts = (
            workspace.strict_total_calls,
            workspace.strict_eq_calls,
            workspace.compare_calls,
        );
        workspace.armed = true;
        let map = prepared.commit(bulk_rows(&rows), &mut control);
        assert_eq!(
            (
                workspace.strict_total_calls,
                workspace.strict_eq_calls,
                workspace.compare_calls,
            ),
            callback_counts
        );
        assert_eq!(
            map.iter().map(|entry| *entry.key()).collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
        struct EqualSemantics;
        impl KeySemantics<u64> for EqualSemantics {
            type Error = Infallible;
            type Workspace = ();

            fn strict_eq(
                &self,
                left: &u64,
                right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                Ok(left == right)
            }

            fn compare(
                &self,
                _left: &u64,
                _right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                Ok(Ordering::Equal)
            }
        }
        let mut point = OtpHamtMap::new();
        for (route, key) in rows {
            point = point
                .insert(
                    hash(route),
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &EqualSemantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        assert_eq!(physical_trace(&map), physical_trace(&point));
    }

    #[test]
    fn bulk_validation_failures_return_the_exact_source_vector() {
        fn assert_source(
            error: OtpHamtBulkError<u64, u64, &'static str>,
            expected: &[(u64, u64)],
            pointer: *const PreplannedRow<u64, u64>,
            capacity: usize,
        ) -> OtpHamtError<&'static str> {
            assert_eq!(error.rows().as_ptr(), pointer);
            assert_eq!(error.row_capacity(), capacity);
            assert_eq!(
                error
                    .rows()
                    .iter()
                    .map(|row| (row.hash().get(), *row.key()))
                    .collect::<Vec<_>>(),
                expected
            );
            error.into_parts().0
        }

        let mut duplicate = bulk_rows(&[(1, 1), (2, 1)]);
        duplicate.shrink_to_fit();
        let pointer = duplicate.as_ptr();
        let capacity = duplicate.capacity();
        let cause = assert_source(
            bulk_error(OtpHamtMap::build_preplanned(
                duplicate,
                &BulkU64Semantics {
                    comparator_equal: false,
                },
                &mut BulkU64Workspace::default(),
            )),
            &[(1, 1), (2, 1)],
            pointer,
            capacity,
        );
        assert!(matches!(
            cause,
            OtpHamtError::SemanticContract("strict-equal keys have different preplanned hashes")
        ));

        let mut unordered = bulk_rows(&[(7, 2), (7, 1)]);
        unordered.shrink_to_fit();
        let pointer = unordered.as_ptr();
        let capacity = unordered.capacity();
        let cause = assert_source(
            bulk_error(OtpHamtMap::build_preplanned(
                unordered,
                &BulkU64Semantics {
                    comparator_equal: false,
                },
                &mut BulkU64Workspace::default(),
            )),
            &[(7, 2), (7, 1)],
            pointer,
            capacity,
        );
        assert!(matches!(cause, OtpHamtError::SemanticContract(_)));

        let mut semantic = bulk_rows(&[(7, 1), (7, 2), (7, 3)]);
        semantic.shrink_to_fit();
        let pointer = semantic.as_ptr();
        let capacity = semantic.capacity();
        let mut workspace = BulkU64Workspace {
            fail_compare_at: Some(3),
            ..BulkU64Workspace::default()
        };
        let cause = assert_source(
            bulk_error(OtpHamtMap::build_preplanned(
                semantic,
                &BulkU64Semantics {
                    comparator_equal: true,
                },
                &mut workspace,
            )),
            &[(7, 1), (7, 2), (7, 3)],
            pointer,
            capacity,
        );
        assert!(matches!(
            cause,
            OtpHamtError::Semantic("armed bulk comparison failure")
        ));
    }

    #[test]
    fn every_bulk_reserve_fault_returns_exact_tracked_rows() {
        fn make_rows(drops: &Arc<AtomicUsize>) -> Vec<PreplannedRow<TrackedOwner, TrackedOwner>> {
            [(0x10, 1), (0x20, 2), (0x20, 3)]
                .into_iter()
                .map(|(route, identity)| {
                    PreplannedRow::new(
                        hash(route),
                        tracked(identity, identity, drops),
                        tracked(identity + 100, identity + 100, drops),
                    )
                })
                .collect()
        }

        struct Semantics;
        impl KeySemantics<TrackedOwner> for Semantics {
            type Error = Infallible;
            type Workspace = ();

            fn strict_eq(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                Ok(left.identity == right.identity)
            }

            fn compare(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                Ok(left.identity.cmp(&right.identity))
            }
        }
        impl BulkKeySemantics<TrackedOwner> for Semantics {
            fn strict_total_compare(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                Ok(left.identity.cmp(&right.identity))
            }
        }

        let mut fault_count = 0;
        let mut fault_stages = Vec::new();
        for ordinal in 0..32 {
            let drops = Arc::new(AtomicUsize::new(0));
            let mut rows = make_rows(&drops);
            rows.shrink_to_fit();
            let pointer = rows.as_ptr();
            let capacity = rows.capacity();
            match OtpHamtMap::build_preplanned_with_reserve_fault(
                rows,
                &Semantics,
                &mut (),
                ordinal,
            ) {
                Err(error) => {
                    fault_count += 1;
                    let OtpHamtError::Storage(stage) = error.cause() else {
                        panic!("bulk reserve fault must return Storage");
                    };
                    fault_stages.push(*stage);
                    assert_eq!(error.rows().as_ptr(), pointer);
                    assert_eq!(error.row_capacity(), capacity);
                    assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
                    let (_, rows) = error.into_parts();
                    assert_eq!(
                        rows.iter()
                            .map(|row| row.key().identity)
                            .collect::<Vec<_>>(),
                        vec![1, 2, 3]
                    );
                    drop(rows);
                    assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
                }
                Ok(map) => {
                    assert_eq!(map.len(), 3);
                    drop(map);
                    assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
                    break;
                }
            }
        }
        assert_eq!(fault_count, fault_stages.len());
        assert_eq!(
            fault_stages,
            vec![
                "bulk strict index workspace",
                "bulk merge scratch",
                "bulk plan nodes",
                "bulk collision entries",
                "bulk collision leaf groups",
                "bulk collision leaf entries",
                "bulk collision leaf nodes",
                "bulk collision branch levels",
                "bulk bitmap children",
                "bulk head children",
                "bulk entry slots",
                "bulk assembly slots",
            ]
        );
    }

    #[test]
    fn bulk_tracked_semantic_and_contract_failures_preserve_every_owner() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Failure {
            Armed,
        }

        struct Workspace {
            fail_compare_at: Option<usize>,
            compare_calls: usize,
        }

        struct Semantics;
        impl KeySemantics<TrackedOwner> for Semantics {
            type Error = Failure;
            type Workspace = Workspace;

            fn strict_eq(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                Ok(left.identity == right.identity)
            }

            fn compare(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                let call = workspace.compare_calls;
                workspace.compare_calls += 1;
                if workspace.fail_compare_at == Some(call) {
                    return Err(Failure::Armed);
                }
                Ok(left.semantic.cmp(&right.semantic))
            }
        }
        impl BulkKeySemantics<TrackedOwner> for Semantics {
            fn strict_total_compare(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                Ok(left.identity.cmp(&right.identity))
            }
        }

        fn rows(
            drops: &Arc<AtomicUsize>,
            semantics: [u64; 3],
        ) -> Vec<PreplannedRow<TrackedOwner, TrackedOwner>> {
            semantics
                .into_iter()
                .enumerate()
                .map(|(offset, semantic)| {
                    let identity = offset as u64 + 1;
                    PreplannedRow::new(
                        hash(7),
                        tracked(identity, semantic, drops),
                        tracked(identity + 100, identity + 100, drops),
                    )
                })
                .collect()
        }

        for (semantics, fail_compare_at, expected) in [
            ([1, 2, 3], Some(2), "semantic"),
            ([2, 1, 3], None, "contract"),
        ] {
            let drops = Arc::new(AtomicUsize::new(0));
            let mut source = rows(&drops, semantics);
            source.shrink_to_fit();
            let pointer = source.as_ptr();
            let capacity = source.capacity();
            let error = bulk_error(OtpHamtMap::build_preplanned(
                source,
                &Semantics,
                &mut Workspace {
                    fail_compare_at,
                    compare_calls: 0,
                },
            ));
            assert_eq!(error.rows().as_ptr(), pointer);
            assert_eq!(error.row_capacity(), capacity);
            assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
            assert_eq!(
                error
                    .rows()
                    .iter()
                    .map(|row| (row.key().identity, row.key().semantic, row.value().identity))
                    .collect::<Vec<_>>(),
                vec![
                    (1, semantics[0], 101),
                    (2, semantics[1], 102),
                    (3, semantics[2], 103),
                ]
            );
            match (expected, error.cause()) {
                ("semantic", OtpHamtError::Semantic(Failure::Armed)) => {}
                ("contract", OtpHamtError::SemanticContract(_)) => {}
                _ => panic!("unexpected tracked bulk failure kind"),
            }
            let (_, source) = error.into_parts();
            assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
            drop(source);
            assert_eq!(drops.load(AtomicOrdering::SeqCst), 6);
        }
    }

    #[test]
    fn bulk_same_hash_work_is_bounded_and_physically_stable() {
        const COUNT: usize = 100_000;
        let rows = (0..COUNT)
            .rev()
            .map(|key| PreplannedRow::new(hash(7), key as u64, key as u64 + 1))
            .collect::<Vec<_>>();
        let mut workspace = BulkU64Workspace::default();
        let mut control = BulkPrepareControl::default();
        let prepared = prepare_bulk_build(
            &rows,
            &BulkU64Semantics {
                comparator_equal: true,
            },
            &mut workspace,
            &mut control,
        )
        .unwrap();
        let log_bound = usize::BITS as usize - (COUNT - 1).leading_zeros() as usize;
        assert!(control.strict_sort_comparisons <= COUNT * log_bound);
        assert!(control.route_sort_comparisons <= COUNT * log_bound);
        assert_eq!(control.strict_validation_visits, COUNT - 1);
        assert_eq!(control.hamt_validation_visits, COUNT - 1);
        assert_eq!(control.topology_visits, COUNT * 2);
        assert_eq!(control.topology_emission_visits, COUNT * 2);
        assert_eq!(
            prepared
                .plans
                .iter()
                .filter(|plan| matches!(plan, BulkPlanNode::Collision { .. }))
                .count(),
            1
        );
        let map = prepared.commit(rows, &mut control);
        assert_eq!(control.commit_visits, COUNT + 2);
        assert_eq!(map.len(), COUNT);
        assert_eq!(*map.iter().next().unwrap().key(), (COUNT - 1) as u64);
        assert_eq!(
            *map.iter().nth(COUNT / 2).unwrap().key(),
            (COUNT - 1 - COUNT / 2) as u64
        );
        assert_eq!(*map.iter_rev().next().unwrap().key(), 0);
        for key in [0, COUNT / 2, COUNT - 1] {
            assert_eq!(
                map.get(hash(7), &(key as u64), &U64Semantics, &mut ())
                    .unwrap()
                    .entry
                    .map(|entry| *entry.value()),
                Some(key as u64 + 1)
            );
        }
    }

    #[test]
    fn every_point_insert_reserve_fault_preserves_source_root_and_inputs() {
        fn assert_faults(
            map: &OtpHamtMap<TrackedOwner, TrackedOwner>,
            route: MapKeyHash64,
            semantic: u64,
            policy: InsertPolicy,
            expected_stages: &[&'static str],
        ) {
            let source_root = map.root.as_ref().map(Arc::clone);
            let source_root_count = source_root.as_ref().map(Arc::strong_count);
            let source_entry_counts = tracked_entry_arc_counts(map);
            let assert_source_entries = || {
                assert_eq!(tracked_entry_arc_counts(map), source_entry_counts);
            };
            for (ordinal, expected_stage) in expected_stages.iter().enumerate() {
                let input_drops = Arc::new(AtomicUsize::new(0));
                let error = match map.insert_with_reserve_fault(
                    route,
                    tracked(10_000 + ordinal as u64, semantic, &input_drops),
                    tracked(20_000 + ordinal as u64, semantic, &input_drops),
                    policy,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                    ordinal,
                ) {
                    Err(error) => error,
                    Ok(_) => panic!("reserve ordinal {ordinal} must fail"),
                };
                assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
                assert!(matches!(
                    error.cause(),
                    OtpHamtError::Storage(stage) if stage == expected_stage
                ));
                let (_, key, value) = error.into_parts();
                assert_eq!(key.identity, 10_000 + ordinal as u64);
                assert_eq!(value.identity, 20_000 + ordinal as u64);
                assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
                drop((key, value));
                assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 2);
                match (&source_root, map.root.as_ref()) {
                    (Some(expected), Some(actual)) => {
                        assert!(Arc::ptr_eq(expected, actual));
                        assert_eq!(Arc::strong_count(expected), source_root_count.unwrap());
                    }
                    (None, None) => {}
                    _ => panic!("reserve failure changed source root presence"),
                }
                assert_source_entries();
            }

            let input_drops = Arc::new(AtomicUsize::new(0));
            let mutation = map
                .insert_with_reserve_fault(
                    route,
                    tracked(30_000, semantic, &input_drops),
                    tracked(40_000, semantic, &input_drops),
                    policy,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                    expected_stages.len(),
                )
                .expect("the first ordinal after every reserve seam must succeed");
            assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
            drop(mutation);
            assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 2);
            if let Some(source_root) = source_root {
                assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &source_root));
                assert_eq!(Arc::strong_count(&source_root), source_root_count.unwrap());
            } else {
                assert!(map.root.is_none());
            }
            assert_source_entries();
        }

        let source_drops = Arc::new(AtomicUsize::new(0));
        let empty = OtpHamtMap::new();
        assert_faults(
            &empty,
            hash(1),
            1,
            InsertPolicy::Put,
            &["point-insert first head"],
        );

        let head_bitmap = OtpHamtMap::new()
            .insert(
                hash(1),
                tracked(1, 1, &source_drops),
                tracked(101, 101, &source_drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
        assert_faults(
            &head_bitmap,
            hash(2),
            2,
            InsertPolicy::Put,
            &["point-insert head insertion"],
        );
        assert_faults(
            &head_bitmap,
            hash(1),
            1,
            InsertPolicy::Put,
            &["point-insert head path"],
        );
        assert_faults(
            &head_bitmap,
            hash(1),
            2,
            InsertPolicy::Put,
            &[
                "collision sequence leaf level",
                "collision sequence leaf entries",
                "point-insert head path",
            ],
        );

        let collision = head_bitmap
            .insert(
                hash(1),
                tracked(2, 2, &source_drops),
                tracked(102, 102, &source_drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
        assert_faults(
            &collision,
            hash(1),
            3,
            InsertPolicy::Put,
            &[
                "collision sequence insertion leaf",
                "point-insert head path",
            ],
        );
        assert_faults(
            &collision,
            hash(1),
            2,
            InsertPolicy::Put,
            &[
                "collision sequence replacement leaf",
                "point-insert head path",
            ],
        );

        let internal = head_bitmap
            .insert(
                hash(0x11),
                tracked(3, 3, &source_drops),
                tracked(103, 103, &source_drops),
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
        assert_faults(
            &internal,
            hash(0x21),
            4,
            InsertPolicy::Put,
            &["point-insert bitmap insertion", "point-insert head path"],
        );

        let mut array = OtpHamtMap::new();
        for route in 0..FANOUT as u64 {
            array = array
                .insert(
                    hash(route),
                    tracked(100 + route, route, &source_drops),
                    tracked(200 + route, route, &source_drops),
                    InsertPolicy::Put,
                    &TrackedSemantics,
                    &mut (),
                    &TrackedValueIdentity,
                )
                .unwrap()
                .map;
        }
        assert_faults(
            &array,
            hash(7),
            7,
            InsertPolicy::Put,
            &["point-insert array path"],
        );

        let mut deep_stages = vec!["point-insert split branch"];
        deep_stages.extend(core::iter::repeat_n("point-insert split route", LEVELS - 2));
        deep_stages.push("point-insert head path");
        assert_faults(
            &head_bitmap,
            hash(1_u64 << 60 | 1),
            9,
            InsertPolicy::Put,
            &deep_stages,
        );

        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
        drop((array, internal, collision, head_bitmap));
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 38);
    }

    #[test]
    fn low_nibbles_route_and_only_a_full_head_becomes_array16() {
        let mut map = OtpHamtMap::new();
        for key in 0..16 {
            map = map
                .insert(
                    hash(key),
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &U64Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        assert!(map.head_is_array());
        assert_eq!(
            map.iter().map(|entry| *entry.key()).collect::<Vec<_>>(),
            (0..16).collect::<Vec<_>>()
        );
        assert_eq!(
            map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>(),
            (0..16).rev().collect::<Vec<_>>()
        );
        let removed = map.remove(hash(7), &7, &U64Semantics, &mut ()).unwrap();
        assert_eq!(*removed.removed.unwrap().value(), 107);
        assert!(!removed.map.head_is_array());
    }

    #[test]
    fn physical_events_are_stable_across_clone_and_identical_path_copy() {
        let mut map = OtpHamtMap::new();
        for (route, key) in [(hash(0x10), 1), (hash(0x10), 2), (hash(0x20), 3)] {
            map = map
                .insert(
                    route,
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &U64Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        let root = map.root.as_ref().expect("test map root");
        let root_count = Arc::strong_count(root);
        let expected = physical_trace(&map);
        assert_eq!(Arc::strong_count(root), root_count);

        let cloned = map.clone();
        assert_eq!(Arc::strong_count(root), root_count + 1);
        assert_eq!(physical_trace(&cloned), expected);
        assert_eq!(Arc::strong_count(root), root_count + 1);
        drop(cloned);
        assert_eq!(Arc::strong_count(root), root_count);

        let copied = map
            .insert(
                hash(0x10),
                2,
                102,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
        assert!(Arc::ptr_eq(
            map.root.as_ref().expect("source root"),
            copied.root.as_ref().expect("copied root")
        ));
        assert_eq!(physical_trace(&copied), expected);
        assert_eq!(Arc::strong_count(root), root_count + 1);
        drop(copied);
        assert_eq!(Arc::strong_count(root), root_count);
    }

    #[test]
    fn physical_events_distinguish_opposite_collision_order() {
        struct CohortSemantics;
        impl KeySemantics<u64> for CohortSemantics {
            type Error = core::convert::Infallible;
            type Workspace = ();

            fn strict_eq(
                &self,
                left: &u64,
                right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                Ok(left == right)
            }

            fn compare(
                &self,
                _left: &u64,
                _right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                Ok(Ordering::Equal)
            }
        }

        let build = |keys: [u64; 2]| {
            let mut map = OtpHamtMap::new();
            for key in keys {
                map = map
                    .insert(
                        hash(7),
                        key,
                        key + 100,
                        InsertPolicy::Put,
                        &CohortSemantics,
                        &mut (),
                        &U64ValueIdentity,
                    )
                    .unwrap()
                    .map;
            }
            map
        };
        let forward = build([1, 2]);
        let opposite = build([2, 1]);
        assert_ne!(physical_trace(&forward), physical_trace(&opposite));
        assert_eq!(
            forward
                .physical_events()
                .filter_map(|event| match event {
                    OtpHamtPhysicalEvent::Entry(entry) => Some(*entry.key()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(
            opposite
                .physical_events()
                .filter_map(|event| match event {
                    OtpHamtPhysicalEvent::Entry(entry) => Some(*entry.key()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![2, 1]
        );
    }

    #[test]
    fn physical_events_mark_head_and_internal_shapes_with_balanced_boundaries() {
        assert_eq!(
            physical_trace(&OtpHamtMap::new()),
            vec![PhysicalTrace::Empty]
        );

        let bitmap = OtpHamtMap::new()
            .insert(
                hash(1),
                1,
                101,
                InsertPolicy::Put,
                &U64Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap()
            .map;
        assert!(matches!(
            physical_trace(&bitmap).first(),
            Some(PhysicalTrace::HeadBitmapStart(_))
        ));

        let mut array = OtpHamtMap::new();
        for key in 0..16 {
            array = array
                .insert(
                    hash(key),
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &U64Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        assert!(matches!(
            physical_trace(&array).first(),
            Some(PhysicalTrace::HeadArray16Start)
        ));

        let mut nested = OtpHamtMap::new();
        for (route, key) in [(hash(0x10), 1), (hash(0x20), 2)] {
            nested = nested
                .insert(
                    route,
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &U64Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        let trace = physical_trace(&nested);
        assert!(
            trace
                .iter()
                .any(|event| matches!(event, PhysicalTrace::BitmapStart(_)))
        );

        let mut boundaries = Vec::new();
        for event in trace {
            match event {
                PhysicalTrace::HeadBitmapStart(_) | PhysicalTrace::HeadArray16Start => {
                    boundaries.push(PhysicalTrace::HeadEnd)
                }
                PhysicalTrace::BitmapStart(_) => boundaries.push(PhysicalTrace::BitmapEnd),
                PhysicalTrace::CollisionStart(_, _) => boundaries.push(PhysicalTrace::CollisionEnd),
                PhysicalTrace::CollisionSequenceLeafStart(_)
                | PhysicalTrace::CollisionSequenceBranchStart(_) => {
                    boundaries.push(PhysicalTrace::CollisionSequenceEnd)
                }
                PhysicalTrace::HeadEnd
                | PhysicalTrace::BitmapEnd
                | PhysicalTrace::CollisionEnd
                | PhysicalTrace::CollisionSequenceEnd => {
                    assert_eq!(boundaries.pop(), Some(event))
                }
                PhysicalTrace::Empty | PhysicalTrace::Entry(_, _, _) => {}
            }
        }
        assert!(boundaries.is_empty());
    }

    #[test]
    fn deleting_a_sibling_keeps_a_lone_collision_below_its_route_node() {
        let collision_hash = hash(0x10);
        let sibling_hash = hash(0x20);
        let mut map = OtpHamtMap::new();
        for (route, key) in [(collision_hash, 1), (collision_hash, 2), (sibling_hash, 3)] {
            map = map
                .insert(
                    route,
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &U64Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }

        let map = map
            .remove(sibling_hash, &3, &U64Semantics, &mut ())
            .unwrap()
            .map;
        let Some(HeadNode::Bitmap(head)) = map.root.as_deref() else {
            panic!("test map must retain its bitmap head");
        };
        let [Child::Node(route)] = head.children.as_ref() else {
            panic!("lone collision must retain its route node");
        };
        let [Child::Collision(collision)] = route.children.as_ref() else {
            panic!("route node must retain the collision child");
        };
        assert_eq!(collision.entries.len(), 2);
        assert_eq!(
            map.iter().map(|entry| *entry.key()).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(
            map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>(),
            vec![2, 1]
        );
    }

    #[test]
    fn reverse_iteration_exactly_inverts_nested_physical_order() {
        let mut map = OtpHamtMap::new();
        for (route, key) in [
            (hash(0x10), 1),
            (hash(0x10), 2),
            (hash(0x20), 3),
            (hash(0x21), 4),
            (hash(0xf), 5),
        ] {
            map = map
                .insert(
                    route,
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &U64Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }

        let forward = map.iter().map(|entry| *entry.key()).collect::<Vec<_>>();
        let reverse = map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>();
        assert_eq!(reverse, forward.into_iter().rev().collect::<Vec<_>>());
    }

    #[test]
    fn inline_iterator_covers_the_deepest_route_without_spilling() {
        let mut map = OtpHamtMap::new();
        for key in [0, 1] {
            map = map
                .insert(
                    hash(0),
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &U64Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        for depth in 0..LEVELS {
            let key = depth as u64 + 2;
            let route = 1_u64 << (depth as u32 * BITS_PER_LEVEL);
            map = map
                .insert(
                    hash(route),
                    key,
                    key + 100,
                    InsertPolicy::Put,
                    &U64Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }

        let forward = map.iter().map(|entry| *entry.key()).collect::<Vec<_>>();
        let reverse = map.iter_rev().map(|entry| *entry.key()).collect::<Vec<_>>();
        assert_eq!(forward.len(), LEVELS + 2);
        assert_eq!(reverse, forward.into_iter().rev().collect::<Vec<_>>());

        let mut depth = 0;
        let mut max_depth = 0;
        for event in map.physical_events() {
            match event {
                OtpHamtPhysicalEvent::HeadBitmapStart { .. }
                | OtpHamtPhysicalEvent::HeadArray16Start { .. }
                | OtpHamtPhysicalEvent::BitmapStart { .. }
                | OtpHamtPhysicalEvent::CollisionStart { .. }
                | OtpHamtPhysicalEvent::CollisionSequenceLeafStart { .. }
                | OtpHamtPhysicalEvent::CollisionSequenceBranchStart { .. } => {
                    depth += 1;
                    max_depth = max_depth.max(depth);
                }
                OtpHamtPhysicalEvent::HeadEnd
                | OtpHamtPhysicalEvent::BitmapEnd
                | OtpHamtPhysicalEvent::CollisionEnd
                | OtpHamtPhysicalEvent::CollisionSequenceEnd => depth -= 1,
                OtpHamtPhysicalEvent::Empty | OtpHamtPhysicalEvent::Entry(_) => {}
            }
        }
        assert_eq!(depth, 0);
        assert_eq!(max_depth, ITER_STACK_CAPACITY + 1);
    }

    #[test]
    fn point_mutation_preserves_first_key_and_scans_complete_collision_run() {
        #[derive(Clone, Debug)]
        struct Key {
            exact: u8,
            cohort: u8,
        }
        struct Semantics;
        impl KeySemantics<Key> for Semantics {
            type Error = core::convert::Infallible;
            type Workspace = ();
            fn strict_eq(
                &self,
                left: &Key,
                right: &Key,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                Ok(left.exact == right.exact)
            }
            fn compare(
                &self,
                left: &Key,
                right: &Key,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                Ok(left.cohort.cmp(&right.cohort))
            }
        }
        let same_hash = hash(5);
        let first = Key {
            exact: 1,
            cohort: 0,
        };
        let middle = Key {
            exact: 2,
            cohort: 0,
        };
        let last = Key {
            exact: 3,
            cohort: 0,
        };
        let mut map = OtpHamtMap::new();
        for (key, value) in [(first.clone(), 10), (middle, 20), (last, 30)] {
            map = map
                .insert(
                    same_hash,
                    key,
                    value,
                    InsertPolicy::Put,
                    &Semantics,
                    &mut (),
                    &U64ValueIdentity,
                )
                .unwrap()
                .map;
        }
        let replacement = map
            .insert(
                same_hash,
                Key {
                    exact: 3,
                    cohort: 0,
                },
                99,
                InsertPolicy::Put,
                &Semantics,
                &mut (),
                &U64ValueIdentity,
            )
            .unwrap();
        assert!(!replacement.inserted);
        assert_eq!(replacement.previous.unwrap().key().exact, 3);
        assert_eq!(
            replacement
                .map
                .iter()
                .map(|entry| *entry.value())
                .collect::<Vec<_>>(),
            vec![10, 20, 99]
        );
        let removal = replacement
            .map
            .remove(
                same_hash,
                &Key {
                    exact: 2,
                    cohort: 0,
                },
                &Semantics,
                &mut (),
            )
            .unwrap();
        assert_eq!(removal.removed.unwrap().key().exact, 2);
        assert_eq!(
            removal
                .map
                .iter()
                .map(|entry| entry.key().exact)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(
            removal
                .map
                .iter_rev()
                .map(|entry| entry.key().exact)
                .collect::<Vec<_>>(),
            vec![3, 1]
        );
        assert_eq!(
            removal
                .map
                .get(
                    same_hash,
                    &Key {
                        exact: 3,
                        cohort: 0,
                    },
                    &Semantics,
                    &mut (),
                )
                .unwrap()
                .entry
                .map(|entry| entry.key().exact),
            Some(3)
        );
    }

    #[test]
    fn changed_value_replaces_the_whole_incoming_key_value_owner() {
        let drops = Arc::new(AtomicUsize::new(0));
        let old_key = tracked(1, 7, &drops);
        let old_value = tracked(10, 0, &drops);
        let map = OtpHamtMap::new()
            .insert(
                hash(5),
                old_key,
                old_value,
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap()
            .map;
        let incoming_key = tracked(2, 7, &drops);
        let incoming_value = tracked(20, 0, &drops);
        let replacement = map
            .insert(
                hash(5),
                incoming_key,
                incoming_value,
                InsertPolicy::Put,
                &TrackedSemantics,
                &mut (),
                &TrackedValueIdentity,
            )
            .unwrap();
        let entry = replacement.map.iter().next().unwrap();
        assert_eq!(entry.key().identity, 2);
        assert_eq!(entry.value().identity, 20);
        assert_eq!(replacement.previous.as_ref().unwrap().key().identity, 1);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
        drop(replacement);
        drop(map);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 4);
    }

    #[test]
    fn semantic_error_mid_collision_returns_inputs_and_leaves_source_exact() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum SemanticFailure {
            Armed,
        }
        impl fmt::Display for SemanticFailure {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("armed semantic failure")
            }
        }
        struct Semantics {
            calls: std::cell::Cell<usize>,
            fail_at: std::cell::Cell<Option<usize>>,
        }
        impl KeySemantics<TrackedOwner> for Semantics {
            type Error = SemanticFailure;
            type Workspace = ();
            fn strict_eq(
                &self,
                left: &TrackedOwner,
                right: &TrackedOwner,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                let call = self.calls.get();
                self.calls.set(call + 1);
                if self.fail_at.get() == Some(call) {
                    return Err(SemanticFailure::Armed);
                }
                Ok(left.semantic == right.semantic)
            }
            fn compare(
                &self,
                _left: &TrackedOwner,
                _right: &TrackedOwner,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                Ok(Ordering::Equal)
            }
        }
        struct Identity;
        impl ValueIdentity<TrackedOwner> for Identity {
            fn identical(&self, left: &TrackedOwner, right: &TrackedOwner) -> bool {
                left.identity == right.identity
            }
        }

        let semantics = Semantics {
            calls: std::cell::Cell::new(0),
            fail_at: std::cell::Cell::new(None),
        };
        let source_drops = Arc::new(AtomicUsize::new(0));
        let mut map = OtpHamtMap::new();
        for key in 1..=3 {
            map = map
                .insert(
                    hash(9),
                    tracked(key, key, &source_drops),
                    tracked(key + 100, key + 100, &source_drops),
                    InsertPolicy::Put,
                    &semantics,
                    &mut (),
                    &Identity,
                )
                .unwrap()
                .map;
        }
        let root = map.root.as_ref().unwrap().clone();
        semantics.calls.set(0);
        semantics.fail_at.set(Some(1));
        let input_drops = Arc::new(AtomicUsize::new(0));
        let error = match map.insert(
            hash(9),
            tracked(4, 4, &input_drops),
            tracked(104, 104, &input_drops),
            InsertPolicy::Put,
            &semantics,
            &mut (),
            &Identity,
        ) {
            Err(error) => error,
            Ok(_) => panic!("second collision comparison must be armed"),
        };
        assert!(matches!(
            error.cause(),
            OtpHamtError::Semantic(SemanticFailure::Armed)
        ));
        assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
        let (_, key, value) = error.into_parts();
        assert_eq!((key.identity, value.identity), (4, 104));
        assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 0);
        assert!(Arc::ptr_eq(map.root.as_ref().unwrap(), &root));
        assert_eq!(map.len(), 3);
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 0);
        drop((key, value));
        assert_eq!(input_drops.load(AtomicOrdering::SeqCst), 2);
        drop((root, map));
        assert_eq!(source_drops.load(AtomicOrdering::SeqCst), 6);
    }

    #[test]
    fn prepared_point_commit_makes_no_semantic_or_value_identity_calls() {
        struct ArmedSemantics<'a> {
            armed: &'a std::cell::Cell<bool>,
            calls: &'a std::cell::Cell<usize>,
        }

        impl KeySemantics<u64> for ArmedSemantics<'_> {
            type Error = Infallible;
            type Workspace = ();

            fn strict_eq(
                &self,
                left: &u64,
                right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<bool, Self::Error> {
                assert!(!self.armed.get(), "strict equality ran during commit");
                self.calls.set(self.calls.get() + 1);
                Ok(left == right)
            }

            fn compare(
                &self,
                left: &u64,
                right: &u64,
                _workspace: &mut Self::Workspace,
            ) -> Result<Ordering, Self::Error> {
                assert!(!self.armed.get(), "key comparison ran during commit");
                self.calls.set(self.calls.get() + 1);
                Ok(left.cmp(right))
            }
        }

        struct ArmedIdentity<'a> {
            armed: &'a std::cell::Cell<bool>,
            calls: &'a std::cell::Cell<usize>,
        }

        impl ValueIdentity<u64> for ArmedIdentity<'_> {
            fn identical(&self, left: &u64, right: &u64) -> bool {
                assert!(!self.armed.get(), "value identity ran during commit");
                self.calls.set(self.calls.get() + 1);
                left == right
            }
        }

        let mut map = OtpHamtMap::new();
        for key in 1..=3 {
            map = insert_u64(&map, hash(9), key, key + 100, InsertPolicy::Put)
                .unwrap()
                .map;
        }
        let armed = std::cell::Cell::new(false);
        let semantic_calls = std::cell::Cell::new(0);
        let identity_calls = std::cell::Cell::new(0);
        let semantics = ArmedSemantics {
            armed: &armed,
            calls: &semantic_calls,
        };
        let identity = ArmedIdentity {
            armed: &armed,
            calls: &identity_calls,
        };
        let mut control = InsertPrepareControl::default();
        let probe = probe_point_insert(
            &map,
            hash(9),
            &3,
            &999,
            InsertPolicy::Put,
            &semantics,
            &mut (),
            &identity,
        )
        .unwrap();
        assert!(semantic_calls.get() >= 3);
        assert_eq!(identity_calls.get(), 1);
        let PointInsertProbeResult::Change(probe) = probe else {
            panic!("changed value must prepare a replacement");
        };
        let incoming = Arc::new(Entry {
            hash: hash(9),
            key: 3,
            value: 999,
        });
        let change = prepare_point_insert_change::<_, _, Infallible>(
            &map,
            hash(9),
            probe,
            &incoming,
            &mut control,
        )
        .unwrap();
        drop(incoming);
        let semantic_calls_before_commit = semantic_calls.get();
        let identity_calls_before_commit = identity_calls.get();
        armed.set(true);
        let mutation = change.commit();
        assert_eq!(semantic_calls.get(), semantic_calls_before_commit);
        assert_eq!(identity_calls.get(), identity_calls_before_commit);
        assert_eq!(
            mutation
                .map
                .iter()
                .map(|entry| (*entry.key(), *entry.value()))
                .collect::<Vec<_>>(),
            vec![(1, 101), (2, 102), (3, 999)]
        );
    }

    #[test]
    fn fixed_hash_stream_is_reproducible_and_axis_sensitive() {
        let first = MapKeyHash64::hash(&("map", 17_u64, [1_u8, 2, 3]));
        let second = MapKeyHash64::hash(&("map", 17_u64, [1_u8, 2, 3]));
        let changed = MapKeyHash64::hash(&("map", 18_u64, [1_u8, 2, 3]));
        assert_eq!(first, second);
        assert_ne!(first, changed);
    }
}
