//! The VM's global literal pool: one word arena that holds every module's
//! literals and every `persistent_term` binding, and the release queue OTP's
//! literal-area collector drains (`beam_bif_load.c`).
//!
//! # Blocks and pointers
//!
//! A `SPACE_LITERAL` pointer is a plain index into this arena. Each module load and
//! each `persistent_term` binding inserts one self-contained block: its words only
//! point at each other, so a block can be placed at any base and dropped alone, as
//! OTP drops one literal area. Index `0` is a reserved `[]`.
//!
//! # Snapshots
//!
//! Processes read literals through an immutable [`LiteralSnapshot`] (`RegionOwner::lit`),
//! so the interpreter and the JIT see one contiguous slice. A snapshot never changes
//! once published, and each carries the pool version it was published at. A heap
//! moves only to a newer snapshot ([`LiteralSnapshot::is_newer_than`]); between two
//! snapshots only reclaimed ranges differ, and no heap holds a pointer into one.
//!
//! An insert costs its own words. It is published into a new snapshot, an
//! `O(pool)` copy, only when a reader needs it ([`LiteralPool::covering`]): a module
//! load's literals when a process first runs a code version holding the module, so
//! loads between two turns share one publication.
//!
//! # Release
//!
//! A retired block (an erased or replaced binding, a purged module) waits in a FIFO
//! queue (`erts_queue_release_literals`), and each retirement owes the collector one
//! `copy_literals` message ([`LiteralPool::take_notifications`]). The collector's
//! `release_area_switch/0` ([`LiteralPool::switch_area`]) makes the next one the
//! *active* area that every process copies its references out of, and frees the area
//! before it, whose copies are complete. A binding whose value is immediate can be
//! held by no process and skips the collector ([`LiteralPool::release_now`]).
//!
//! # Reuse and snapshot safety
//!
//! A freed range goes to a free list, and later inserts reuse it best-fit; a free
//! range at the end of the arena shrinks it. Reuse writes only the arena, never a
//! published snapshot, so every snapshot still held by a heap or a message stays the
//! valid view of the pointers its holder carries until it is dropped.
//!
//! What reuse must rule out is a pointer read through a snapshot whose words at that
//! index belong to another block. Heaps hold no pointer into a freed range: every
//! process copied its references out before the area was freed. A message in flight
//! is the one holder that can still carry one, if its sender shared a literal just
//! before copying its own references out. OTP closes that window with a thread
//! progress wait and by copying, not sharing, active-area literals in sends. DREAM
//! checks at the receiver instead: while an area is active, or for a message whose
//! snapshot predates the last reclaim, [`LiteralSnapshot::release_hazards`] finds each
//! of its literal pointers that falls in the active area, in a freed range, or in a
//! block born after the message's snapshot, and the receiver copies those words out of
//! the message's own snapshot ([`crate::literal_release`]), taking the cold carriers
//! of those words from the pool or from the message's custody (below).
//!
//! # Cold custody
//!
//! A snapshot keeps alive the cold carriers (resource handles) of the blocks it
//! holds, except the area being released when it was published: the pool's block
//! keeps that area's carriers until the area is freed, and the snapshot only records
//! where the area lies. [`LiteralPool::switch_area`] publishes such a snapshot, and
//! every process moves to it at its next turn or when it answers the collector. So
//! once the area is freed, a process that stays parked keeps none of its carriers.
//!
//! Until then a process may still name the area, and a copy of one of its cold
//! handles takes the carrier from the pool ([`LiteralSnapshot::active_area_carriers`]).
//! A message that shares one of its literals takes the carriers into its own custody,
//! since it can be delivered after the area is freed.
//!
//! # Pinned flatmap keys
//!
//! [`LiteralPool::pin_flatmap_descriptor`] stores one shared keys tuple per distinct
//! atom key set. Nothing retires such a block, so its coordinate names the same keys
//! for the life of the pool. [`PoolId`] tells one pool's coordinates from another's.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use dreamvm_core_word::{RawWord, SPACE_LITERAL, TAG_TUPLE};

use crate::cold_resources::{ColdHandleId, ColdRef};
use crate::flatmap::MAX_FLATMAP_ARITY;
use crate::quota::{PersistentQuotaCharge, QuotaCategory, with_current_isolate_quota};
use crate::region::{HeapErr, TrackedBinBox, alloc_tracked_bin_box, compute_flatmap_flags};

/// The words [`LiteralPool::pin_flatmap_descriptor`] may hold in one pool (512 KiB).
/// Pinned blocks are never freed, so this bounds what a caller that keeps inventing key
/// sets can retain.
pub const MAX_PINNED_DESCRIPTOR_WORDS: usize = 65_536;

/// Identifies one [`LiteralPool`] among every pool this OS process has created. A
/// literal coordinate means nothing in another pool, and an id is never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PoolId(u64);

impl PoolId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// A permanently pinned keys tuple, from [`LiteralPool::pin_flatmap_descriptor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinnedDescriptor {
    /// Header flags of every flatmap that uses these keys.
    pub flags: u8,
    /// The `SPACE_LITERAL` keys tuple.
    pub keys_word: RawWord,
    /// The snapshot version that first resolves `keys_word` ([`LiteralPool::covering`]).
    pub version: u64,
}

/// Off-heap binary payloads made for a block's large literal binaries, shared by every
/// heap that copies one, as OTP's copies share the area's refc binary. A cache belongs
/// to one block generation, so an index names one immutable binary.
#[derive(Default)]
pub struct LiteralBinCache(Mutex<HashMap<usize, Arc<TrackedBinBox>>>);

impl LiteralBinCache {
    /// The shared payload for the literal binary at `idx`. Only the first copy calls
    /// `bytes`, under the cache lock, so concurrent copies share one payload.
    pub fn get_or_insert(&self, idx: usize, bytes: impl FnOnce() -> Vec<u8>) -> Arc<TrackedBinBox> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(idx)
                .or_insert_with(|| Arc::new(alloc_tracked_bin_box(&bytes()))),
        )
    }
}

/// How the literals in a block can still be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockState {
    /// Referenced by code or a binding.
    Live,
    /// Retired and waiting for the collector.
    Queued,
    /// Being copied out of every process.
    Active,
}

struct Block {
    len: usize,
    /// The first snapshot version that holds this block's words.
    born: u64,
    state: BlockState,
    /// One carrier per cold handle in the block.
    cold: Arc<[ColdRef]>,
    bins: Arc<LiteralBinCache>,
}

enum ArenaWords {
    StaticCow(&'static [RawWord]),
    SharedCow(Arc<[RawWord]>),
    Owned(Vec<RawWord>),
}

impl ArenaWords {
    #[inline(always)]
    fn len(&self) -> usize {
        match self {
            Self::StaticCow(s) => s.len(),
            Self::SharedCow(s) => s.len(),
            Self::Owned(v) => v.len(),
        }
    }

    #[inline(always)]
    fn as_slice(&self) -> &[RawWord] {
        match self {
            Self::StaticCow(s) => s,
            Self::SharedCow(s) => s,
            Self::Owned(v) => v.as_slice(),
        }
    }

    fn make_mut(&mut self) -> &mut Vec<RawWord> {
        if !matches!(self, Self::Owned(_)) {
            let owned = self.as_slice().to_vec();
            *self = Self::Owned(owned);
        }
        match self {
            Self::Owned(v) => v,
            Self::StaticCow(_) | Self::SharedCow(_) => unreachable!(),
        }
    }
}

struct PoolState {
    /// Every word of every block. Index `0` is a reserved `[]`.
    words: ArenaWords,
    /// The version of the latest publication.
    version: u64,
    /// Words changed since that publication.
    dirty: bool,
    blocks: BTreeMap<usize, Block>,
    /// Free ranges by start, and the same ranges by `(len, start)` for best fit.
    free: BTreeMap<usize, usize>,
    free_by_len: BTreeSet<(usize, usize)>,
    /// Retired blocks waiting for the collector, oldest first.
    queue: VecDeque<usize>,
    active: Option<usize>,
    /// One past the version current at the last reclaim: older snapshots can hold
    /// words that no longer belong to their index.
    reclaim_floor: u64,
    /// Pinned keys tuples by their atoms, and the arena words they hold.
    pinned: HashMap<Box<[RawWord]>, PinnedDescriptor>,
    pinned_words: usize,
    /// What isolates were charged for `pinned`, refunded when the pool is dropped.
    pinned_charges: Vec<PersistentQuotaCharge>,
    stats: LiteralPoolStats,
}

impl PoolState {
    /// Places and records a nonempty block; see [`LiteralPool::insert`].
    fn insert_block(
        &mut self,
        len: usize,
        cold: Arc<[ColdRef]>,
        place: impl FnOnce(usize, &mut [RawWord]),
    ) -> InsertedBlock {
        let reused = take_free(self, len);
        let words_vec = self.words.make_mut();
        let base = reused.unwrap_or_else(|| {
            let base = words_vec.len();
            words_vec.resize(base + len, RawWord::nil());
            base
        });
        place(base, &mut words_vec[base..base + len]);
        let born = self.version + 1;
        self.dirty = true;
        self.blocks.insert(
            base,
            Block {
                len,
                born,
                state: BlockState::Live,
                cold,
                bins: Arc::default(),
            },
        );
        let stats = &mut self.stats;
        stats.inserts += 1;
        stats.inserted_words += len as u64;
        stats.reused_inserts += u64::from(reused.is_some());
        InsertedBlock {
            base,
            len,
            version: born,
        }
    }

    fn block_at(&self, idx: usize) -> Option<&Block> {
        let (&start, block) = self.blocks.range(..=idx).next_back()?;
        (idx < start + block.len).then_some(block)
    }
}

/// Counters a measurement reads from [`LiteralPool::stats`].
///
/// `arena_words` and `block_words` describe the arena now. Published snapshots are
/// separate copies that their holders keep alive, and one can still include a range
/// the arena has since freed or dropped from its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiteralPoolStats {
    /// Blocks inserted, and their words.
    pub inserts: u64,
    pub inserted_words: u64,
    /// Inserts placed in a reclaimed range.
    pub reused_inserts: u64,
    /// Snapshots published, and the words they copied.
    pub publishes: u64,
    pub published_words: u64,
    /// Blocks freed, and their words.
    pub reclaims: u64,
    pub reclaimed_words: u64,
    /// The arena length and the words that live blocks hold.
    pub arena_words: u64,
    pub block_words: u64,
}

struct PoolShared {
    id: PoolId,
    /// A snapshot older than this must check its pointers against the release state
    /// ([`LiteralSnapshot::release_hazards`]). `u64::MAX` while an area is active.
    hazard_floor: AtomicU64,
    /// `copy_literals` messages owed to the collector.
    notifications: AtomicUsize,
    state: Mutex<PoolState>,
}

impl PoolShared {
    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update_floor(&self, state: &PoolState) {
        let floor = if state.active.is_some() {
            u64::MAX
        } else {
            state.reclaim_floor
        };
        self.hazard_floor.store(floor, Ordering::Release);
    }
}

enum LiteralWords {
    Static(&'static [RawWord]),
    Shared(Arc<[RawWord]>),
    Boxed(Box<[RawWord]>),
}

impl LiteralWords {
    #[inline(always)]
    fn as_slice(&self) -> &[RawWord] {
        match self {
            Self::Static(s) => s,
            Self::Shared(s) => s,
            Self::Boxed(b) => b,
        }
    }
}

/// The arena words a [`LiteralPool`] is rebuilt from with [`LiteralPool::from_boot_snapshot`].
///
/// `Static` and `Shared` words are not copied: the arena and its first published
/// snapshot both borrow them until an insert or a reclaim gives the arena its own
/// copy. The pool's own state and snapshot are still allocated.
pub enum LiteralWordsSource {
    /// Words in static memory, such as an image built into the binary.
    Static(&'static [RawWord]),
    /// Words decoded once and shared, for example by several isolates.
    Shared(Arc<[RawWord]>),
    /// Words this pool owns; its first snapshot copies them.
    Owned(Vec<RawWord>),
}

struct SnapshotInner {
    words: LiteralWords,
    version: u64,
    pool: Option<Arc<PoolShared>>,
    cold_blocks: Box<[SnapshotColdBlock]>,
    /// The area being released at publication, whose carriers the pool keeps.
    active_area: Option<core::ops::Range<usize>>,
}

#[derive(Clone)]
struct SnapshotColdBlock {
    start: usize,
    end: usize,
    cold: Arc<[ColdRef]>,
}

impl SnapshotColdBlock {
    /// The carriers a snapshot of `blocks` keeps alive. The active area's stay with
    /// the pool, so a snapshot that holds no reference into it lets them go.
    fn capture(blocks: &BTreeMap<usize, Block>) -> Box<[Self]> {
        blocks
            .iter()
            .filter(|(_, block)| !block.cold.is_empty() && block.state != BlockState::Active)
            .map(|(&start, block)| Self {
                start,
                end: start + block.len,
                cold: Arc::clone(&block.cold),
            })
            .collect()
    }

    fn at(blocks: &[Self], idx: usize) -> Option<&Self> {
        let after = blocks.partition_point(|block| block.start <= idx);
        blocks[..after].last().filter(|block| idx < block.end)
    }
}

/// An immutable published view of a literal pool, the words a heap's
/// `SPACE_LITERAL` pointers index.
#[derive(Clone)]
pub struct LiteralSnapshot(Arc<SnapshotInner>);

static NIL_LITERAL_SLICE: [RawWord; 1] = [RawWord::NIL];

static EMPTY_SNAPSHOT: LazyLock<LiteralSnapshot> =
    LazyLock::new(|| LiteralSnapshot::from_static_words(&NIL_LITERAL_SLICE));

impl core::ops::Deref for LiteralSnapshot {
    type Target = [RawWord];

    #[inline(always)]
    fn deref(&self) -> &[RawWord] {
        self.0.words.as_slice()
    }
}

impl AsRef<[RawWord]> for LiteralSnapshot {
    fn as_ref(&self) -> &[RawWord] {
        self
    }
}

impl core::fmt::Debug for LiteralSnapshot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LiteralSnapshot")
            .field("len", &self.len())
            .field("version", &self.0.version)
            .finish()
    }
}

impl Default for LiteralSnapshot {
    fn default() -> Self {
        Self::empty()
    }
}

impl LiteralSnapshot {
    /// A snapshot of no pool holding only the reserved `[]`.
    #[must_use]
    pub fn empty() -> Self {
        EMPTY_SNAPSHOT.clone()
    }

    /// Zero-copy `.rodata` literal snapshot outside any pool.
    #[must_use]
    pub fn from_static_words(words: &'static [RawWord]) -> Self {
        let slice: &'static [RawWord] = if words.is_empty() {
            &NIL_LITERAL_SLICE
        } else {
            words
        };
        Self(Arc::new(SnapshotInner {
            words: LiteralWords::Static(slice),
            version: 0,
            pool: None,
            cold_blocks: Box::default(),
            active_area: None,
        }))
    }

    /// Zero-copy `Arc<[RawWord]>` literal snapshot outside any pool.
    #[must_use]
    pub fn from_shared_words(words: Arc<[RawWord]>) -> Self {
        if words.is_empty() {
            return Self::empty();
        }
        Self(Arc::new(SnapshotInner {
            words: LiteralWords::Shared(words),
            version: 0,
            pool: None,
            cold_blocks: Box::default(),
            active_area: None,
        }))
    }

    /// A private snapshot of `words`, outside any pool, such as a module's literals
    /// before loading. An empty slice becomes the reserved `[]`.
    #[must_use]
    pub fn from_words(words: &[RawWord]) -> Self {
        let words: Box<[RawWord]> = if words.is_empty() {
            Box::new([RawWord::nil()])
        } else {
            words.into()
        };
        Self(Arc::new(SnapshotInner {
            words: LiteralWords::Boxed(words),
            version: 0,
            pool: None,
            cold_blocks: Box::default(),
            active_area: None,
        }))
    }

    /// A private snapshot of `words` that orders like `self` (test and builder heaps
    /// that extend a pool snapshot with literals of their own). It keeps `self`'s
    /// version and cold custody but belongs to no pool: its extra indices are local
    /// to it, and the pool may place another block there.
    #[must_use]
    pub fn extended(&self, words: Vec<RawWord>) -> Self {
        Self(Arc::new(SnapshotInner {
            words: LiteralWords::Boxed(words.into_boxed_slice()),
            version: self.0.version,
            pool: None,
            cold_blocks: self.0.cold_blocks.clone(),
            active_area: self.0.active_area.clone(),
        }))
    }

    /// The pool version this snapshot was published at.
    #[inline(always)]
    #[must_use]
    pub fn version(&self) -> u64 {
        self.0.version
    }

    /// Whether `self` was published after `other`. Versions order the snapshots of one
    /// pool; comparing snapshots of two pools says nothing about their coordinates.
    #[inline(always)]
    #[must_use]
    pub fn is_newer_than(&self, other: &Self) -> bool {
        self.0.version > other.0.version
    }

    /// The newer of this snapshot and `other`, a snapshot of the same pool.
    #[inline(always)]
    #[must_use]
    pub fn newest<'s>(&'s self, other: Option<&'s Self>) -> &'s Self {
        match other {
            Some(other) if other.is_newer_than(self) => other,
            _ => self,
        }
    }

    /// The pool that published this snapshot, or `None` for a private one.
    #[inline]
    #[must_use]
    pub fn pool_id(&self) -> Option<PoolId> {
        self.0.pool.as_ref().map(|pool| pool.id)
    }

    /// Whether this snapshot was published by `pool`.
    #[must_use]
    pub fn is_of(&self, pool: &LiteralPool) -> bool {
        self.0
            .pool
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(p, &pool.shared))
    }

    #[inline(always)]
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Number of [`LiteralSnapshot`] handles sharing this underlying published slice.
    #[inline]
    #[must_use]
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    /// Carriers for the generation of the block visible in this snapshot at `idx`:
    /// the snapshot's own, or the pool's for the area being released.
    pub(crate) fn cold_carriers_at(&self, idx: usize) -> Option<Arc<[ColdRef]>> {
        match SnapshotColdBlock::at(&self.0.cold_blocks, idx) {
            Some(block) => Some(Arc::clone(&block.cold)),
            None => self.active_area_carriers(idx),
        }
    }

    /// The carriers of the pool's block at `idx` when that block was placed after this
    /// snapshot. A heap scope that adopted a newer snapshot
    /// ([`HeapMut::effective_lit`](crate::region::HeapMut::effective_lit)) can copy a
    /// handle from such a block.
    pub(crate) fn later_cold_carriers_at(&self, idx: usize) -> Option<Arc<[ColdRef]>> {
        let state = self.0.pool.as_ref()?.lock();
        let block = state.block_at(idx)?;
        (block.born > self.0.version).then(|| Arc::clone(&block.cold))
    }

    /// The carriers of the area being released, when `idx` lies in it and this
    /// snapshot leaves them to the pool. A message sharing the literal at `idx` keeps
    /// them itself, since it may be delivered after the area is freed. Locks the pool
    /// only for such an index.
    #[must_use]
    pub fn active_area_carriers(&self, idx: usize) -> Option<Arc<[ColdRef]>> {
        let area = self
            .0
            .active_area
            .as_ref()
            .filter(|area| area.contains(&idx))?;
        let state = self.0.pool.as_ref()?.lock();
        let block = state.blocks.get(&area.start)?;
        // The area's block until it is freed, not a later one placed in its range.
        (block.state == BlockState::Active && block.born <= self.0.version)
            .then(|| Arc::clone(&block.cold))
    }

    /// Whether a holder of this snapshot may carry a pointer that is no longer safe to
    /// share: an area is being released, or this snapshot predates a reclaim. Cheap; call
    /// [`Self::release_hazards`] only when it is `true`.
    #[inline]
    #[must_use]
    pub fn needs_release_check(&self) -> bool {
        self.0
            .pool
            .as_ref()
            .is_some_and(|pool| self.0.version < pool.hazard_floor.load(Ordering::Acquire))
    }

    /// The release state, locked, to classify this snapshot's pointers. `None` for a
    /// snapshot of no pool.
    #[must_use]
    pub fn release_hazards(&self) -> Option<ReleaseHazards<'_>> {
        let pool = self.0.pool.as_ref()?;
        Some(ReleaseHazards {
            state: pool.lock(),
            snapshot: &self.0,
        })
    }
}

/// The pool's release state as seen by one snapshot's holder.
pub struct ReleaseHazards<'a> {
    state: MutexGuard<'a, PoolState>,
    snapshot: &'a SnapshotInner,
}

impl ReleaseHazards<'_> {
    /// Whether the holder must copy the literal at `idx` instead of sharing it: it lies
    /// in the active area, in a freed range, or in a block born after the snapshot.
    #[must_use]
    pub fn must_copy(&self, idx: usize) -> bool {
        match self.state.block_at(idx) {
            None => idx != 0,
            Some(block) => block.born > self.snapshot.version || block.state == BlockState::Active,
        }
    }

    /// The carriers for this snapshot's block at `idx`, with its binary cache when
    /// that generation is still present in the pool.
    #[must_use]
    pub fn block_sources(&self, idx: usize) -> (Arc<[ColdRef]>, Arc<LiteralBinCache>) {
        if let Some(block) = self.state.block_at(idx)
            && block.born <= self.snapshot.version
        {
            return (Arc::clone(&block.cold), Arc::clone(&block.bins));
        }
        let cold = SnapshotColdBlock::at(&self.snapshot.cold_blocks, idx)
            .map_or_else(|| Arc::from([]), |block| Arc::clone(&block.cold));
        (cold, Arc::default())
    }
}

/// Where a block landed in the pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InsertedBlock {
    pub base: usize,
    pub len: usize,
    /// The snapshot version that first resolves the block ([`LiteralPool::covering`]).
    pub version: u64,
}

/// The area being released, as a process copying out of it needs it.
#[derive(Clone)]
pub struct ActiveLiteralArea {
    pub start: usize,
    pub end: usize,
    /// A snapshot holding the area's words, which leaves its carriers to the pool.
    pub snapshot: LiteralSnapshot,
    pub cold: Arc<[ColdRef]>,
    pub bins: Arc<LiteralBinCache>,
}

impl core::fmt::Debug for ActiveLiteralArea {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ActiveLiteralArea")
            .field("start", &self.start)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

impl ActiveLiteralArea {
    #[inline(always)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    #[inline(always)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline(always)]
    #[must_use]
    pub fn contains(&self, w: RawWord) -> bool {
        w.is_direct_ptr()
            && w.ptr_space() == dreamvm_core_word::SPACE_LITERAL
            && (self.start..self.end).contains(&w.ptr_index())
    }
}

/// One VM's literal arena, shared by its code server and `persistent_term` table.
pub struct LiteralPool {
    shared: Arc<PoolShared>,
    published: Mutex<LiteralSnapshot>,
    /// The version of `published`, read without the lock by [`Self::refresh`].
    published_version: AtomicU64,
}

impl Default for LiteralPool {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Debug for LiteralPool {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LiteralPool")
            .field("stats", &self.stats())
            .finish()
    }
}

impl LiteralPool {
    /// An arena holding only the reserved `[]` at index `0`.
    #[must_use]
    pub fn new() -> Self {
        let words = vec![RawWord::nil()];
        let shared = Arc::new(PoolShared {
            id: PoolId::next(),
            hazard_floor: AtomicU64::new(0),
            notifications: AtomicUsize::new(0),
            state: Mutex::new(PoolState {
                words: ArenaWords::Owned(words.clone()),
                version: 1,
                dirty: false,
                blocks: BTreeMap::new(),
                free: BTreeMap::new(),
                free_by_len: BTreeSet::new(),
                queue: VecDeque::new(),
                active: None,
                reclaim_floor: 0,
                pinned: HashMap::new(),
                pinned_words: 0,
                pinned_charges: Vec::new(),
                stats: LiteralPoolStats::default(),
            }),
        });
        let published = LiteralSnapshot(Arc::new(SnapshotInner {
            words: LiteralWords::Boxed(words.into_boxed_slice()),
            version: 1,
            pool: Some(Arc::clone(&shared)),
            cold_blocks: Box::default(),
            active_area: None,
        }));
        Self {
            shared,
            published: Mutex::new(published),
            published_version: AtomicU64::new(1),
        }
    }

    /// Exports a snapshot of every inserted block and the live blocks it holds as
    /// `(base, len, cold_ids)` in base order, for capturing a boot image. Both come from
    /// one observation of the pool.
    pub fn export_boot_snapshot(
        &self,
    ) -> (LiteralSnapshot, Vec<(usize, usize, Vec<ColdHandleId>)>) {
        let mut state = self.shared.lock();
        let (snap, replaced) = self.publish_locked(&mut state);
        let blocks = state
            .blocks
            .iter()
            .filter(|(_, b)| b.state == BlockState::Live)
            .map(|(&base, b)| {
                let cold_ids = b.cold.iter().map(ColdRef::id).collect();
                (base, b.len, cold_ids)
            })
            .collect();
        drop(state);
        drop(replaced);
        (snap, blocks)
    }

    /// Rebuilds a pool from what [`Self::export_boot_snapshot`] exported, published at
    /// version `1`. `source` is not copied unless it is `Owned` (see
    /// [`LiteralWordsSource`]).
    ///
    /// `live_blocks` must be as exported: in increasing base order, disjoint, nonempty,
    /// past the reserved index `0` and inside `source`, each with one carrier per cold
    /// handle in its words. The gaps between them become free ranges.
    #[must_use]
    pub fn from_boot_snapshot(
        source: LiteralWordsSource,
        live_blocks: Vec<(usize, usize, Arc<[ColdRef]>)>,
    ) -> Self {
        let (arena_words, pub_words) = match source {
            LiteralWordsSource::Static(slice) => {
                let s: &'static [RawWord] = if slice.is_empty() {
                    &NIL_LITERAL_SLICE
                } else {
                    slice
                };
                (ArenaWords::StaticCow(s), LiteralWords::Static(s))
            }
            LiteralWordsSource::Shared(arc) => {
                if arc.is_empty() {
                    (
                        ArenaWords::StaticCow(&NIL_LITERAL_SLICE),
                        LiteralWords::Static(&NIL_LITERAL_SLICE),
                    )
                } else {
                    (
                        ArenaWords::SharedCow(Arc::clone(&arc)),
                        LiteralWords::Shared(arc),
                    )
                }
            }
            LiteralWordsSource::Owned(mut vec) => {
                if vec.is_empty() {
                    vec.push(RawWord::nil());
                }
                let boxed: Box<[RawWord]> = vec.as_slice().into();
                (ArenaWords::Owned(vec), LiteralWords::Boxed(boxed))
            }
        };
        let total_len = arena_words.len();
        let mut blocks = BTreeMap::new();
        let mut cursor = 1usize;
        let mut free = BTreeMap::new();
        let mut free_by_len = BTreeSet::new();
        for (base, len, cold) in live_blocks {
            debug_assert!(
                base >= cursor && len > 0 && base + len <= total_len,
                "boot literal blocks are ordered, disjoint, nonempty and in bounds"
            );
            if base > cursor {
                let gap = base - cursor;
                free.insert(cursor, gap);
                free_by_len.insert((gap, cursor));
            }
            blocks.insert(
                base,
                Block {
                    len,
                    born: 1,
                    state: BlockState::Live,
                    cold,
                    bins: Arc::default(),
                },
            );
            cursor = cursor.max(base + len);
        }
        if total_len > cursor {
            let gap = total_len - cursor;
            free.insert(cursor, gap);
            free_by_len.insert((gap, cursor));
        }
        let cold_blocks = SnapshotColdBlock::capture(&blocks);
        let shared = Arc::new(PoolShared {
            id: PoolId::next(),
            hazard_floor: AtomicU64::new(0),
            notifications: AtomicUsize::new(0),
            state: Mutex::new(PoolState {
                words: arena_words,
                version: 1,
                dirty: false,
                blocks,
                free,
                free_by_len,
                queue: VecDeque::new(),
                active: None,
                reclaim_floor: 0,
                pinned: HashMap::new(),
                pinned_words: 0,
                pinned_charges: Vec::new(),
                stats: LiteralPoolStats::default(),
            }),
        });
        let published = LiteralSnapshot(Arc::new(SnapshotInner {
            words: pub_words,
            version: 1,
            pool: Some(Arc::clone(&shared)),
            cold_blocks,
            active_area: None,
        }));
        Self {
            shared,
            published: Mutex::new(published),
            published_version: AtomicU64::new(1),
        }
    }

    /// This pool's process-unique identity.
    #[inline]
    #[must_use]
    pub fn pool_id(&self) -> PoolId {
        self.shared.id
    }

    fn published(&self) -> MutexGuard<'_, LiteralSnapshot> {
        self.published.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The latest published snapshot. It may omit blocks inserted since the last
    /// publication; use [`Self::covering`] for a block that must resolve.
    #[must_use]
    pub fn snapshot(&self) -> LiteralSnapshot {
        self.published().clone()
    }

    /// A snapshot at least as new as `version`, a version this pool returned. The
    /// latest snapshot is shared when it is new enough; otherwise a new one is
    /// published, which copies the arena.
    #[must_use]
    pub fn covering(&self, version: u64) -> LiteralSnapshot {
        {
            let published = self.published();
            if published.version() >= version {
                return published.clone();
            }
        }
        self.publish()
    }

    /// Publishes every inserted block and returns that snapshot.
    #[must_use]
    pub fn publish(&self) -> LiteralSnapshot {
        let (latest, replaced) = {
            let mut state = self.shared.lock();
            self.publish_locked(&mut state)
        };
        drop(replaced);
        latest
    }

    /// Publishes the arena if it changed, returning the latest snapshot and the one it
    /// replaced. The caller drops the replaced one after releasing the pool lock: it can
    /// hold the last carrier of a freed block, whose release may run a resource's
    /// destructor.
    fn publish_locked(&self, state: &mut PoolState) -> (LiteralSnapshot, Option<LiteralSnapshot>) {
        let mut published = self.published();
        let mut replaced = None;
        if state.dirty {
            state.version += 1;
            state.dirty = false;
            state.stats.publishes += 1;
            state.stats.published_words += state.words.len() as u64;
            let latest = LiteralSnapshot(Arc::new(SnapshotInner {
                words: LiteralWords::Boxed(state.words.as_slice().into()),
                version: state.version,
                pool: Some(Arc::clone(&self.shared)),
                cold_blocks: SnapshotColdBlock::capture(&state.blocks),
                active_area: state.active.and_then(|start| {
                    let block = state.blocks.get(&start)?;
                    (!block.cold.is_empty()).then(|| start..start + block.len)
                }),
            }));
            replaced = Some(core::mem::replace(&mut *published, latest));
            self.published_version
                .store(state.version, Ordering::Release);
        }
        (published.clone(), replaced)
    }

    /// Moves `lit` to the latest published snapshot if it is newer. One atomic load
    /// when it is not, so a scheduler can call it every turn.
    #[inline]
    pub fn refresh(&self, lit: &mut LiteralSnapshot) {
        if self.published_version.load(Ordering::Acquire) > lit.version() {
            let latest = self.snapshot();
            if latest.is_newer_than(lit) {
                *lit = latest;
            }
        }
    }

    /// Version of the latest published snapshot (`Acquire`).
    #[inline]
    #[must_use]
    pub fn published_version(&self) -> u64 {
        self.published_version.load(Ordering::Acquire)
    }

    /// The version a snapshot needs to resolve every block inserted so far.
    #[must_use]
    pub fn version(&self) -> u64 {
        let state = self.shared.lock();
        state.version + u64::from(state.dirty)
    }

    /// Inserts a self-contained block of `len` words. `place(base, words)` writes the
    /// block into `words`, addressing it from `base`, and `cold` holds one carrier per
    /// cold handle it names.
    ///
    /// `place` runs under the pool's lock, so it must not call back into the pool. The
    /// block is recorded only once `place` returns; if it panics, its range stays
    /// unused.
    ///
    /// An empty block (a binding of two immediates) takes no range: it is based at the
    /// reserved index `0`, which retiring or releasing leaves alone.
    pub fn insert(
        &self,
        len: usize,
        cold: Arc<[ColdRef]>,
        place: impl FnOnce(usize, &mut [RawWord]),
    ) -> InsertedBlock {
        let mut state = self.shared.lock();
        if len == 0 {
            place(0, &mut []);
            return InsertedBlock {
                base: 0,
                len,
                version: state.version,
            };
        }
        state.insert_block(len, cold, place)
    }

    /// Stores `sorted_atoms` as a keys tuple that flatmaps can share, and keeps it until
    /// the pool is dropped. Pinning the same atoms again returns the same tuple and
    /// allocates nothing.
    ///
    /// The isolate that first pins a key set is charged for it as long as the pool lives.
    ///
    /// The first pin of a key set dirties the arena, so reading it costs one publication
    /// ([`Self::covering`]); pin at startup rather than per call.
    ///
    /// # Errors
    ///
    /// [`HeapErr::BadArg`] unless `sorted_atoms` is a nonempty, strictly ascending run of
    /// atoms. [`HeapErr::SystemLimit`] for more than [`MAX_FLATMAP_ARITY`] atoms, or when
    /// the pool's [`MAX_PINNED_DESCRIPTOR_WORDS`] or the thread's isolate quota has no
    /// room. A refusal stores nothing.
    pub fn pin_flatmap_descriptor(
        &self,
        sorted_atoms: &[RawWord],
    ) -> Result<PinnedDescriptor, HeapErr> {
        if sorted_atoms.len() > MAX_FLATMAP_ARITY {
            return Err(HeapErr::SystemLimit);
        }
        if sorted_atoms.is_empty()
            || !sorted_atoms.iter().all(|k| k.is_atom())
            || !sorted_atoms.array_windows::<2>().all(|[a, b]| a.0 < b.0)
        {
            return Err(HeapErr::BadArg);
        }
        if let Some(&pinned) = self.shared.lock().pinned.get(sorted_atoms) {
            return Ok(pinned);
        }
        // Charging can run the isolate's audit callback, so it happens outside the pool
        // lock. Every return below that stores nothing drops the charge, which refunds it.
        let len = 1 + sorted_atoms.len();
        // The arena block and the index's copy of the keys.
        let bytes = (len + sorted_atoms.len()) * size_of::<RawWord>();
        let charge = with_current_isolate_quota(|quota| {
            quota
                .try_hold_persistent_bytes(QuotaCategory::Code, bytes)
                .ok_or(HeapErr::SystemLimit)
        })
        .transpose()?;
        let mut state = self.shared.lock();
        if let Some(&pinned) = state.pinned.get(sorted_atoms) {
            return Ok(pinned);
        }
        if state.pinned_words + len > MAX_PINNED_DESCRIPTOR_WORDS {
            return Err(HeapErr::SystemLimit);
        }
        let block = state.insert_block(len, Arc::from([]), |_, words| {
            words[0] = RawWord::tuple_header(sorted_atoms.len());
            words[1..].copy_from_slice(sorted_atoms);
        });
        let pinned = PinnedDescriptor {
            flags: compute_flatmap_flags(sorted_atoms),
            keys_word: RawWord::direct(TAG_TUPLE, SPACE_LITERAL, block.base),
            version: block.version,
        };
        state.pinned_words += len;
        state.pinned_charges.extend(charge);
        state.pinned.insert(sorted_atoms.into(), pinned);
        Ok(pinned)
    }

    /// Queues the block at `base` for release and owes the collector a `copy_literals`
    /// message (`erts_queue_release_literals`).
    pub fn retire(&self, base: usize) {
        let mut state = self.shared.lock();
        let Some(block) = state.blocks.get_mut(&base) else {
            return;
        };
        if block.state != BlockState::Live {
            return;
        }
        block.state = BlockState::Queued;
        state.queue.push_back(base);
        self.shared.notifications.fetch_add(1, Ordering::AcqRel);
    }

    /// Frees the block at `base` at once: nothing outside the pool can name it any
    /// more (`erts_release_literal_area` for a binding with an immediate value, once no
    /// lookup can reach it).
    ///
    /// The arena is not republished unless the latest snapshot holds the block's cold
    /// carriers, so that snapshot can keep the freed words until the next publication.
    pub fn release_now(&self, base: usize) {
        let mut state = self.shared.lock();
        let Some(block) = state.blocks.get(&base) else {
            return;
        };
        if block.state != BlockState::Live {
            return;
        }
        // No pointer into the block ever left the pool, so no holder needs a check.
        let published_cold = block.born <= state.version && !block.cold.is_empty();
        let freed = reclaim(&mut state, base, false);
        let replaced = if published_cold {
            state.dirty = true;
            self.publish_locked(&mut state).1
        } else {
            None
        };
        // The last carriers drop outside the lock.
        drop(state);
        drop((freed, replaced));
    }

    /// Takes the `copy_literals` messages owed to the collector.
    pub fn take_notifications(&self) -> usize {
        if self.shared.notifications.load(Ordering::Acquire) == 0 {
            return 0;
        }
        self.shared.notifications.swap(0, Ordering::AcqRel)
    }

    /// `release_area_switch/0`: frees the active area, whose copies are complete, and
    /// makes the next queued area active. Returns whether there is one.
    ///
    /// It publishes a snapshot without the freed area, which leaves the new active
    /// area's carriers to the pool, so a process that moves to it keeps none of them
    /// once that area is freed in turn.
    pub fn switch_area(&self) -> bool {
        let mut state = self.shared.lock();
        let freed = state
            .active
            .take()
            .and_then(|done| reclaim(&mut state, done, true));
        let version = state.version;
        let next = state.queue.pop_front();
        if let Some(base) = next
            && let Some(block) = state.blocks.get_mut(&base)
        {
            block.state = BlockState::Active;
            state.dirty |= block.born <= version && !block.cold.is_empty();
            state.active = Some(base);
        }
        // Holders check their pointers against the new area before any snapshot that
        // leaves its carriers to the pool is published.
        self.shared.update_floor(&state);
        let (_, replaced) = self.publish_locked(&mut state);
        let active = state.active.is_some();
        // The last carriers drop outside the lock.
        drop(state);
        drop((freed, replaced));
        active
    }

    /// The area being released, with a snapshot that holds it, observed under one lock.
    #[must_use]
    pub fn active_area(&self) -> Option<ActiveLiteralArea> {
        let state = self.shared.lock();
        let start = state.active?;
        let block = state.blocks.get(&start)?;
        // The switch that made the area active published every block inserted before
        // it, so the latest snapshot holds the area.
        let snapshot = self.published().clone();
        debug_assert!(snapshot.version() >= block.born);
        Some(ActiveLiteralArea {
            start,
            end: start + block.len,
            snapshot,
            cold: Arc::clone(&block.cold),
            bins: Arc::clone(&block.bins),
        })
    }

    /// Counters for measurement and tests.
    #[must_use]
    pub fn stats(&self) -> LiteralPoolStats {
        let state = self.shared.lock();
        LiteralPoolStats {
            arena_words: state.words.len() as u64,
            block_words: state.blocks.values().map(|b| b.len as u64).sum(),
            ..state.stats
        }
    }
}

/// Takes the smallest free range that holds `len` words, returning its start.
fn take_free(state: &mut PoolState, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let &(free_len, start) = state.free_by_len.range((len, 0)..).next()?;
    state.free_by_len.remove(&(free_len, start));
    state.free.remove(&start);
    if free_len > len {
        add_free(state, start + len, free_len - len);
    }
    Some(start)
}

fn add_free(state: &mut PoolState, start: usize, len: usize) {
    state.free.insert(start, len);
    state.free_by_len.insert((len, start));
}

fn remove_free(state: &mut PoolState, start: usize) -> Option<usize> {
    let len = state.free.remove(&start)?;
    state.free_by_len.remove(&(len, start));
    Some(len)
}

/// Frees the block at `base`, merging its range with free neighbours and shrinking the
/// arena when the range ends it. Published views retain their share of cold custody.
/// With `shared`, the block's literals may have left the pool, so a holder of a
/// snapshot published before now checks its pointers from here on.
///
/// Returns the freed block for the caller to drop once it releases the pool lock.
#[must_use]
fn reclaim(state: &mut PoolState, base: usize, shared: bool) -> Option<Block> {
    let block = state.blocks.remove(&base)?;
    state.stats.reclaims += 1;
    state.stats.reclaimed_words += block.len as u64;
    if shared {
        state.reclaim_floor = state.version + 1;
        // Publish past the floor, so heaps can leave the checked snapshots behind.
        state.dirty = true;
    }
    let mut start = base;
    let mut len = block.len;
    if let Some((&prev, &prev_len)) = state.free.range(..start).next_back()
        && prev + prev_len == start
    {
        remove_free(state, prev);
        start = prev;
        len += prev_len;
    }
    if let Some(next_len) = remove_free(state, start + len) {
        len += next_len;
    }
    if start + len == state.words.len() {
        state.words.make_mut().truncate(start);
    } else {
        add_free(state, start, len);
    }
    Some(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert_pair(pool: &LiteralPool, a: i64, b: i64) -> InsertedBlock {
        pool.insert(3, Arc::from([]), |_, words| {
            words[0] = RawWord::tuple_header(2);
            words[1] = RawWord::small(a);
            words[2] = RawWord::small(b);
        })
    }

    #[test]
    fn inserts_publish_lazily_and_versions_order_snapshots() {
        let pool = LiteralPool::new();
        let first = pool.snapshot();
        assert_eq!(first.len(), 1);

        let block = insert_pair(&pool, 7, 8);
        assert_eq!(block.base, 1);
        // Inserting alone publishes nothing.
        assert_eq!(pool.snapshot().version(), first.version());

        let covered = pool.covering(block.version);
        assert!(covered.is_newer_than(&first));
        assert_eq!(covered[2], RawWord::small(7));
        // A covered request reuses the published snapshot.
        assert!(covered.ptr_eq(&pool.covering(block.version)));
    }

    #[test]
    fn release_reclaims_through_the_queue_and_reuses_the_range() {
        let pool = LiteralPool::new();
        let a = insert_pair(&pool, 1, 2);
        let b = insert_pair(&pool, 3, 4);
        let held = pool.covering(b.version);
        pool.retire(a.base);
        assert_eq!(pool.take_notifications(), 1);
        assert_eq!(pool.take_notifications(), 0);

        assert!(!held.needs_release_check());
        assert!(pool.switch_area());
        let area = pool.active_area().unwrap();
        assert_eq!((area.start, area.end), (a.base, a.base + 3));
        // While the area is active every holder checks, and only its words are hazards.
        assert!(held.needs_release_check());
        {
            let hazards = held.release_hazards().unwrap();
            assert!(hazards.must_copy(a.base + 1));
            assert!(!hazards.must_copy(b.base));
        }
        assert!(!pool.switch_area());
        assert!(pool.active_area().is_none());
        assert_eq!(pool.stats().reclaimed_words, 3);

        // The freed range is reused; the old snapshot still sees the old words, and its
        // holder learns that index no longer belongs to it.
        let c = insert_pair(&pool, 5, 6);
        assert_eq!(c.base, a.base);
        assert_eq!(pool.stats().reused_inserts, 1);
        assert_eq!(held[a.base + 1], RawWord::small(1));
        let fresh = pool.covering(c.version);
        assert_eq!(fresh[a.base + 1], RawWord::small(5));
        assert!(held.needs_release_check());
        assert!(held.release_hazards().unwrap().must_copy(a.base));
        assert!(!fresh.needs_release_check());
    }

    #[test]
    fn freed_tail_shrinks_the_arena() {
        let pool = LiteralPool::new();
        let a = insert_pair(&pool, 1, 2);
        let b = insert_pair(&pool, 3, 4);
        pool.release_now(b.base);
        assert_eq!(pool.stats().arena_words, 4);
        pool.release_now(a.base);
        assert_eq!(pool.stats().arena_words, 1);
        assert_eq!(pool.stats().block_words, 0);
    }

    #[test]
    fn immediate_release_replaces_the_published_custody() {
        use crate::cold_resources::{SharedColdResourceTable, cold_handle_header};

        let resources = SharedColdResourceTable::new();
        let cold = resources.alloc_resource(17u64);
        let id = cold.id();
        let pool = LiteralPool::new();
        let block = pool.insert(2, Arc::from([cold]), |_, words| {
            words.copy_from_slice(&[
                cold_handle_header(id.kind, id.generation),
                RawWord(id.slot_idx as u64),
            ]);
        });
        let held = pool.covering(block.version);
        pool.release_now(block.base);
        assert_eq!(
            resources.live_count(),
            1,
            "the held snapshot still owns the handle"
        );
        drop(held);
        assert_eq!(
            resources.live_count(),
            0,
            "the published snapshot released the handle"
        );
    }

    #[test]
    fn the_active_area_leaves_its_carriers_to_the_pool() {
        use crate::cold_resources::{SharedColdResourceTable, cold_handle_header};

        let resources = SharedColdResourceTable::new();
        let cold = resources.alloc_resource(17u64);
        let id = cold.id();
        let pool = LiteralPool::new();
        let block = pool.insert(2, Arc::from([cold]), |_, words| {
            words.copy_from_slice(&[
                cold_handle_header(id.kind, id.generation),
                RawWord(id.slot_idx as u64),
            ]);
        });
        let before = pool.covering(block.version);
        pool.retire(block.base);
        assert!(pool.switch_area());

        // A process that copied out adopts the snapshot published at the switch,
        // which leaves the carriers to the pool.
        let mut parked = before.clone();
        pool.refresh(&mut parked);
        assert!(parked.is_newer_than(&before));
        assert!(parked.active_area_carriers(block.base).is_some());
        assert!(parked.active_area_carriers(block.base + 2).is_none());
        assert!(before.active_area_carriers(block.base).is_none());
        drop(before);
        assert_eq!(
            resources.live_count(),
            1,
            "the pool holds the active area's"
        );
        assert!(
            parked.cold_carriers_at(block.base).is_some(),
            "a holder still copying reads them from the pool"
        );

        assert!(!pool.switch_area());
        assert_eq!(
            resources.live_count(),
            0,
            "freeing the area lets go although the parked snapshot is still held"
        );
        assert!(parked.cold_carriers_at(block.base).is_none());
    }

    #[test]
    fn last_carriers_of_a_freed_block_drop_outside_the_pool_lock() {
        use crate::cold_resources::{SharedColdResourceTable, cold_handle_header};
        use std::sync::atomic::AtomicBool;

        /// A resource whose destructor records whether the pool's lock was free.
        struct LockProbe(Arc<LiteralPool>, Arc<AtomicBool>);
        impl Drop for LockProbe {
            fn drop(&mut self) {
                let free = self.0.shared.state.try_lock().is_ok();
                self.1.store(free, Ordering::SeqCst);
            }
        }

        let resources = SharedColdResourceTable::new();
        let pool = Arc::new(LiteralPool::new());
        let insert_probe = |unlocked: &Arc<AtomicBool>| {
            let cold = resources
                .alloc_resource_immediate_drop(LockProbe(Arc::clone(&pool), Arc::clone(unlocked)));
            let id = cold.id();
            pool.insert(2, Arc::from([cold]), |_, words| {
                words.copy_from_slice(&[
                    cold_handle_header(id.kind, id.generation),
                    RawWord(id.slot_idx as u64),
                ]);
            })
        };

        // Freed by the collector: the pool's block holds the last carrier.
        let unlocked = Arc::new(AtomicBool::new(false));
        let area = insert_probe(&unlocked);
        pool.retire(area.base);
        assert!(pool.switch_area());
        assert!(!pool.switch_area());
        assert_eq!(resources.live_count(), 0);
        assert!(unlocked.load(Ordering::SeqCst), "switch_area held the lock");

        // Freed at once: the replaced published snapshot holds the last carrier.
        let unlocked = Arc::new(AtomicBool::new(false));
        let binding = insert_probe(&unlocked);
        drop(pool.covering(binding.version));
        pool.release_now(binding.base);
        assert_eq!(resources.live_count(), 0);
        assert!(unlocked.load(Ordering::SeqCst), "release_now held the lock");
    }

    #[test]
    fn neighbouring_free_ranges_merge_for_a_larger_insert() {
        let pool = LiteralPool::new();
        let a = insert_pair(&pool, 1, 2);
        let b = insert_pair(&pool, 3, 4);
        let _tail = insert_pair(&pool, 5, 6);
        pool.release_now(a.base);
        pool.release_now(b.base);
        let wide = pool.insert(6, Arc::from([]), |_, words| {
            words.fill(RawWord::small(0));
        });
        assert_eq!(wide.base, a.base);
    }
}
