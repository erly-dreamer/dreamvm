//! Feature-gated counters for physical term storage and ownership work.
//!
//! Counters are caller-thread local, saturating, and retain no term values,
//! addresses, or VM identity. A measurement owner must take them on each
//! observed thread before that thread exits, then merge the stopped snapshots.

use std::cell::{Cell, RefCell};

use crate::tagged::{Boxed, Tag};

/// Boxed payload families tracked at allocation and graph-copy boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BoxedTermKind {
    /// Arbitrary-precision integer.
    BigInt,
    /// IEEE 754 floating-point value.
    Float,
    /// Ordinary reference identity.
    Ref,
    /// Reference identity carrying an opaque compiled payload.
    MagicRef,
    /// Closure and captured environment.
    Fun,
    /// Port identity.
    Port,
    /// Type-erased Rust resource handle.
    Resource,
    /// Process identity.
    Pid,
    /// Tuple slots.
    Tuple,
    /// Sorted flat map.
    FlatMap,
    /// Persistent HAMT map root.
    HamtMap,
    /// Whole-byte binary window.
    Binary,
    /// Sub-byte bitstring window.
    BitBinary,
    /// Binary match cursor.
    MatchContext,
    /// OTP native-record value.
    NativeRecord,
}

impl BoxedTermKind {
    /// Number of boxed families in the observation schema.
    pub const COUNT: usize = 15;

    /// Every boxed family, in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::BigInt,
        Self::Float,
        Self::Ref,
        Self::MagicRef,
        Self::Fun,
        Self::Port,
        Self::Resource,
        Self::Pid,
        Self::Tuple,
        Self::FlatMap,
        Self::HamtMap,
        Self::Binary,
        Self::BitBinary,
        Self::MatchContext,
        Self::NativeRecord,
    ];

    /// Stable field name used by maintainer packets.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::BigInt => "bigint",
            Self::Float => "float",
            Self::Ref => "ref",
            Self::MagicRef => "magic_ref",
            Self::Fun => "fun",
            Self::Port => "port",
            Self::Resource => "resource",
            Self::Pid => "pid",
            Self::Tuple => "tuple",
            Self::FlatMap => "flat_map",
            Self::HamtMap => "hamt_map",
            Self::Binary => "binary",
            Self::BitBinary => "bit_binary",
            Self::MatchContext => "match_context",
            Self::NativeRecord => "native_record",
        }
    }

    /// Stable array index used by observation snapshots.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Physical storage selected for a newly allocated cons cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TermConsStorage {
    /// Independently owned `Box<ConsCell>`.
    OwnedBox,
    /// Caller-thread slab-pool cell.
    ThreadLocalPool,
    /// Process-region bump allocation.
    ProcessRegion,
    /// Heap-independent atomic `Arc<ConsCell>`.
    SharedArc,
}

impl TermConsStorage {
    /// Number of cons-storage classes in the observation schema.
    pub const COUNT: usize = 4;

    /// Every cons-storage class, in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::OwnedBox,
        Self::ThreadLocalPool,
        Self::ProcessRegion,
        Self::SharedArc,
    ];

    /// Stable field name used by maintainer packets.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::OwnedBox => "owned_box",
            Self::ThreadLocalPool => "thread_local_pool",
            Self::ProcessRegion => "process_region",
            Self::SharedArc => "shared_arc",
        }
    }

    /// Stable array index used by observation snapshots.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Physical action performed by one root [`crate::Term::clone`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TermCloneAction {
    /// Copy an immediate tagged word.
    ImmediateWordCopy,
    /// Rebuild an independently owned graph.
    StructuralGraphCopy,
    /// Copy a process-region cons word with no ownership operation.
    RegionConsWordCopy,
    /// Increment a shared cons cell's atomic `Arc` strong count.
    SharedConsArcRetain,
    /// Increment a process-local box's non-atomic `Rc` strong count.
    LocalBoxRcRetain,
    /// Increment a detached box's atomic `Arc` strong count.
    SharedBoxArcRetain,
}

impl TermCloneAction {
    /// Number of clone-action classes in the observation schema.
    pub const COUNT: usize = 6;

    /// Every clone action, in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::ImmediateWordCopy,
        Self::StructuralGraphCopy,
        Self::RegionConsWordCopy,
        Self::SharedConsArcRetain,
        Self::LocalBoxRcRetain,
        Self::SharedBoxArcRetain,
    ];

    /// Stable field name used by maintainer packets.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ImmediateWordCopy => "immediate_word_copy",
            Self::StructuralGraphCopy => "structural_graph_copy",
            Self::RegionConsWordCopy => "region_cons_word_copy",
            Self::SharedConsArcRetain => "shared_cons_arc_retain",
            Self::LocalBoxRcRetain => "local_box_rc_retain",
            Self::SharedBoxArcRetain => "shared_box_arc_retain",
        }
    }

    /// Stable array index used by observation snapshots.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Physical action performed when one owned term word is released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TermDropAction {
    /// An immediate owns no storage.
    ImmediateNoop,
    /// A process region, rather than this word, owns the cons cell.
    RegionConsNoop,
    /// Release one shared cons cell atomic `Arc` owner.
    SharedConsArcRelease,
    /// Release one independently owned `Box<ConsCell>`.
    OwnedConsBoxRelease,
    /// Recycle one slab-pool cons cell on its allocating thread.
    PoolConsLocalRecycle,
    /// Enqueue a cons cell for its still-live allocating thread.
    PoolConsRemoteEnqueue,
    /// Release a cell after its allocating thread exited while its slab stays live.
    PoolConsOrphanAtomicRelease,
    /// Release the last orphaned cell and reclaim its retired slab.
    PoolConsOrphanFinalReclaim,
    /// Leak a cell whose allocating slab is absent from the ownership registry.
    PoolConsUnregisteredLeak,
    /// Release one process-local boxed non-atomic `Rc` owner.
    LocalBoxRcRelease,
    /// Release one detached boxed atomic `Arc` owner.
    SharedBoxArcRelease,
    /// Release one independently owned boxed payload.
    OwnedBoxRelease,
}

impl TermDropAction {
    /// Number of drop-action classes in the observation schema.
    pub const COUNT: usize = 12;

    /// Every drop action, in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::ImmediateNoop,
        Self::RegionConsNoop,
        Self::SharedConsArcRelease,
        Self::OwnedConsBoxRelease,
        Self::PoolConsLocalRecycle,
        Self::PoolConsRemoteEnqueue,
        Self::PoolConsOrphanAtomicRelease,
        Self::PoolConsOrphanFinalReclaim,
        Self::PoolConsUnregisteredLeak,
        Self::LocalBoxRcRelease,
        Self::SharedBoxArcRelease,
        Self::OwnedBoxRelease,
    ];

    /// Stable field name used by maintainer packets.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ImmediateNoop => "immediate_noop",
            Self::RegionConsNoop => "region_cons_noop",
            Self::SharedConsArcRelease => "shared_cons_arc_release",
            Self::OwnedConsBoxRelease => "owned_cons_box_release",
            Self::PoolConsLocalRecycle => "pool_cons_local_recycle",
            Self::PoolConsRemoteEnqueue => "pool_cons_remote_enqueue",
            Self::PoolConsOrphanAtomicRelease => "pool_cons_orphan_atomic_release",
            Self::PoolConsOrphanFinalReclaim => "pool_cons_orphan_final_reclaim",
            Self::PoolConsUnregisteredLeak => "pool_cons_unregistered_leak",
            Self::LocalBoxRcRelease => "local_box_rc_release",
            Self::SharedBoxArcRelease => "shared_box_arc_release",
            Self::OwnedBoxRelease => "owned_box_release",
        }
    }

    /// Stable array index used by observation snapshots.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Logical destination requested by one heap-backed [`crate::Term::copy_into`]
/// call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TermCopyRequest {
    /// Use the process arena currently installed on the caller thread.
    Current,
    /// Use one explicitly borrowed process region.
    ExplicitProcessRegion,
    /// Heap-independent detached storage.
    OffHeap,
}

impl TermCopyRequest {
    /// Number of logical request classes in the observation schema.
    pub const COUNT: usize = 3;

    /// Every logical request class, in stable report order.
    pub const ALL: [Self; Self::COUNT] =
        [Self::Current, Self::ExplicitProcessRegion, Self::OffHeap];

    /// Stable field name used by maintainer packets.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::ExplicitProcessRegion => "explicit_process_region",
            Self::OffHeap => "off_heap",
        }
    }

    /// Stable array index used by observation snapshots.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Representation and allocation policy selected for one heap-backed graph-copy
/// root.
///
/// This classification is not a physical-allocation tally. A process-arena
/// graph can combine region-backed cons cells with process-local `Rc` boxes,
/// and a boxed-only graph can use no bump-region cons cells at all. The allocation
/// counters in [`TermStorageObservationSnapshot`] are the physical authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TermCopyMode {
    /// Use independently owned boxes or cells for this representation shape.
    IndependentOwned,
    /// Use the process-arena policy: region cons cells and local `Rc` boxes.
    ProcessArena,
    /// `Arena::current()` had no installed process region, producing the
    /// arena representation's mixed local-box and shared-cons fallback.
    ArenaFallback,
    /// Use detached atomic `Arc` ownership.
    SharedOffHeap,
}

impl TermCopyMode {
    /// Number of graph-copy modes in the observation schema.
    pub const COUNT: usize = 4;

    /// Every graph-copy mode, in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::IndependentOwned,
        Self::ProcessArena,
        Self::ArenaFallback,
        Self::SharedOffHeap,
    ];

    /// Stable field name used by maintainer packets.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::IndependentOwned => "independent_owned",
            Self::ProcessArena => "process_arena",
            Self::ArenaFallback => "arena_fallback",
            Self::SharedOffHeap => "shared_off_heap",
        }
    }

    /// Stable array index used by observation snapshots.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Exact caller-thread counts for physical term work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TermStorageObservationSnapshot {
    /// Boxed outer allocations by payload family.
    pub boxed_allocations: [u64; BoxedTermKind::COUNT],
    /// Boxed allocations backed by a sole-owner `Box`.
    pub boxed_owned_allocations: u64,
    /// Boxed allocations backed by process-local `Rc` ownership.
    pub boxed_local_rc_allocations: u64,
    /// Boxed allocations backed by cross-thread `Arc` ownership.
    pub boxed_shared_arc_allocations: u64,
    /// Cons allocations by physical storage class.
    pub cons_allocations: [u64; TermConsStorage::COUNT],
    /// Root clone calls by physical action.
    pub clone_actions: [u64; TermCloneAction::COUNT],
    /// Released term words by physical action.
    pub drop_actions: [u64; TermDropAction::COUNT],
    /// Heap-backed graph-copy roots by logical destination request.
    pub graph_copy_requests: [u64; TermCopyRequest::COUNT],
    /// Heap-backed graph-copy roots by representation and allocation policy.
    pub graph_copy_modes: [u64; TermCopyMode::COUNT],
    /// Immediate `copy_into` roots that bypass destination setup.
    pub immediate_copy_roots: u64,
    /// Immediate words visited while structurally rebuilding graphs.
    pub copied_immediate_words: u64,
    /// Cons cells visited while structurally rebuilding graphs.
    pub copied_cons_cells: u64,
    /// Boxed cells visited while structurally rebuilding graphs, by family.
    pub copied_boxed_cells: [u64; BoxedTermKind::COUNT],
    /// Immediate roots passed through [`crate::OffHeapTerm::detach`].
    pub immediate_detach_roots: u64,
    /// Heap-backed roots passed through [`crate::OffHeapTerm::detach`].
    pub heap_detach_roots: u64,
    /// Heap-backed graph copies requested into detached storage.
    ///
    /// This is the current detached-graph build boundary. DREAM does not yet
    /// have a contiguous fragment header or builder object.
    pub detached_graph_builds: u64,
    /// Tagged words visited while building detached graphs.
    pub detached_graph_copied_words: u64,
    /// Refcounted binary backing retains performed by detached graph copies.
    ///
    /// These are exact candidate entries for a future external manifest, not
    /// a claim that the current representation has such a manifest.
    pub detached_refc_binary_retain_actions: u64,
    /// Retained binary backing bytes beyond copied logical value bytes.
    ///
    /// This is occurrence-weighted. Shared roots reached by distinct copied
    /// term occurrences contribute once per physical retain action.
    pub detached_refc_binary_slack_bytes: u64,
}

impl TermStorageObservationSnapshot {
    /// Merge another stopped caller-thread snapshot with saturation.
    pub fn merge_from(&mut self, other: Self) {
        merge_arrays(&mut self.boxed_allocations, other.boxed_allocations);
        saturating_add(
            &mut self.boxed_owned_allocations,
            other.boxed_owned_allocations,
        );
        saturating_add(
            &mut self.boxed_local_rc_allocations,
            other.boxed_local_rc_allocations,
        );
        saturating_add(
            &mut self.boxed_shared_arc_allocations,
            other.boxed_shared_arc_allocations,
        );
        merge_arrays(&mut self.cons_allocations, other.cons_allocations);
        merge_arrays(&mut self.clone_actions, other.clone_actions);
        merge_arrays(&mut self.drop_actions, other.drop_actions);
        merge_arrays(&mut self.graph_copy_requests, other.graph_copy_requests);
        merge_arrays(&mut self.graph_copy_modes, other.graph_copy_modes);
        saturating_add(&mut self.immediate_copy_roots, other.immediate_copy_roots);
        saturating_add(
            &mut self.copied_immediate_words,
            other.copied_immediate_words,
        );
        saturating_add(&mut self.copied_cons_cells, other.copied_cons_cells);
        merge_arrays(&mut self.copied_boxed_cells, other.copied_boxed_cells);
        saturating_add(
            &mut self.immediate_detach_roots,
            other.immediate_detach_roots,
        );
        saturating_add(&mut self.heap_detach_roots, other.heap_detach_roots);
        saturating_add(&mut self.detached_graph_builds, other.detached_graph_builds);
        saturating_add(
            &mut self.detached_graph_copied_words,
            other.detached_graph_copied_words,
        );
        saturating_add(
            &mut self.detached_refc_binary_retain_actions,
            other.detached_refc_binary_retain_actions,
        );
        saturating_add(
            &mut self.detached_refc_binary_slack_bytes,
            other.detached_refc_binary_slack_bytes,
        );
    }
}

thread_local! {
    static TERM_STORAGE_OBSERVATION: RefCell<TermStorageObservationSnapshot> =
        RefCell::new(TermStorageObservationSnapshot::default());
    static COPY_INTO_DEPTH: Cell<u32> = const { Cell::new(0) };
    static DETACHED_GRAPH_COPY_DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub(crate) struct CopyIntoObservationGuard {
    detached: bool,
}

impl CopyIntoObservationGuard {
    pub(crate) fn enter(request: TermCopyRequest, mode: TermCopyMode) -> Self {
        let detached = request == TermCopyRequest::OffHeap;
        update(|counts| {
            increment(&mut counts.graph_copy_requests[request.index()]);
            increment(&mut counts.graph_copy_modes[mode.index()]);
            if detached {
                increment(&mut counts.detached_graph_builds);
            }
        });
        COPY_INTO_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        if detached {
            DETACHED_GRAPH_COPY_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        }
        Self { detached }
    }
}

impl Drop for CopyIntoObservationGuard {
    fn drop(&mut self) {
        COPY_INTO_DEPTH.with(|depth| {
            let current = depth.get();
            debug_assert!(current > 0, "copy observation depth underflow");
            depth.set(current.saturating_sub(1));
        });
        if self.detached {
            DETACHED_GRAPH_COPY_DEPTH.with(|depth| {
                let current = depth.get();
                debug_assert!(current > 0, "detached-copy observation depth underflow");
                depth.set(current.saturating_sub(1));
            });
        }
    }
}

pub(crate) enum BoxedStorage {
    #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
    Owned,
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    LocalRc,
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    SharedArc,
}

pub(crate) fn boxed_kind(value: &Boxed) -> BoxedTermKind {
    match value {
        Boxed::BigInt(_) => BoxedTermKind::BigInt,
        Boxed::Float(_) => BoxedTermKind::Float,
        Boxed::Ref(_) => BoxedTermKind::Ref,
        Boxed::MagicRef(_) => BoxedTermKind::MagicRef,
        Boxed::Fun(_) => BoxedTermKind::Fun,
        Boxed::Port(_) => BoxedTermKind::Port,
        Boxed::Resource(_) => BoxedTermKind::Resource,
        Boxed::Pid(_) => BoxedTermKind::Pid,
        Boxed::Tuple(_) => BoxedTermKind::Tuple,
        Boxed::Map(_) => BoxedTermKind::FlatMap,
        Boxed::HamtMap(_) => BoxedTermKind::HamtMap,
        Boxed::Binary(_) => BoxedTermKind::Binary,
        Boxed::BitBinary(_) => BoxedTermKind::BitBinary,
        Boxed::MatchContext(_) => BoxedTermKind::MatchContext,
        Boxed::NativeRecord(_) => BoxedTermKind::NativeRecord,
    }
}

pub(crate) fn record_boxed_allocation(value: &Boxed, storage: BoxedStorage) {
    let kind = boxed_kind(value);
    update(|counts| {
        increment(&mut counts.boxed_allocations[kind.index()]);
        match storage {
            #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
            BoxedStorage::Owned => increment(&mut counts.boxed_owned_allocations),
            #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
            BoxedStorage::LocalRc => increment(&mut counts.boxed_local_rc_allocations),
            #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
            BoxedStorage::SharedArc => increment(&mut counts.boxed_shared_arc_allocations),
        }
    });
}

pub(crate) fn record_cons_allocation(storage: TermConsStorage) {
    update(|counts| increment(&mut counts.cons_allocations[storage.index()]));
}

pub(crate) fn record_clone_action(action: TermCloneAction) {
    update(|counts| increment(&mut counts.clone_actions[action.index()]));
}

#[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
pub(crate) fn record_structural_clone_root() {
    if COPY_INTO_DEPTH.with(Cell::get) == 0 {
        record_clone_action(TermCloneAction::StructuralGraphCopy);
    }
}

pub(crate) fn record_drop_action(action: TermDropAction) {
    update(|counts| increment(&mut counts.drop_actions[action.index()]));
}

pub(crate) fn record_immediate_copy_root() {
    update(|counts| increment(&mut counts.immediate_copy_roots));
}

pub(crate) fn record_copied_word(tag: Tag, boxed: Option<&Boxed>) {
    let detached = DETACHED_GRAPH_COPY_DEPTH.with(Cell::get) > 0;
    update(|counts| {
        if detached {
            increment(&mut counts.detached_graph_copied_words);
        }

        match tag {
            Tag::Cons => increment(&mut counts.copied_cons_cells),
            Tag::Boxed => {
                let boxed = boxed.expect("boxed copy visit carries payload");
                let kind = boxed_kind(boxed);
                increment(&mut counts.copied_boxed_cells[kind.index()]);
                if detached && let Some((retained, logical)) = refc_binary_profile(boxed) {
                    increment(&mut counts.detached_refc_binary_retain_actions);
                    saturating_add(
                        &mut counts.detached_refc_binary_slack_bytes,
                        usize_to_u64(retained.saturating_sub(logical)),
                    );
                }
            }
            Tag::Small(_) | Tag::Atom(_) | Tag::Nil | Tag::NonValue => {
                increment(&mut counts.copied_immediate_words);
            }
        }
    });
}

fn refc_binary_profile(value: &Boxed) -> Option<(usize, usize)> {
    match value {
        Boxed::Binary(binary) => Some((binary.refc_info()?.size, binary.as_slice().len())),
        Boxed::BitBinary(binary) => Some((
            binary.refc_info()?.size,
            usize::try_from(binary.bit_len().div_ceil(8)).unwrap_or(usize::MAX),
        )),
        _ => None,
    }
}

pub(crate) fn record_detach_root(heap_backed: bool) {
    update(|counts| {
        if heap_backed {
            increment(&mut counts.heap_detach_roots);
        } else {
            increment(&mut counts.immediate_detach_roots);
        }
    });
}

/// Reset term-storage observation for the calling thread.
pub fn reset_term_storage_observation() {
    TERM_STORAGE_OBSERVATION.with(|cell| {
        *cell.borrow_mut() = TermStorageObservationSnapshot::default();
    });
}

/// Take and reset term-storage observation for the calling thread.
///
/// Other threads have independent counters and are unaffected.
pub fn take_term_storage_observation() -> TermStorageObservationSnapshot {
    TERM_STORAGE_OBSERVATION.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

fn update(f: impl FnOnce(&mut TermStorageObservationSnapshot)) {
    TERM_STORAGE_OBSERVATION.with(|cell| f(&mut cell.borrow_mut()));
}

fn increment(value: &mut u64) {
    *value = value.saturating_add(1);
}

fn saturating_add(value: &mut u64, other: u64) {
    *value = value.saturating_add(other);
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn merge_arrays<const N: usize>(left: &mut [u64; N], right: [u64; N]) {
    for (left, right) in left.iter_mut().zip(right) {
        saturating_add(left, right);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::Any;
    use std::sync::Arc;

    use crate::{
        Arena, AtomIndex, BinaryMatchContext, ErasedResource, FunClosure, FunKind, MagicPayload,
        NativeRecord, OffHeapTerm, Pid, Port, Ref, ResourceRef, Term,
    };

    struct ObservationResource;

    impl ErasedResource for ObservationResource {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn atom(name: &str) -> AtomIndex {
        AtomIndex::pack(name.parse().expect("valid observation atom"), 0, 0)
    }

    fn sample(scale: u64) -> TermStorageObservationSnapshot {
        TermStorageObservationSnapshot {
            boxed_allocations: [scale; BoxedTermKind::COUNT],
            boxed_owned_allocations: scale,
            boxed_local_rc_allocations: scale,
            boxed_shared_arc_allocations: scale,
            cons_allocations: [scale; TermConsStorage::COUNT],
            clone_actions: [scale; TermCloneAction::COUNT],
            drop_actions: [scale; TermDropAction::COUNT],
            graph_copy_requests: [scale; TermCopyRequest::COUNT],
            graph_copy_modes: [scale; TermCopyMode::COUNT],
            immediate_copy_roots: scale,
            copied_immediate_words: scale,
            copied_cons_cells: scale,
            copied_boxed_cells: [scale; BoxedTermKind::COUNT],
            immediate_detach_roots: scale,
            heap_detach_roots: scale,
            detached_graph_builds: scale,
            detached_graph_copied_words: scale,
            detached_refc_binary_retain_actions: scale,
            detached_refc_binary_slack_bytes: scale,
        }
    }

    #[test]
    fn stopped_snapshots_merge_fieldwise_and_saturate() {
        let mut merged = sample(1);
        merged.merge_from(sample(2));
        assert_eq!(merged, sample(3));

        let mut saturated = sample(u64::MAX);
        saturated.merge_from(sample(1));
        assert_eq!(saturated, sample(u64::MAX));
    }

    #[test]
    fn take_resets_only_the_calling_thread() {
        reset_term_storage_observation();
        record_cons_allocation(TermConsStorage::ProcessRegion);
        record_clone_action(TermCloneAction::LocalBoxRcRetain);

        let snapshot = take_term_storage_observation();
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::ProcessRegion.index()],
            1
        );
        assert_eq!(
            snapshot.clone_actions[TermCloneAction::LocalBoxRcRetain.index()],
            1
        );
        assert_eq!(
            take_term_storage_observation(),
            TermStorageObservationSnapshot::default()
        );
    }

    #[test]
    fn stable_names_cover_every_public_boxed_class() {
        assert_eq!(BoxedTermKind::ALL.len(), BoxedTermKind::COUNT);
        assert!(
            BoxedTermKind::ALL
                .into_iter()
                .all(|kind| !kind.name().is_empty())
        );
        assert_eq!(TermConsStorage::ALL.len(), TermConsStorage::COUNT);
        assert_eq!(TermCloneAction::ALL.len(), TermCloneAction::COUNT);
        assert_eq!(TermDropAction::ALL.len(), TermDropAction::COUNT);
        assert_eq!(TermCopyRequest::ALL.len(), TermCopyRequest::COUNT);
        assert_eq!(TermCopyMode::ALL.len(), TermCopyMode::COUNT);
    }

    #[test]
    fn boxed_constructors_map_once_to_every_outer_family() {
        let node = "observer@dreamvm.test"
            .parse::<erly_symbols::Atom>()
            .expect("valid node atom");
        let pid = Pid::external(erly_symbols::Pid::new(node.clone(), 1, 0, 3));
        let port = Port::external(erly_symbols::Port::new(node.clone(), 2, 3));
        let reference =
            Ref::external(erly_symbols::Ref::new(node, 3, &[7, 0, 0]).expect("valid reference"));
        let resource: Arc<dyn ErasedResource> = Arc::new(ObservationResource);

        reset_term_storage_observation();
        let terms = vec![
            Term::bigint(num_bigint::BigInt::from(i128::MAX)),
            Term::float(1.5),
            Term::reference(reference.clone()),
            Term::magic_reference(reference, MagicPayload::new(Arc::new(7_u64))),
            Term::fun(FunClosure {
                module: atom("observer"),
                function: atom("fun"),
                arity: 0,
                fun_label: 0,
                env: Vec::new(),
                index: 0,
                old_index: 0,
                old_uniq: 0,
                new_uniq: None,
                kind: FunKind::Local,
                creator: None,
            }),
            Term::port(port),
            Term::resource(ResourceRef::from_erased(resource, "observer::Resource")),
            Term::pid(pid),
            Term::tuple(Vec::new()),
            Term::map_from_pairs(vec![(Term::int(1), Term::int(2))]),
            Term::hamt_map(std::iter::once((Term::int(1), Term::int(2))).collect()),
            Term::binary(vec![1, 2, 3]),
            Term::bitstring(Arc::from([0b1010_0000_u8].as_slice()), 0, 3),
            Term::match_context(BinaryMatchContext::from_bytes(Arc::from([1_u8, 2, 3]))),
            Term::native_record(NativeRecord {
                module: atom("observer"),
                name: atom("record"),
                is_exported: false,
                fields: Vec::new(),
            }),
        ];

        let snapshot = take_term_storage_observation();
        assert_eq!(terms.len(), BoxedTermKind::COUNT);
        for kind in BoxedTermKind::ALL {
            assert_eq!(
                snapshot.boxed_allocations[kind.index()],
                1,
                "{} constructor must record its outer family once",
                kind.name()
            );
        }
        drop(terms);
    }

    #[test]
    fn consuming_immediate_projection_records_the_release_noop() {
        reset_term_storage_observation();
        drop(Term::int(7).into_repr_owned());

        let snapshot = take_term_storage_observation();
        assert_eq!(
            snapshot.drop_actions[TermDropAction::ImmediateNoop.index()],
            1
        );
    }

    #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
    #[test]
    fn independent_copies_report_requests_and_modes_separately() {
        let value = Term::cons(Term::tuple2(Term::int(1), Term::int(2)), Term::nil());
        reset_term_storage_observation();

        let copied = value.copy_into(&mut Arena::current());
        let detached = OffHeapTerm::detach(&value);
        let immediate_copy = Term::int(3).copy_into(&mut Arena::off_heap());
        let immediate_detach = OffHeapTerm::detach(&Term::int(4));

        let snapshot = take_term_storage_observation();
        let tuple = BoxedTermKind::Tuple.index();
        assert_eq!(snapshot.boxed_allocations[tuple], 2);
        assert_eq!(snapshot.boxed_owned_allocations, 2);
        assert_eq!(
            snapshot.graph_copy_requests[TermCopyRequest::Current.index()],
            1
        );
        assert_eq!(
            snapshot.graph_copy_requests[TermCopyRequest::OffHeap.index()],
            1
        );
        assert_eq!(
            snapshot.graph_copy_modes[TermCopyMode::IndependentOwned.index()],
            2
        );
        assert_eq!(snapshot.immediate_copy_roots, 1);
        assert_eq!(snapshot.copied_cons_cells, 2);
        assert_eq!(snapshot.copied_boxed_cells[tuple], 2);
        assert_eq!(snapshot.copied_immediate_words, 6);
        assert_eq!(snapshot.heap_detach_roots, 1);
        assert_eq!(snapshot.immediate_detach_roots, 1);

        #[cfg(feature = "safe-cons-box")]
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::OwnedBox.index()],
            2
        );
        #[cfg(all(not(feature = "safe-cons-box"), not(feature = "unsafe-arena")))]
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::ThreadLocalPool.index()],
            2
        );

        drop(immediate_detach);
        drop(immediate_copy);
        drop(detached);
        drop(copied);
        drop(value);
    }

    #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
    #[test]
    fn independent_clone_and_consuming_projection_release_outer_owners() {
        let value = Term::tuple2(Term::int(1), Term::int(2));
        reset_term_storage_observation();

        let cloned = value.clone();
        drop(cloned);
        drop(value.into_repr_owned());

        let snapshot = take_term_storage_observation();
        assert_eq!(
            snapshot.clone_actions[TermCloneAction::StructuralGraphCopy.index()],
            1
        );
        assert_eq!(
            snapshot.drop_actions[TermDropAction::OwnedBoxRelease.index()],
            2
        );
    }

    #[test]
    fn detached_graph_observation_counts_only_physical_off_heap_copy_work() {
        let root = Term::binary(vec![0x5a; 256]);
        let window = root
            .binary_subrange(64, 128)
            .expect("large checked subrange");
        let source = Term::tuple2(window, Term::int(7));
        reset_term_storage_observation();

        let process_local = source.copy_into(&mut Arena::current());
        let detached = OffHeapTerm::detach(&source);
        let immediate = OffHeapTerm::detach(&Term::int(9));

        let snapshot = take_term_storage_observation();
        assert_eq!(snapshot.detached_graph_builds, 1);
        assert_eq!(snapshot.detached_graph_copied_words, 3);
        assert_eq!(snapshot.detached_refc_binary_retain_actions, 1);
        assert_eq!(snapshot.detached_refc_binary_slack_bytes, 128);
        assert_eq!(
            snapshot.graph_copy_requests[TermCopyRequest::OffHeap.index()],
            snapshot.detached_graph_builds,
            "each current detached build is one off-heap graph-copy request"
        );
        assert_eq!(snapshot.immediate_detach_roots, 1);

        drop(immediate);
        drop(detached);
        drop(process_local);
        drop(source);
        drop(root);
    }

    #[cfg(feature = "safe-cons-box")]
    #[test]
    fn safe_cons_box_release_is_not_reported_as_pool_recycling() {
        reset_term_storage_observation();
        drop(Term::cons(Term::int(1), Term::nil()).into_repr_owned());

        let snapshot = take_term_storage_observation();
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::OwnedBox.index()],
            1
        );
        assert_eq!(
            snapshot.drop_actions[TermDropAction::OwnedConsBoxRelease.index()],
            1
        );
        assert_eq!(
            snapshot.drop_actions[TermDropAction::PoolConsLocalRecycle.index()],
            0
        );
    }

    #[cfg(all(feature = "safe-cons-box", feature = "unsafe-arena"))]
    #[test]
    #[allow(unsafe_code)]
    fn combined_feature_keeps_explicit_region_requests_on_owned_storage() {
        let source = Term::cons(Term::int(1), Term::nil());
        let mut region = crate::arena_kernel::Region::new();
        reset_term_storage_observation();

        let copied = {
            // SAFETY: the combined feature deliberately ignores the borrowed
            // region and returns an independently owned graph.
            let mut arena = unsafe { Arena::for_region(&mut region) };
            source.copy_into(&mut arena)
        };

        let snapshot = take_term_storage_observation();
        assert_eq!(
            snapshot.graph_copy_requests[TermCopyRequest::ExplicitProcessRegion.index()],
            1
        );
        assert_eq!(
            snapshot.graph_copy_modes[TermCopyMode::IndependentOwned.index()],
            1
        );
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::OwnedBox.index()],
            1
        );
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::ProcessRegion.index()],
            0
        );
        assert_eq!(region.len(), 0);

        drop(copied);
        drop(source);
    }

    #[cfg(all(not(feature = "safe-cons-box"), not(feature = "unsafe-arena")))]
    #[test]
    fn slab_pool_reports_local_and_remote_recycling() {
        reset_term_storage_observation();
        drop(Term::cons(Term::int(1), Term::nil()).into_repr_owned());
        let local = take_term_storage_observation();
        assert_eq!(
            local.cons_allocations[TermConsStorage::ThreadLocalPool.index()],
            1
        );
        assert_eq!(
            local.drop_actions[TermDropAction::PoolConsLocalRecycle.index()],
            1
        );

        let source = Term::cons(Term::int(2), Term::nil());
        let detached = OffHeapTerm::detach(&source);
        let remote = std::thread::spawn(move || {
            reset_term_storage_observation();
            drop(detached);
            take_term_storage_observation()
        })
        .join()
        .expect("remote cons drop");
        assert_eq!(
            remote.drop_actions[TermDropAction::PoolConsRemoteEnqueue.index()],
            1
        );
        drop(source);

        let orphan = std::thread::spawn(|| {
            let source = Term::cons(Term::int(3), Term::nil());
            let detached = OffHeapTerm::detach(&source);
            drop(source);
            detached
        })
        .join()
        .expect("allocator thread");
        reset_term_storage_observation();
        drop(orphan);
        let orphaned = take_term_storage_observation();
        assert_eq!(
            orphaned.drop_actions[TermDropAction::PoolConsOrphanFinalReclaim.index()],
            1
        );
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn arena_current_fallback_and_off_heap_copy_modes_are_distinct() {
        let value = Term::cons(Term::tuple2(Term::int(1), Term::int(2)), Term::nil());
        reset_term_storage_observation();

        let fallback = value.copy_into(&mut Arena::current());
        let detached = OffHeapTerm::detach(&value);

        let snapshot = take_term_storage_observation();
        let tuple = BoxedTermKind::Tuple.index();
        assert_eq!(snapshot.boxed_allocations[tuple], 2);
        assert_eq!(snapshot.boxed_local_rc_allocations, 1);
        assert_eq!(snapshot.boxed_shared_arc_allocations, 1);
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::SharedArc.index()],
            2
        );
        assert_eq!(
            snapshot.graph_copy_requests[TermCopyRequest::Current.index()],
            1
        );
        assert_eq!(
            snapshot.graph_copy_requests[TermCopyRequest::OffHeap.index()],
            1
        );
        assert_eq!(
            snapshot.graph_copy_modes[TermCopyMode::ArenaFallback.index()],
            1
        );
        assert_eq!(
            snapshot.graph_copy_modes[TermCopyMode::SharedOffHeap.index()],
            1
        );
        assert_eq!(snapshot.copied_cons_cells, 2);
        assert_eq!(snapshot.copied_boxed_cells[tuple], 2);
        assert_eq!(snapshot.copied_immediate_words, 6);

        drop(detached);
        drop(fallback);
        drop(value);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    #[allow(unsafe_code)]
    fn process_arena_mode_allows_boxed_only_local_rc_storage() {
        let source = Term::tuple2(Term::int(1), Term::int(2));
        let mut region = crate::arena_kernel::Region::new();
        reset_term_storage_observation();

        let copied = {
            // SAFETY: `copied` is destroyed before the borrowed region, even
            // though this boxed-only graph needs no region cons allocation.
            let mut arena = unsafe { Arena::for_region(&mut region) };
            source.copy_into(&mut arena)
        };
        assert_eq!(region.len(), 0);
        drop(copied);

        let snapshot = take_term_storage_observation();
        let tuple = BoxedTermKind::Tuple.index();
        assert_eq!(
            snapshot.graph_copy_requests[TermCopyRequest::ExplicitProcessRegion.index()],
            1
        );
        assert_eq!(
            snapshot.graph_copy_modes[TermCopyMode::ProcessArena.index()],
            1
        );
        assert_eq!(snapshot.boxed_allocations[tuple], 1);
        assert_eq!(snapshot.boxed_local_rc_allocations, 1);
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::ProcessRegion.index()],
            0
        );
        assert_eq!(
            snapshot.drop_actions[TermDropAction::LocalBoxRcRelease.index()],
            1
        );
        assert_eq!(snapshot.copied_boxed_cells[tuple], 1);
        assert_eq!(region.len(), 0);

        drop(source);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    #[allow(unsafe_code)]
    fn region_bumps_include_constructor_and_direct_collector_allocations() {
        let source = Term::cons(Term::int(1), Term::nil());
        reset_term_storage_observation();

        let mut region = crate::arena_kernel::Region::new();
        let copied = {
            // SAFETY: `copied` is dropped before `region` is reclaimed, and its
            // immediate-only graph needs no individual payload destruction.
            let mut arena = unsafe { Arena::for_region(&mut region) };
            source.copy_into(&mut arena)
        };
        let cloned = copied.clone();
        drop(cloned);
        drop(copied);
        region.bump(
            Term::int(2).into_raw_forget(),
            Term::nil().into_raw_forget(),
        );

        let snapshot = take_term_storage_observation();
        assert_eq!(
            snapshot.graph_copy_requests[TermCopyRequest::ExplicitProcessRegion.index()],
            1
        );
        assert_eq!(
            snapshot.graph_copy_modes[TermCopyMode::ProcessArena.index()],
            1
        );
        assert_eq!(
            snapshot.cons_allocations[TermConsStorage::ProcessRegion.index()],
            2
        );
        assert_eq!(
            snapshot.clone_actions[TermCloneAction::RegionConsWordCopy.index()],
            1
        );
        assert_eq!(
            snapshot.drop_actions[TermDropAction::RegionConsNoop.index()],
            2
        );

        region.bulk_reclaim();
        drop(source);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn arena_rc_and_arc_actions_include_consuming_projections() {
        let source = Term::tuple2(Term::int(1), Term::int(2));
        reset_term_storage_observation();

        let local = source.copy_into(&mut Arena::current());
        let local_sibling = local.clone();
        drop(local_sibling);
        drop(local.into_repr_owned());

        let shared = OffHeapTerm::detach(&source);
        let shared_sibling = shared.clone();
        drop(shared_sibling);
        drop(shared.into_term().into_repr_owned());

        let snapshot = take_term_storage_observation();
        assert_eq!(
            snapshot.clone_actions[TermCloneAction::LocalBoxRcRetain.index()],
            1
        );
        assert_eq!(
            snapshot.clone_actions[TermCloneAction::SharedBoxArcRetain.index()],
            1
        );
        assert_eq!(
            snapshot.drop_actions[TermDropAction::LocalBoxRcRelease.index()],
            2
        );
        assert_eq!(
            snapshot.drop_actions[TermDropAction::SharedBoxArcRelease.index()],
            2
        );
        drop(source);
    }
}
