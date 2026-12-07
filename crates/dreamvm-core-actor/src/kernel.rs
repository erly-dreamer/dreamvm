//! Multi-scheduler kernel primitives (`#![forbid(unsafe_code)]`):
//! - **`DetachedTerm` & `ProcessSlab`** (`SPACE_DETACHED = 0b11`): zero-allocation inline
//!   transport for immediates and `<= 4`-word (`<= 32 B`) small tuples/lists/floats/refs,
//!   spilling larger compound DAGs into `OriginAlloc<Processes>`-tracked `ProcessSlab`s.
//! - **Generational `PidSlot` & `PidSlotDirectory`**: `O(1)` `(home_sched, slot_idx, generation)`
//!   resolution via `RawWord::local_pid` / `as_pid`, atomic `SLOT_KILLED` bit for unconditional
//!   `exit(Pid, kill)`, per-slot MPSC `SignalEnvelope` queues with lock-free empty fast path,
//!   and `SeqCst` `SchedulerDoorbell` OS-thread parking.
//! - **OTP 29 Causal Signal Folding**: in-order `Message`, `AliasReply`, `Link`, `Unlink`,
//!   `Monitor`, `Demonitor`, `Down`, and `Exit` (`process_flag(trap_exit, bool)` conversion
//!   to `{'EXIT', From, Reason}` and `kill -> killed` propagation).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(feature = "beam")]
use dreamvm_core_code::CodeEvent;
use dreamvm_core_heap::cold_resources::{ColdRef, SharedColdResourceTable, cold_handle_key};
use dreamvm_core_heap::literal_pool::{ActiveLiteralArea, LiteralBinCache, LiteralSnapshot};
use dreamvm_core_heap::literal_release::{
    CopyTarget, LiteralSource, copy_literal_term, literal_copy_words,
};
use dreamvm_core_heap::quota::{IsolateQuotaAccount, with_current_isolate_quota};
use dreamvm_core_heap::region::{OffHeapBinTable, TurnRead, for_each_cold_carrier};
use dreamvm_core_heap::{
    OriginAlloc, ProcWordVec, Processes, RegionOwner, TrackedBinBox, decode_header_layout,
};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_DOWN, ATOM_EXIT_UPPER, ATOM_NORMAL, ATOM_PORT, ATOM_PROCESS, AtomTable,
    BrandWord, HDR_COLD_HANDLE, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_DETACHED, SPACE_LITERAL,
    SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::io_port_driver::{PortCmdResult, PortControlStart, PortNotice};
use crate::port_trace::{AlreadyTraced, PortTraceSink, PortTracer};
use crate::{
    Actor, ActorSeqToken, ActorStatus, AsyncActorBody, DetachedSeqTraceToken, LocalTimerWheel,
    MonitorEntry, OriginMonitor, ThreadStartGate, apply_trace_flags, gate_bits,
};

/// High-bit marker distinguishing process-alias `HDR_LOCAL_REF` IDs from ordinary `make_ref/0`
/// and `ETS_TID_REF_FLAG` (`1 << 62`) references.
pub const ALIAS_REF_FLAG: u64 = 1_u64 << 61;
/// Marks an alias created with `alias([reply])` (automatically deactivated upon first reply).
pub const ALIAS_ONESHOT_REPLY_FLAG: u64 = 1_u64 << 60;
/// Marks an alias created with `alias([priority])` (permits `[priority]` insertion on `erlang:send/3`).
pub const ALIAS_PRIORITY_FLAG: u64 = 1_u64 << 59;

/// `erlang:monitor_node/2,3` on a node that is not alive, after argument checks.
///
/// OTP's `monitor_node` (`erts/emulator/beam/dist.c`) raises `notalive` for
/// any node other than `nonode@nohost` when the local node is not alive.
/// Monitoring `nonode@nohost`, the local node itself, is a no-op that returns
/// `true` and never sends `nodedown`.
///
/// # Errors
///
/// Returns the `notalive` atom for any other node.
pub fn monitor_node_when_not_alive(node_atom: u32, atoms: &AtomTable) -> Result<(), u32> {
    if atoms.resolve(node_atom).as_deref() == Some("nonode@nohost") {
        Ok(())
    } else {
        Err(atoms.intern("notalive"))
    }
}

/// The runtime's name for [`dreamvm_core_word::alloc_ref_id`], the single local
/// reference id authority.
pub use dreamvm_core_word::alloc_ref_id as alloc_kernel_ref_id;

// Alias id layout below the flag bits:
// - scheduler (10 bits, 49..59)
// - slot index (27 bits, 22..49, the largest `+P` table)
// - slot generation tag (6 bits, 16..22; `1..=63` for generation-stamped aliases, `0` for unstamped)
// - sequence (16 bits, 0..16, from the VM reference counter)
const ALIAS_SCHED_SHIFT: u32 = 49;
const ALIAS_SLOT_SHIFT: u32 = 22;
const ALIAS_SLOT_MASK: u64 = (1 << 27) - 1;
const ALIAS_GEN_SHIFT: u32 = 16;
const ALIAS_GEN_MASK: u64 = (1 << 6) - 1;
const ALIAS_SEQ_MASK: u64 = (1 << ALIAS_GEN_SHIFT) - 1;

/// Maps a live `PidSlot` generation (`1..=16383`) to its non-zero 6-bit alias generation tag (`1..=63`).
/// Returns `0` when `generation == 0` (unstamped legacy alias).
#[inline]
#[must_use]
pub const fn alias_gen_tag(generation: u16) -> u8 {
    if generation == 0 {
        0
    } else {
        (((generation - 1) % 63) + 1) as u8
    }
}

/// Extracts the 6-bit generation tag stamped on an alias reference, or `None` when
/// `ref_id` is not an alias or carries the unstamped tag `0`.
#[inline]
#[must_use]
pub const fn unpack_alias_ref_gen(ref_id: u64) -> Option<u8> {
    if (ref_id & ALIAS_REF_FLAG) == 0 {
        return None;
    }
    let tag = ((ref_id >> ALIAS_GEN_SHIFT) & ALIAS_GEN_MASK) as u8;
    if tag == 0 { None } else { Some(tag) }
}

/// Returns whether `alias_ref` matches a live slot's `generation`.
/// Unstamped aliases (`tag == 0`, built without a generation)
/// still validate by full 64-bit `u64` equality against the target actor's active alias table.
#[inline]
#[must_use]
pub const fn alias_matches_generation(ref_id: u64, live_generation: u16) -> bool {
    match unpack_alias_ref_gen(ref_id) {
        None => (ref_id & ALIAS_REF_FLAG) != 0,
        Some(tag) => live_generation != 0 && tag == alias_gen_tag(live_generation),
    }
}

/// Returns whether `alias_ref` addresses `pid`'s `(sched_id, generation, slot_idx)`.
#[inline]
#[must_use]
pub const fn alias_matches_pid(ref_id: u64, pid: RawWord) -> bool {
    let Some((a_sched, a_slot, _)) = unpack_alias_ref_id(ref_id) else {
        return false;
    };
    let Some((p_sched, p_gen, p_slot)) = pid.as_pid() else {
        return false;
    };
    a_sched == p_sched && a_slot == p_slot && alias_matches_generation(ref_id, p_gen)
}

#[cfg(test)]
pub fn pack_alias_ref_id(sched_id: u16, slot_idx: u32, reply_only: bool) -> u64 {
    pack_alias_ref_id_ext(sched_id, 0, slot_idx, reply_only, false)
}

#[inline]
pub fn pack_alias_ref_id_for_pid(pid: RawWord, reply_only: bool, priority: bool) -> u64 {
    let (sched_id, generation, slot_idx) = pid.as_pid().unwrap_or((0, 1, 0));
    pack_alias_ref_id_ext(sched_id, generation, slot_idx, reply_only, priority)
}

#[inline]
fn pack_alias_ref_id_seq(
    sched_id: u16,
    generation: u16,
    slot_idx: u32,
    seq: u64,
    reply_only: bool,
    priority: bool,
) -> u64 {
    debug_assert!(u64::from(slot_idx) <= ALIAS_SLOT_MASK);
    let gen_tag = u64::from(alias_gen_tag(generation));
    let oneshot = if reply_only {
        ALIAS_ONESHOT_REPLY_FLAG
    } else {
        0
    };
    let prio = if priority { ALIAS_PRIORITY_FLAG } else { 0 };
    ALIAS_REF_FLAG
        | oneshot
        | prio
        | (((sched_id as u64) & 0x3FF) << ALIAS_SCHED_SHIFT)
        | (((slot_idx as u64) & ALIAS_SLOT_MASK) << ALIAS_SLOT_SHIFT)
        | (gen_tag << ALIAS_GEN_SHIFT)
        | (seq & ALIAS_SEQ_MASK)
}

#[inline]
pub fn pack_alias_ref_id_ext(
    sched_id: u16,
    generation: u16,
    slot_idx: u32,
    reply_only: bool,
    priority: bool,
) -> u64 {
    pack_alias_ref_id_seq(
        sched_id,
        generation,
        slot_idx,
        dreamvm_core_word::alloc_ref_id(),
        reply_only,
        priority,
    )
}

#[inline]
pub const fn unpack_alias_ref_id(ref_id: u64) -> Option<(u16, u32, bool)> {
    if (ref_id & ALIAS_REF_FLAG) == 0 {
        return None;
    }
    let sched_id = ((ref_id >> ALIAS_SCHED_SHIFT) & 0x3FF) as u16;
    let slot_idx = ((ref_id >> ALIAS_SLOT_SHIFT) & ALIAS_SLOT_MASK) as u32;
    let reply_only = (ref_id & ALIAS_ONESHOT_REPLY_FLAG) != 0;
    Some((sched_id, slot_idx, reply_only))
}

#[inline]
pub fn read_local_ref_id(heap: &RegionOwner, w: RawWord) -> Option<u64> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(w, |read, _| {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let hdr = s.get(idx)?.0;
        let w1 = s.get(idx + 1)?.0;
        dreamvm_core_word::decode_vm_local_ref_id(hdr, w1)
    })
    .flatten()
}

#[inline]
pub fn read_local_ref_parts(heap: &RegionOwner, w: RawWord) -> Option<(u32, u64)> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(w, |read, _| {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let hdr = s.get(idx)?.0;
        let w1 = s.get(idx + 1)?.0;
        dreamvm_core_word::decode_local_ref_parts(hdr, w1)
    })
    .flatten()
}

#[inline]
pub fn alloc_local_ref_on_owner(owner: &mut RegionOwner, ref_id: u64) -> RawWord {
    let idx = owner.alloc_young(2);
    owner.young[idx] = RawWord::local_ref_header();
    owner.young[idx + 1] = RawWord(ref_id);
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
}

#[inline]
pub fn alloc_local_ref_parts_on_owner(owner: &mut RegionOwner, parts: (u32, u64)) -> RawWord {
    let idx = owner.alloc_young(2);
    owner.young[idx] = RawWord(
        dreamvm_core_word::HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::LocalRef,
            0,
            u64::from(parts.0),
        )
        .0,
    );
    owner.young[idx + 1] = RawWord(parts.1);
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
}

// ============================================================================
// `DetachedTerm` (`Immediate` | `InlineWords <= 32B` | `SPACE_DETACHED ProcessSlab`)
// ============================================================================

pub type ProcBinVec = Vec<Arc<TrackedBinBox>, OriginAlloc<Processes>>;
/// What a message slab keeps alive outside its own words: one carrier per distinct
/// cold handle it names, and the literal snapshot that resolves the `SPACE_LITERAL`
/// pointers it shares with its sender.
///
/// Most messages need neither, so both live behind one pointer that stays empty for
/// them and keeps [`ProcessSlab`] small.
#[derive(Clone, Default)]
pub struct SlabCustody(Option<Box<Custody>>);

#[derive(Clone)]
struct Custody {
    cold: Vec<ColdRef, OriginAlloc<Processes>>,
    literals: Option<LiteralSnapshot>,
}

impl SlabCustody {
    fn custody_mut(&mut self) -> &mut Custody {
        self.0.get_or_insert_with(|| {
            Box::new(Custody {
                cold: Vec::new_in(OriginAlloc::new()),
                literals: None,
            })
        })
    }

    /// Adds a carrier for `cold` unless the list already holds one for its handle
    /// (a linear scan of the carriers).
    pub fn push_unique(&mut self, cold: &ColdRef) {
        let list = &mut self.custody_mut().cold;
        if !list.iter().any(|c| c.same_custody(cold)) {
            list.push(cold.clone());
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &ColdRef> {
        self.0.iter().flat_map(|custody| custody.cold.iter())
    }

    /// The literal snapshot the slab's `SPACE_LITERAL` pointers index, if it has any.
    #[must_use]
    pub fn literals(&self) -> Option<&LiteralSnapshot> {
        self.0.as_ref()?.literals.as_ref()
    }

    /// The slab's literal space for a read view: its snapshot, or nothing.
    #[must_use]
    pub fn literal_words(&self) -> &[RawWord] {
        self.literals().map_or(&[], |lit| lit)
    }

    fn set_literals(&mut self, literals: &LiteralSnapshot) {
        self.custody_mut().literals = Some(literals.clone());
    }

    /// Takes the carriers of the area being released when the slab shares its
    /// literal at `idx`: the slab may be delivered after the area is freed
    /// ([`LiteralSnapshot::active_area_carriers`]). Returns whether it did.
    fn keep_active_area(&mut self, lit: &LiteralSnapshot, idx: usize) -> bool {
        let Some(cold) = lit.active_area_carriers(idx) else {
            return false;
        };
        for cold in cold.iter() {
            self.push_unique(cold);
        }
        true
    }
}

impl IntoIterator for SlabCustody {
    type Item = ColdRef;
    type IntoIter =
        core::iter::Flatten<core::option::IntoIter<Vec<ColdRef, OriginAlloc<Processes>>>>;

    /// The cold-handle carriers, for a receiver to take over.
    fn into_iter(self) -> Self::IntoIter {
        self.0.map(|custody| custody.cold).into_iter().flatten()
    }
}

/// Collects carriers that are already one per distinct handle.
impl FromIterator<ColdRef> for SlabCustody {
    fn from_iter<I: IntoIterator<Item = ColdRef>>(iter: I) -> Self {
        let mut cold = Vec::new_in(OriginAlloc::new());
        cold.extend(iter);
        Self((!cold.is_empty()).then(|| {
            Box::new(Custody {
                cold,
                literals: None,
            })
        }))
    }
}

/// Heap-independent term packet. Its words, binary list, and cold carriers are
/// allocated under `OriginAlloc<Processes>`; the optional [`SlabCustody`] box
/// itself uses the ambient allocator.
///
/// Raw construction requires valid detached object layouts and in-bounds binary
/// indices. Retained literal pointers must resolve in the custody snapshot,
/// which must come from the receiver's literal pool.
pub struct ProcessSlab {
    pub words: ProcWordVec,
    pub shared_bins: ProcBinVec,
    /// Keeps the slab's cold handles alive in flight (delivery moves them into the
    /// receiver) and holds the literal snapshot its shared literals resolve in.
    pub custody: SlabCustody,
    pub root: RawWord,
}

impl Clone for ProcessSlab {
    fn clone(&self) -> Self {
        let mut words: ProcWordVec = Vec::with_capacity_in(self.words.len(), OriginAlloc::new());
        words.extend_from_slice(&self.words);
        let mut shared_bins: ProcBinVec =
            Vec::with_capacity_in(self.shared_bins.len(), OriginAlloc::new());
        for b in &self.shared_bins {
            shared_bins.push(Arc::clone(b));
        }
        Self {
            words,
            shared_bins,
            custody: self.custody.clone(),
            root: self.root,
        }
    }
}

impl core::fmt::Debug for ProcessSlab {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ProcessSlab")
            .field("root", &self.root)
            .field("words_len", &self.words.len())
            .field("bins_len", &self.shared_bins.len())
            .finish()
    }
}

/// Zero-AST cross-scheduler term envelope:
/// - `Immediate`: `0` heap bytes (`Small`, `Atom`, `Pid`, `Port`, `Nil`, `{}`).
/// - `InlineWords`: `<= 4` words (`<= 32 B`, e.g. `{Pid, Reply}`, `{:ok, Val}`, `[H | T]`,
///   `Float`, `LocalRef`) carried inline in the MPSC envelope with **`0` allocator calls**.
/// - `Slab`: an arbitrary compound term stamped with `SPACE_DETACHED` (`0b11`); see
///   [`ProcessSlab`] for its allocation origins.
///
/// Raw immediate values must have no heap references. Inline packets must contain
/// a valid detached term within the first `len` words. See [`ProcessSlab`] for slab
/// construction requirements.
#[derive(Clone, Debug)]
pub enum DetachedTerm {
    Immediate(RawWord),
    InlineWords {
        root: RawWord,
        len: u8,
        words: [RawWord; 4],
    },
    Slab(ProcessSlab),
}

// Every message carries one; a handle-free message pays one empty pointer for custody.
const _: () = assert!(core::mem::size_of::<DetachedTerm>() == 64);

impl DetachedTerm {
    #[inline(always)]
    pub const fn immediate(word: RawWord) -> Self {
        Self::Immediate(word)
    }

    #[inline(always)]
    pub const fn as_atom(&self) -> Option<u32> {
        match self {
            Self::Immediate(w) => w.as_atom(),
            _ => None,
        }
    }

    /// A copy that shares no off-heap binary with `self`: each owned binary is
    /// copied into a fresh buffer allocated by the caller. A term leaving a
    /// quota-bounded isolate goes out this way, so the isolate's buffers are
    /// released with the isolate's copy, where its quota sees the release.
    /// Snapshot-borrowed binaries own no buffer and stay shared. A binary the
    /// term references many times is copied once.
    #[must_use]
    pub fn with_own_binaries(&self) -> Self {
        let Self::Slab(slab) = self else {
            return self.clone();
        };
        let mut copy = slab.clone();
        let mut copies: HashMap<*const TrackedBinBox, Arc<TrackedBinBox>> = HashMap::new();
        for bin in copy.shared_bins.iter_mut() {
            if !bin.is_snapshot_borrowed() {
                let own = copies.entry(Arc::as_ptr(bin)).or_insert_with(|| {
                    Arc::new(bin.prefix(bin.len()).expect("a whole-length prefix"))
                });
                *bin = Arc::clone(own);
            }
        }
        Self::Slab(copy)
    }

    /// Deep-copies `word` out of `src` into a self-contained `DetachedTerm`, literals
    /// included, as OTP's `copy_struct` does for signals such as exit reasons: every
    /// edge to a shared subterm gets its own copy, since OTP builds without
    /// sharing-preserving copy.
    ///
    /// # Panics
    ///
    /// If `word` does not name a valid term in `src`, a VM invariant violation; see
    /// [`Self::try_from_owner`] for callers that copy words they do not own.
    pub fn from_owner(src: &mut RegionOwner, word: RawWord) -> Self {
        Self::from_owner_within(src, word, usize::MAX)
            .expect("an unbounded copy is never too large")
    }

    /// [`Self::from_owner`], giving up before the copy passes `max_words` words.
    /// The budget covers the slab and the binary prefixes the copy makes, in
    /// words rounded up. The copy admits each object before allocating it, inside
    /// its single walk, so a term made of many references to one subterm costs at
    /// most `max_words` words to refuse. Doubling never grows the slab past
    /// `max_words`, but its unused capacity is real memory: a later copy budgeted
    /// from what a quota has left can be refused although both terms fit exactly.
    ///
    /// # Errors
    ///
    /// [`TermTooLarge`] when the copy needs more than `max_words` words.
    ///
    /// # Panics
    ///
    /// As [`Self::from_owner`].
    pub fn from_owner_within(
        src: &mut RegionOwner,
        word: RawWord,
        max_words: usize,
    ) -> Result<Self, TermTooLarge> {
        match Self::detach(src, word, false, max_words) {
            Ok(term) => Ok(term),
            Err(DetachStop::TooLarge) => Err(TermTooLarge),
            Err(DetachStop::Malformed) => {
                panic!("a valid term in DetachedTerm::from_owner")
            }
        }
    }

    /// [`Self::from_owner`], returning an error for invalid coordinates, layouts
    /// or binary indices encountered while copying. The term must be acyclic.
    /// A failed copy leaves term bytes intact. Writable binaries visited before
    /// the error may have been frozen into shared backing.
    pub fn try_from_owner(src: &mut RegionOwner, word: RawWord) -> Result<Self, MalformedTerm> {
        Self::detach(src, word, false, usize::MAX).map_err(|_| MalformedTerm)
    }

    /// Copies `word` out of `src` for a message or a spawn's arguments, which share
    /// literals with the sender instead of copying them (`copy_shared_perform` without
    /// `copy_literals`, erl_message.c and erl_process.c). The slab keeps `src`'s literal
    /// snapshot, and materializing it makes the receiver adopt that snapshot.
    pub fn from_owner_sharing_literals(src: &mut RegionOwner, word: RawWord) -> Self {
        Self::from_owner_sharing_literals_within(src, word, usize::MAX)
            .expect("an unbounded copy is never too large")
    }

    /// [`Self::from_owner_sharing_literals`], giving up before the copy passes `max_words` words.
    ///
    /// # Errors
    ///
    /// [`TermTooLarge`] when the copy needs more than `max_words` words.
    ///
    /// # Panics
    ///
    /// As [`Self::from_owner`].
    pub fn from_owner_sharing_literals_within(
        src: &mut RegionOwner,
        word: RawWord,
        max_words: usize,
    ) -> Result<Self, TermTooLarge> {
        match Self::detach(src, word, true, max_words) {
            Ok(term) => Ok(term),
            Err(DetachStop::TooLarge) => Err(TermTooLarge),
            Err(DetachStop::Malformed) => {
                panic!("a valid term in DetachedTerm::from_owner_sharing_literals")
            }
        }
    }

    fn detach(
        src: &mut RegionOwner,
        word: RawWord,
        share_literals: bool,
        max_words: usize,
    ) -> Result<Self, DetachStop> {
        let tag = word.tag();
        if !word.is_direct_ptr() && tag != TAG_OVERFLOW {
            return Ok(Self::Immediate(word));
        }
        if share_literals && word.is_direct_ptr() && word.ptr_space() == SPACE_LITERAL {
            let mut custody = SlabCustody::default();
            custody.set_literals(&src.lit);
            custody.keep_active_area(&src.lit, word.ptr_index());
            return Ok(Self::Slab(ProcessSlab {
                words: Vec::new_in(OriginAlloc::new()),
                shared_bins: Vec::new_in(OriginAlloc::new()),
                custody,
                root: word,
            }));
        }

        // Fast inline `<= 4`-word probe (`0` heap allocations!), supporting
        // both immediate-only nodes and nested `SPACE_DETACHED` relative pointers
        // (e.g. `{Ref}`, `[Ref]`, `[[X]]`, `{{X}}`) with no literals, refc bins,
        // or cold handles.
        if word.is_direct_ptr()
            && let Some(inline) = try_detach_inline_4(src, word, share_literals)
        {
            if inline.heap_words() > max_words {
                return Err(DetachStop::TooLarge);
            }
            return Ok(inline);
        }

        let mut out = SlabBuilder {
            words: Vec::with_capacity_in(16, OriginAlloc::new()),
            shared_bins: Vec::new_in(OriginAlloc::new()),
            custody: SlabCustody::default(),
            share_literals,
            shares_literal: false,
            keeps_active_area: false,
            max_words,
            bin_words: 0,
            stop: None,
        };
        let root = copy_owner_to_slab(src, word, &mut out);
        if let Some(stop) = out.stop {
            return Err(stop);
        }
        if out.shares_literal {
            out.custody.set_literals(&src.lit);
        }
        Ok(Self::Slab(ProcessSlab {
            words: out.words,
            shared_bins: out.shared_bins,
            custody: out.custody,
            root,
        }))
    }

    /// Runs `f` on a read view of `self` in place, without copying the term onto
    /// a heap: a slab's words are read as they are and its binaries through a
    /// table of shared handles.
    pub fn with_read<R>(
        &self,
        f: impl for<'turn> FnOnce(&TurnRead<'_, 'turn>, BrandWord<'turn>) -> R,
    ) -> R {
        let mut bins = OffHeapBinTable::new();
        let (literals, detached, root): (&[RawWord], &[RawWord], RawWord) = match self {
            Self::Immediate(word) => (&[], &[], *word),
            Self::InlineWords { root, len, words } => {
                (&[], &words[..(*len as usize).min(4)], *root)
            }
            Self::Slab(slab) => {
                for bin in &slab.shared_bins {
                    bins.alloc_shared_arc(Arc::clone(bin));
                }
                (slab.custody.literal_words(), &slab.words, slab.root)
            }
        };
        let read = TurnRead::new([&[], &[], literals, detached], &bins);
        f(&read, BrandWord::from_raw_unchecked_brand(root))
    }

    /// Materializes `self` onto `dst.young`, returning the relocated `RawWord` on `dst`.
    /// `dst` takes its own custody of any cold handle, as a delivered message's copy does.
    /// Expects a valid packet as described by [`DetachedTerm`] and [`ProcessSlab`].
    pub fn materialize_into(&self, dst: &mut RegionOwner) -> RawWord {
        match self {
            Self::Immediate(w) => *w,
            Self::InlineWords { root, len, words } => {
                materialize_inline_words(dst, *root, *len, words)
            }
            Self::Slab(slab) => {
                for cold in slab.custody.iter() {
                    dst.cold.insert_clone(cold);
                }
                let mut cx = SlabCopy::new(slab);
                if let Some(lit) = slab.custody.literals() {
                    dst.adopt_literals(lit);
                }
                let rescued = cx.rescued_words(slab);
                dst.reserve_young(slab.words.len() + rescued);
                materialize_slab_into(dst, slab, &mut cx)
            }
        }
    }

    /// The words materializing `self` allocates on a heap at most: a slab can also
    /// hold objects its root does not reach. Copies of literals out of an area being
    /// released come on top.
    #[must_use]
    pub fn heap_words(&self) -> usize {
        match self {
            Self::Immediate(_) => 0,
            Self::InlineWords { len, .. } => (*len as usize).min(4),
            Self::Slab(slab) => slab.words.len(),
        }
    }

    /// Delivers a valid [`DetachedTerm`] as a message onto `dst.young`.
    pub fn materialize_message(self, dst: &mut RegionOwner) -> RawWord {
        self.materialize_owned(dst, |dst, copy_words| {
            dst.reserve_young(copy_words);
        })
    }

    /// Delivers `self` onto `dst.young` like [`Self::materialize_into`], moving the slab's
    /// cold-handle custody into `dst` instead of cloning it. `reserve` first makes room
    /// for the words the copy takes at most.
    fn materialize_owned(
        self,
        dst: &mut RegionOwner,
        reserve: impl FnOnce(&mut RegionOwner, usize),
    ) -> RawWord {
        match self {
            Self::Slab(slab) => {
                let root = {
                    let mut cx = SlabCopy::new(&slab);
                    reserve(dst, slab.words.len() + cx.rescued_words(&slab));
                    if let Some(lit) = slab.custody.literals() {
                        dst.adopt_literals(lit);
                    }
                    materialize_slab_into(dst, &slab, &mut cx)
                };
                for cold in slab.custody {
                    dst.cold.insert(cold);
                }
                root
            }
            Self::Immediate(word) => {
                reserve(dst, 0);
                word
            }
            Self::InlineWords { root, len, words } => {
                let count = (len as usize).min(4);
                reserve(dst, count);
                materialize_inline_words(dst, root, len, &words)
            }
        }
    }
}

/// Attempts to detach a small (`<= 4`-word) tree containing no `RefcBin`,
/// `ColdHandle`, or shared `SPACE_LITERAL` pointers directly into
/// [`DetachedTerm::InlineWords`] with zero heap allocations.
fn try_detach_inline_4(
    src: &RegionOwner,
    root_src: RawWord,
    share_literals: bool,
) -> Option<DetachedTerm> {
    let mut words = [RawWord::nil(); 4];
    let mut len = 0usize;
    let mut stack = [(0usize, RawWord::nil()); 4];
    let mut sp = 0usize;

    let copy_one = |w: RawWord,
                    words: &mut [RawWord; 4],
                    len: &mut usize,
                    stack: &mut [(usize, RawWord); 4],
                    sp: &mut usize|
     -> Option<RawWord> {
        if w.tag() == TAG_OVERFLOW {
            return None;
        }
        if !w.is_direct_ptr() {
            return Some(w);
        }
        if share_literals && w.ptr_space() == SPACE_LITERAL {
            return None;
        }
        let ptr_tag = w.tag();
        if ptr_tag == TAG_CONS {
            if *len + 2 > 4 {
                return None;
            }
            let dst = *len;
            let h = read_owner_word(src, w, 0)?;
            let t = read_owner_word(src, w, 1)?;
            words[dst] = h;
            words[dst + 1] = t;
            *len = dst + 2;
            if t.tag() == TAG_OVERFLOW || h.tag() == TAG_OVERFLOW {
                return None;
            }
            if t.is_direct_ptr() {
                if *sp >= 4 {
                    return None;
                }
                stack[*sp] = (dst + 1, t);
                *sp += 1;
            }
            if h.is_direct_ptr() {
                if *sp >= 4 {
                    return None;
                }
                stack[*sp] = (dst, h);
                *sp += 1;
            }
            return Some(RawWord::direct(TAG_CONS, SPACE_DETACHED, dst));
        }
        let hdr = read_owner_word(src, w, 0)?;
        let layout = decode_header_layout(hdr.0)?;
        if layout.marks_refc_bin
            || (hdr.0 & HDR_SUBTAG_MASK) == HDR_COLD_HANDLE
            || *len + layout.total_words > 4
        {
            return None;
        }
        let dst = *len;
        for off in 0..layout.total_words {
            let field = read_owner_word(src, w, off)?;
            words[dst + off] = field;
            if off >= layout.traced_start && off < layout.traced_end {
                if field.tag() == TAG_OVERFLOW {
                    return None;
                }
                if field.is_direct_ptr() {
                    if *sp >= 4 {
                        return None;
                    }
                    stack[*sp] = (dst + off, field);
                    *sp += 1;
                }
            }
        }
        *len = dst + layout.total_words;
        Some(RawWord::direct(ptr_tag, SPACE_DETACHED, dst))
    };

    let root = copy_one(root_src, &mut words, &mut len, &mut stack, &mut sp)?;
    while sp > 0 {
        sp -= 1;
        let (patch_idx, child_src) = stack[sp];
        words[patch_idx] = copy_one(child_src, &mut words, &mut len, &mut stack, &mut sp)?;
    }
    Some(DetachedTerm::InlineWords {
        root,
        len: len as u8,
        words,
    })
}

/// Copies `InlineWords` onto `dst.young`, rebasing both `root` and any traced
/// internal `SPACE_DETACHED` pointers without touching untagged payload words.
fn materialize_inline_words(
    dst: &mut RegionOwner,
    root: RawWord,
    len: u8,
    words: &[RawWord; 4],
) -> RawWord {
    let count = (len as usize).min(4);
    let base = dst.alloc_young(count);
    dst.young[base..base + count].copy_from_slice(&words[..count]);
    if !root.is_direct_ptr() || root.ptr_space() != SPACE_DETACHED {
        return root;
    }
    let mut visited_mask = 0u8;
    let mut stack = [RawWord::nil(); 4];
    let mut sp = 1usize;
    stack[0] = root;
    while sp > 0 {
        sp -= 1;
        let w = stack[sp];
        let idx = w.ptr_index();
        if idx >= count || (visited_mask & (1u8 << idx)) != 0 {
            continue;
        }
        visited_mask |= 1u8 << idx;
        if w.tag() == TAG_CONS {
            for off in 0..2 {
                let child = dst.young[base + idx + off];
                if child.is_direct_ptr() && child.ptr_space() == SPACE_DETACHED {
                    dst.young[base + idx + off] =
                        RawWord::direct(child.tag(), SPACE_YOUNG, base + child.ptr_index());
                    if sp < 4 {
                        stack[sp] = child;
                        sp += 1;
                    }
                }
            }
        } else {
            let hdr = dst.young[base + idx];
            if let Some(layout) = decode_header_layout(hdr.0) {
                for off in layout.traced_start..layout.traced_end {
                    let child = dst.young[base + idx + off];
                    if child.is_direct_ptr() && child.ptr_space() == SPACE_DETACHED {
                        dst.young[base + idx + off] =
                            RawWord::direct(child.tag(), SPACE_YOUNG, base + child.ptr_index());
                        if sp < 4 {
                            stack[sp] = child;
                            sp += 1;
                        }
                    }
                }
            }
        }
    }
    RawWord::direct(root.tag(), SPACE_YOUNG, base + root.ptr_index())
}

#[inline(always)]
fn is_heap_ref(w: RawWord) -> bool {
    w.is_direct_ptr() || w.tag() == TAG_OVERFLOW
}

#[inline(always)]
fn heap_ref_tag(w: RawWord) -> Option<u64> {
    if w.is_direct_ptr() {
        Some(w.tag())
    } else {
        w.as_overflow_ref().map(|(tag, _)| tag)
    }
}

#[inline(always)]
fn read_owner_word(src: &RegionOwner, ptr: RawWord, off: usize) -> Option<RawWord> {
    owner_ref_slice(src, ptr)?.get(off).copied()
}

#[inline(always)]
fn owner_ref_slice(src: &RegionOwner, ptr: RawWord) -> Option<&[RawWord]> {
    if !ptr.is_direct_ptr() {
        return None;
    }
    let idx = ptr.ptr_index();
    match ptr.ptr_space() {
        SPACE_YOUNG => src.young.get(idx..src.young_top),
        SPACE_OLD => src.old.get(idx..src.old_top),
        SPACE_LITERAL => src.lit.get(idx..),
        _ => None,
    }
}

/// A word that names no valid term in the heap it was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MalformedTerm;

/// A term whose copy needs more words than the copy was allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermTooLarge;

/// Why [`copy_owner_to_slab`] stopped before finishing its copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetachStop {
    /// A word did not name a valid object in `src`: an invalid header or an
    /// unknown off-heap binary.
    Malformed,
    /// The copy needed more than [`SlabBuilder::max_words`].
    TooLarge,
}

/// The slab [`copy_owner_to_slab`] builds, and how it treats literals.
struct SlabBuilder {
    words: ProcWordVec,
    shared_bins: ProcBinVec,
    custody: SlabCustody,
    /// Keep `SPACE_LITERAL` pointers instead of copying what they name.
    share_literals: bool,
    /// The slab holds at least one shared literal pointer.
    shares_literal: bool,
    /// The slab took the carriers of the area being released, sharing a literal in it.
    keeps_active_area: bool,
    /// The most words the copy may take: its slab words, plus the binary
    /// prefixes it copies, rounded up to words.
    max_words: usize,
    /// Words of `max_words` taken by binary prefix copies.
    bin_words: usize,
    /// Set when the copy stops early; the slab is then incomplete.
    stop: Option<DetachStop>,
}

impl SlabBuilder {
    /// Admits `words` more slab words and a binary prefix copy of `bin_words`
    /// words before either is allocated. The budget covers the slab's reserved
    /// capacity, not just its length, plus every prefix copied so far: a prefix
    /// that needs room the slab has reserved but not used shrinks the slab first.
    /// The slab doubles as `Vec` does but never past what the prefixes leave.
    /// Past the budget the copy stops with [`DetachStop::TooLarge`] and this
    /// returns `false`.
    #[inline(always)]
    fn admit(&mut self, words: usize, bin_words: usize) -> bool {
        let len = self.words.len();
        let need = len + words;
        let bins = self.bin_words + bin_words;
        if need + bins > self.max_words {
            self.stop = Some(DetachStop::TooLarge);
            return false;
        }
        self.bin_words = bins;
        let room = self.max_words - bins;
        if self.words.capacity() > room {
            self.words.shrink_to(room);
        }
        if need > self.words.capacity() {
            let target = (self.words.capacity() * 2).min(room).max(need);
            self.words.reserve_exact(target - len);
        }
        true
    }

    #[inline]
    fn malformed(&mut self) -> RawWord {
        self.stop = Some(DetachStop::Malformed);
        RawWord::nil()
    }

    #[inline]
    fn shares(&self, word: RawWord) -> bool {
        self.share_literals && word.is_direct_ptr() && word.ptr_space() == SPACE_LITERAL
    }

    /// Records that the slab keeps the literal pointer `word` into `lit`.
    #[inline]
    fn share(&mut self, lit: &LiteralSnapshot, word: RawWord) {
        self.shares_literal = true;
        if !self.keeps_active_area {
            self.keeps_active_area = self.custody.keep_active_area(lit, word.ptr_index());
        }
    }
}

/// Small stack-backed worklist that avoids heap allocation for shallow terms
/// while remaining unbounded in depth (spilling to `Vec` past `N` items).
struct SmallWorklist<T: Copy, const N: usize> {
    inline: [T; N],
    len: usize,
    overflow: Vec<T>,
}

impl<T: Copy, const N: usize> SmallWorklist<T, N> {
    #[inline]
    fn new(zero: T) -> Self {
        Self {
            inline: [zero; N],
            len: 0,
            overflow: Vec::new(),
        }
    }

    #[inline(always)]
    fn push(&mut self, item: T) {
        if self.len < N {
            self.inline[self.len] = item;
            self.len += 1;
        } else {
            self.overflow.push(item);
        }
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<T> {
        if let Some(item) = self.overflow.pop() {
            return Some(item);
        }
        if self.len > 0 {
            self.len -= 1;
            Some(self.inline[self.len])
        } else {
            None
        }
    }
}

/// Iteratively copies `word` into `out` without native call-stack recursion.
/// Expands non-literal sharing (`copy_struct_litopt`): every edge to a shared
/// subterm is copied and followed again, so the work tracks the expanded tree,
/// not the source DAG. The worklist spills to a `Vec` past 16 pending edges.
/// Shares literals when `out.share_literals` is set. Stops at the first
/// malformed word or before the copy passes `out.max_words`.
fn copy_owner_to_slab(src: &mut RegionOwner, root_word: RawWord, out: &mut SlabBuilder) -> RawWord {
    let mut work: SmallWorklist<(usize, RawWord), 16> =
        SmallWorklist::new((0usize, RawWord::nil()));

    let root = copy_owner_node_to_slab(src, root_word, out, &mut work);
    while out.stop.is_none()
        && let Some((patch_idx, child_word)) = work.pop()
    {
        let copied = copy_owner_node_to_slab(src, child_word, out, &mut work);
        out.words[patch_idx] = copied;
    }
    root
}

fn copy_owner_node_to_slab(
    src: &mut RegionOwner,
    word: RawWord,
    out: &mut SlabBuilder,
    work: &mut SmallWorklist<(usize, RawWord), 16>,
) -> RawWord {
    let Some(ptr_tag) = heap_ref_tag(word) else {
        return word;
    };
    if out.shares(word) {
        out.share(&src.lit, word);
        return word;
    }
    if ptr_tag == TAG_CONS {
        let first_dst = out.words.len();
        let mut cur = word;
        let mut prev_tail_slot: Option<usize> = None;
        while heap_ref_tag(cur) == Some(TAG_CONS) && !out.shares(cur) {
            let Some(&[h, t]) = owner_ref_slice(src, cur).and_then(|s| s.first_chunk::<2>()) else {
                return out.malformed();
            };
            if !out.admit(2, 0) {
                return RawWord::nil();
            }
            let dst = out.words.len();
            if let Some(tail_slot) = prev_tail_slot {
                out.words[tail_slot] = RawWord::direct(TAG_CONS, SPACE_DETACHED, dst);
            }
            out.words.push(h);
            out.words.push(t);
            if is_heap_ref(h) {
                if out.shares(h) {
                    out.share(&src.lit, h);
                } else {
                    work.push((dst, h));
                }
            }
            prev_tail_slot = Some(dst + 1);
            cur = t;
        }
        if let Some(tail_slot) = prev_tail_slot
            && is_heap_ref(cur)
        {
            if out.shares(cur) {
                out.share(&src.lit, cur);
            } else {
                work.push((tail_slot, cur));
            }
        }
        return RawWord::direct(TAG_CONS, SPACE_DETACHED, first_dst);
    }

    let Some(tail) = owner_ref_slice(src, word) else {
        return out.malformed();
    };
    let Some(&hdr) = tail.first() else {
        return out.malformed();
    };
    let Some(layout) = decode_header_layout(hdr.0) else {
        return out.malformed();
    };
    if layout.marks_refc_bin {
        let byte_len = RawWord::header_payload(hdr.0);
        let Some(&bin_w) = tail.get(1) else {
            return out.malformed();
        };
        let src_bin_id = bin_w.0 as u32;
        let copy_words = src
            .bins
            .freeze_copy_bytes(src_bin_id, byte_len)
            .div_ceil(size_of::<RawWord>());
        if !out.admit(2, copy_words) {
            return RawWord::nil();
        }
        let Some(arc) = src.bins.freeze_to_shared(src_bin_id, byte_len) else {
            return out.malformed();
        };
        let slab_bin_id = out.shared_bins.len() as u32;
        out.shared_bins.push(arc);
        let dst_idx = out.words.len();
        out.words.push(RawWord::refc_bin_header(byte_len));
        out.words.push(RawWord(slab_bin_id as u64));
        return RawWord::direct(ptr_tag, SPACE_DETACHED, dst_idx);
    }

    let Some(obj_slice) = tail.get(..layout.total_words) else {
        return out.malformed();
    };
    if !out.admit(obj_slice.len(), 0) {
        return RawWord::nil();
    }
    if layout.total_words == 2
        && let Some((slot, generation)) = cold_handle_key(&[obj_slice[0], obj_slice[1]])
    {
        for_each_cold_carrier(&src.lit, &src.cold, word, slot, generation, |cold| {
            out.custody.push_unique(cold);
        });
    }
    let dst_idx = out.words.len();
    out.words.extend_from_slice(obj_slice);
    for off in layout.traced_start..layout.traced_end {
        let field = out.words[dst_idx + off];
        if is_heap_ref(field) {
            if out.shares(field) {
                out.share(&src.lit, field);
            } else {
                work.push((dst_idx + off, field));
            }
        }
    }
    RawWord::direct(ptr_tag, SPACE_DETACHED, dst_idx)
}

/// The state of one slab's materialization: only tracks literals the slab may
/// no longer share (zero `HashMap` allocation in the common case).
struct SlabCopy<'s> {
    rescue: Option<LiteralRescue<'s>>,
}

impl<'s> SlabCopy<'s> {
    /// The words copying `slab`'s root rescues out of released literal areas
    /// ([`LiteralRescue`]), deciding which literals it copies.
    fn rescued_words(&mut self, slab: &ProcessSlab) -> usize {
        let Some(rescue) = self.rescue.as_mut() else {
            return 0;
        };
        let (mut reached, mut placed) = (HashSet::new(), HashSet::new());
        let mut stack = vec![slab.root];
        let mut words = 0;
        while let Some(word) = stack.pop() {
            if !word.is_direct_ptr() {
                continue;
            }
            if word.ptr_space() == SPACE_LITERAL {
                words += rescue.rescued_words(word, &mut placed);
                continue;
            }
            if !reached.insert(word.0) {
                continue;
            }
            let idx = word.ptr_index();
            if word.tag() == TAG_CONS {
                stack.extend_from_slice(&slab.words[idx..idx + 2]);
                continue;
            }
            let layout =
                decode_header_layout(slab.words[idx].0).expect("valid header in ProcessSlab");
            if !layout.marks_refc_bin {
                stack.extend_from_slice(
                    &slab.words[idx + layout.traced_start..idx + layout.traced_end],
                );
            }
        }
        words
    }

    fn new(slab: &'s ProcessSlab) -> Self {
        let rescue = slab
            .custody
            .literals()
            .filter(|lit| lit.needs_release_check())
            .map(|snapshot| LiteralRescue {
                snapshot,
                decided: HashMap::new(),
                memo: HashMap::new(),
            });
        Self { rescue }
    }
}

/// Compact visited-index bitset: zero heap allocations for slabs `<= 256` words,
/// falling back to a packed `Vec<u64>` (`1` bit per slab word) for larger slabs.
enum SlabVisited {
    Inline([u64; 4]),
    Heap(Vec<u64>),
}

impl SlabVisited {
    #[inline]
    fn new(word_count: usize) -> Self {
        if word_count <= 256 {
            Self::Inline([0u64; 4])
        } else {
            Self::Heap(vec![0u64; word_count.div_ceil(64)])
        }
    }

    /// Marks `idx` visited, returning `true` if it was newly visited.
    #[inline(always)]
    fn insert(&mut self, idx: usize) -> bool {
        let word_i = idx >> 6;
        let bit = 1u64 << (idx & 63);
        let slot = match self {
            Self::Inline(arr) => &mut arr[word_i],
            Self::Heap(vec) => &mut vec[word_i],
        };
        if (*slot & bit) != 0 {
            false
        } else {
            *slot |= bit;
            true
        }
    }
}

/// The cold-handle carriers and binary payloads a literal's copy takes from its block.
type LiteralSources = (Arc<[ColdRef]>, Arc<LiteralBinCache>);

/// Copies the shared literals of a slab that were retired since its sender shared them
/// out of the slab's own snapshot, so the receiver never holds a pointer into an area
/// being released or already freed ([`dreamvm_core_heap::literal_pool`]). OTP copies
/// such literals at the send instead (`in_literal_purge_area`, copy.c).
struct LiteralRescue<'s> {
    snapshot: &'s LiteralSnapshot,
    /// For each literal the slab names, by index, the sources of its copy, or `None`
    /// when it stays shared. Decided once, so a copy takes exactly the words it was
    /// sized for even while the pool starts releasing another area.
    decided: HashMap<usize, Option<LiteralSources>>,
    memo: HashMap<usize, RawWord>,
}

impl LiteralRescue<'_> {
    fn sources(&mut self, idx: usize) -> Option<&LiteralSources> {
        let snapshot = self.snapshot;
        self.decided
            .entry(idx)
            .or_insert_with(|| {
                snapshot
                    .release_hazards()
                    .and_then(|hazards| hazards.must_copy(idx).then(|| hazards.block_sources(idx)))
            })
            .as_ref()
    }

    /// The words [`Self::rescue`] places for `word`, given the literals in `seen`
    /// are already placed.
    fn rescued_words(&mut self, word: RawWord, seen: &mut HashSet<usize>) -> usize {
        if self.sources(word.ptr_index()).is_none() {
            return 0;
        }
        literal_copy_words(self.snapshot, word, seen)
    }

    fn rescue(&mut self, dst: &mut RegionOwner, word: RawWord) -> RawWord {
        let Some((cold, bins)) = self.sources(word.ptr_index()).cloned() else {
            return word;
        };
        let src = LiteralSource {
            words: self.snapshot,
            cold: &cold,
            bins: &bins,
        };
        copy_literal_term(
            dst,
            CopyTarget::Young { charge: true },
            src,
            word,
            Some(&mut self.memo),
        )
    }
}

/// Materializes `slab` onto `dst.young` via a single linear `copy_from_slice`
/// followed by in-place structured pointer rebasing. For slabs of at most 256
/// words the visited set is inline, and the worklist stays inline until it
/// holds more than 32 pending words. Growing `dst.young`, registering the
/// slab's ref-counted binaries in `dst`'s binary table, and rescuing literals
/// out of a released area (`cx.rescue`, which uses maps) allocate separately.
fn materialize_slab_into(
    dst: &mut RegionOwner,
    slab: &ProcessSlab,
    cx: &mut SlabCopy<'_>,
) -> RawWord {
    let root = slab.root;
    if !root.is_direct_ptr() {
        return root;
    }
    if root.ptr_space() == SPACE_LITERAL {
        return match cx.rescue.as_mut() {
            Some(rescue) => rescue.rescue(dst, root),
            None => root,
        };
    }

    let n = slab.words.len();
    let base = dst.alloc_young(n);
    dst.young[base..base + n].copy_from_slice(&slab.words);

    let mut visited = SlabVisited::new(n);
    let mut work: SmallWorklist<RawWord, 32> = SmallWorklist::new(RawWord::nil());
    work.push(root);

    while let Some(w) = work.pop() {
        let idx = w.ptr_index();
        if !visited.insert(idx) {
            continue;
        }
        if w.tag() == TAG_CONS {
            let mut cur_idx = idx;
            loop {
                let h = dst.young[base + cur_idx];
                if h.is_direct_ptr() {
                    let sp = h.ptr_space();
                    if sp == SPACE_DETACHED {
                        let h_idx = h.ptr_index();
                        dst.young[base + cur_idx] =
                            RawWord::direct(h.tag(), SPACE_YOUNG, base + h_idx);
                        work.push(h);
                    } else if sp == SPACE_LITERAL
                        && let Some(rescue) = cx.rescue.as_mut()
                    {
                        dst.young[base + cur_idx] = rescue.rescue(dst, h);
                    }
                }
                let t = dst.young[base + cur_idx + 1];
                if t.is_direct_ptr() {
                    let sp = t.ptr_space();
                    if sp == SPACE_DETACHED {
                        let t_idx = t.ptr_index();
                        dst.young[base + cur_idx + 1] =
                            RawWord::direct(t.tag(), SPACE_YOUNG, base + t_idx);
                        if t.tag() == TAG_CONS && visited.insert(t_idx) {
                            cur_idx = t_idx;
                            continue;
                        }
                        work.push(t);
                    } else if sp == SPACE_LITERAL
                        && let Some(rescue) = cx.rescue.as_mut()
                    {
                        dst.young[base + cur_idx + 1] = rescue.rescue(dst, t);
                    }
                }
                break;
            }
            continue;
        }

        let hdr = dst.young[base + idx];
        let layout = decode_header_layout(hdr.0).expect("valid header in ProcessSlab");
        if layout.marks_refc_bin {
            let byte_len = RawWord::header_payload(hdr.0);
            let slab_bin_id = dst.young[base + idx + 1].0 as usize;
            let arc = Arc::clone(&slab.shared_bins[slab_bin_id]);
            let dst_bin_id = dst.bins.alloc_shared_arc(arc);
            dst.note_refc_bin_young(byte_len);
            dst.young[base + idx + 1] = RawWord(dst_bin_id as u64);
            continue;
        }

        for off in layout.traced_start..layout.traced_end {
            let field = dst.young[base + idx + off];
            if field.is_direct_ptr() {
                let sp = field.ptr_space();
                if sp == SPACE_DETACHED {
                    let f_idx = field.ptr_index();
                    dst.young[base + idx + off] =
                        RawWord::direct(field.tag(), SPACE_YOUNG, base + f_idx);
                    work.push(field);
                } else if sp == SPACE_LITERAL
                    && let Some(rescue) = cx.rescue.as_mut()
                {
                    dst.young[base + idx + off] = rescue.rescue(dst, field);
                }
            }
        }
    }

    RawWord::direct(root.tag(), SPACE_YOUNG, base + root.ptr_index())
}

// ============================================================================
// Cross-Scheduler MPSC `SignalEnvelope`, `Doorbell`, & `PidSlotDirectory`
// ============================================================================

/// Asynchronous per-actor debug gate mutation (`dreamvm_debug` / DAP).
///
/// Enabling builds the actor's cold debug state; disabling clears its gate and
/// any state already there without building it. Arming the shadow stack again
/// starts a fresh ring (its history resets), while arming state lineage again
/// keeps the existing ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugControlOp {
    ArmShadow {
        head_cap: usize,
        tail_cap: usize,
        backtrace_depth: Option<u32>,
        include_in_beam_stacktrace: bool,
    },
    DisarmShadow,
    ArmBreak {
        on: bool,
    },
    ArmStateLineage {
        on: bool,
    },
    ArmCausal {
        token: Option<crate::CausalToken>,
    },
}

/// Causal cross-scheduler OTP signal envelope queued on a target `PidSlot`.
#[derive(Debug)]
pub enum SignalEnvelope {
    Message {
        from: RawWord,
        payload: DetachedTerm,
    },
    TracedMessage {
        from: RawWord,
        payload: DetachedTerm,
        seq_token: DetachedSeqTraceToken,
    },
    CausalMessage {
        from: RawWord,
        payload: DetachedTerm,
        seq_token: Option<DetachedSeqTraceToken>,
        causal_token: Box<crate::CausalToken>,
    },
    InitCausalToken {
        token: Box<crate::CausalToken>,
    },
    AliasReply {
        from: RawWord,
        alias_ref: u64,
        payload: DetachedTerm,
        priority_send: bool,
        seq_token: Option<DetachedSeqTraceToken>,
    },
    CausalAliasReply {
        from: RawWord,
        alias_ref: u64,
        payload: DetachedTerm,
        priority_send: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        causal_token: Box<crate::CausalToken>,
    },
    SetTrace {
        caller: RawWord,
        /// The dynamic session being changed (`None` for legacy `erlang:trace/3`).
        session: Option<i64>,
        how: bool,
        mask: u32,
        explicit_tracer: Option<RawWord>,
        /// `trace/3` on another process waits for the change: OTP makes it under
        /// the tracee's lock before returning (`erts_internal_trace_4`,
        /// erl_bif_trace.c), so the tracee answers `caller` with
        /// [`Self::TraceChanged`] once it applies it, or once it is gone.
        acknowledge: bool,
    },
    /// A tracee applied a [`Self::SetTrace`] this process asked it to acknowledge.
    TraceChanged,
    /// `erts_trace_cleaner:send_trace_clean_signal/1` (`handle_trace_clean_rpc`,
    /// erl_bif_trace.c): drop this process's entries for the sessions of the
    /// cleaner's round `round`, then send the cleaner this pid as the ack. A
    /// signal that outlives its round only acknowledges.
    TraceClean {
        cleaner: RawWord,
        round: u64,
    },
    InitSeqToken {
        clock: u64,
        lastcnt: u64,
        token: DetachedSeqTraceToken,
    },
    Link {
        from: RawWord,
    },
    Unlink {
        from: RawWord,
        unlink_id: u64,
    },
    Monitor {
        observer: RawWord,
        monitor_ref: u64,
        named_target_atom: u32,
    },
    Demonitor {
        observer: RawWord,
        monitor_ref: u64,
    },
    Down {
        monitor_ref: u64,
        dead_pid: RawWord,
        named_target_atom: u32,
        reason: DetachedTerm,
    },
    /// The [`Self::Down`] of a socket an `erlang:monitor(socket, _)` watched.
    SocketDown {
        monitor_ref: u64,
        /// The `{'$socket', Handle}` the message names.
        socket: DetachedTerm,
        reason: DetachedTerm,
    },
    /// The [`Self::Down`] of a process on another node.
    RemoteDown {
        monitor_ref: u64,
        /// The external pid or `{Name, Node}` the message names.
        object: DetachedTerm,
        reason: DetachedTerm,
        /// The `{tag, Tag}` of the monitor, if it has one.
        tag: Option<DetachedTerm>,
    },
    Exit {
        from: RawWord,
        reason: DetachedTerm,
        linked: bool,
        direct_kill: bool,
        /// The `seq_trace` token a dying linked process held, which the
        /// `{'EXIT', From, Reason}` it becomes hands to the receiver.
        seq_token: Option<Box<crate::DetachedSeqTraceToken>>,
    },
    /// An exit signal from the process `link` names on another node: a linked
    /// exit (`DOP_EXIT`, or `noconnection` when the connection goes down), which
    /// acts only while that link exists, or an explicit `exit/2` (`DOP_EXIT2`).
    /// `sender` is that remote pid, which the `{'EXIT', From, Reason}` message
    /// names. A remote `kill` arrives as an [`SignalEnvelope::Exit`] with
    /// `direct_kill`.
    RemoteExit {
        link: crate::RemoteLink,
        sender: DetachedTerm,
        reason: DetachedTerm,
        linked: bool,
    },
    /// A process on another node linked to this one (`DOP_LINK`, or a remote
    /// spawn or `link/1` this process made).
    RemoteLinked {
        link: crate::RemoteLink,
    },
    /// A link to a process on another node is gone (`DOP_UNLINK_ID`, or
    /// `unlink/1` this process made).
    RemoteUnlinked {
        link: crate::RemoteLink,
    },
    /// `exit_signal/2,3` addressed to a process alias (`send_exit_signal_bif`'s
    /// `is_internal_ref` arm). The receiver acts only while the alias is active, and
    /// converts a trapped exit into a priority message only for a priority alias
    /// with the `priority` option (`handle_exit_signal`, `ERTS_SIG_ALTACT_SIG_X_ALIAS`).
    AliasExit {
        from: RawWord,
        /// The sender when it lives on another node, which `from` cannot name.
        sender: Option<DetachedTerm>,
        alias_ref: u64,
        reason: DetachedTerm,
        priority: bool,
    },
    SetGroupLeader {
        leader: DetachedTerm,
    },
    /// `erts_internal:group_leader/3`: the target sets its group leader, then answers
    /// `{Tag, true}` to `requester`, or `{Tag, badarg}` once it has exited
    /// (`handle_group_leader`, `erl_proc_sig_queue.c`).
    GroupLeaderRequest {
        leader: DetachedTerm,
        requester: RawWord,
        tag: DetachedTerm,
    },
    /// Another process registered or unregistered this one's name: a `procs` tracer
    /// of this process sees `{trace, Pid, What, Name}` (`trace_proc` in
    /// `register_process`), from this process's own tracers.
    ProcTrace {
        /// The atom `register` or `unregister`.
        what: u32,
        /// The name atom.
        name: u32,
    },
    /// `erts_internal:request_system_task(_, _, {check_process_code, ReqId, Module})`: the
    /// target sends `requester` `reply_true` if it holds the old code `old_mod_id`, otherwise
    /// `reply_false`. Both are the prebuilt `{check_process_code, ReqId, Bool}` replies.
    CheckProcessCode {
        requester: RawWord,
        old_mod_id: u32,
        reply_true: DetachedTerm,
        reply_false: DetachedTerm,
    },
    /// `erts_literal_area_collector:send_copy_request/3`: the target copies what it
    /// holds in the literal area being released and answers the collector with one of
    /// the prebuilt `{copy_literals, {AreaId, How, Pid}, Result}` replies
    /// (`erts_proc_sig_send_cla_request` and `erts_schedule_cla_gc`).
    CopyLiterals {
        requester: RawWord,
        phase: CopyLiteralsPhase,
        request: Box<CopyLiteralsRequest>,
    },
    /// `erlang:suspend_process/2` / `resume_process/1` traffic (`ERTS_MON_TYPE_SUSPEND`
    /// monitors and `ERTS_SIG_Q_OP_SYNC_SUSPEND`, `erl_process.c` / `erl_proc_sig_queue.c`).
    Suspend(SuspendSignal),
    /// `erts_internal:request_system_task` `garbage_collect` from another process:
    /// the target collects between turns and sends `reply_true`, or `reply_false`
    /// once it has exited (`noproc_res`, erl_process.c).
    GarbageCollect {
        requester: RawWord,
        major: bool,
        reply_true: DetachedTerm,
        reply_false: DetachedTerm,
    },
    /// `erlang:process_display(Pid, backtrace)` from another process: the target writes
    /// its stack dump to standard error and replies `{Tag, true}` (an
    /// `erts_proc_sig_send_rpc_request` running `process_display`, `erl_bif_info.c`).
    DisplayBacktrace {
        requester: RawWord,
        tag: DetachedTerm,
    },
    /// `process_info/1,2` from another process (`erts_proc_sig_send_process_info_request`):
    /// the target answers between its turns, in order after the requester's earlier
    /// signals. `items` is the second argument (unused for arity 1).
    ///
    /// `arity` selects the query family: `1` and `2` are `process_info`; every other
    /// value is an internal selector the scheduler defines and dispatches (such as
    /// `trace_info/2` or an `erl_debugger` inspection of a suspended process), each
    /// with its own `items` payload and reply shape. The reply is one
    /// [`Self::ProcessInfoReply`] whatever the family.
    ProcessInfoRequest {
        requester: RawWord,
        items: DetachedTerm,
        arity: u8,
    },
    /// The answer to a [`Self::ProcessInfoRequest`], or `undefined` if the target exited.
    ///
    /// Single-parked-caller invariant: a process parks on at most one outstanding
    /// `ProcessInfoRequest` (`process_info_wait`) and stays parked until its single
    /// matching reply arrives.
    ProcessInfoReply {
        result: DetachedTerm,
    },
    /// A dirty NIF job this process started has finished off the scheduler. The
    /// process re-runs the parked call, which takes the job's result.
    DirtyNifDone,
    /// The reply to the `port_control/3` call this process is parked in
    /// ([`crate::PortControlTicket`]). One for any other call is dropped.
    PortControlComplete {
        request_id: u64,
        reply: Box<crate::PortControlReply>,
    },
    /// Per-actor `SHADOW_STACK` / `DEBUG_BREAK` gate mutation (`dreamvm_debug`).
    DebugControl(DebugControlOp),
    /// Wakes a specific native activation (`(pid, activation_id)`) without clearing
    /// `parked_on_busy_port` or cancelling a child BEAM `active_timer`.
    WakeActivation {
        activation_id: u64,
    },
    PollHome,
}

/// What `erlang:monitor(socket, _)` found.
#[derive(Debug)]
pub enum SocketMonitorAttach {
    /// The socket is open and now monitored.
    Live { slot_idx: u32, generation: u32 },
    /// The socket is closed: nothing monitors it, and no signal follows.
    AlreadyClosed {
        /// The `{'$socket', Handle}` the `'DOWN'` message names, on the heap
        /// the hook was given.
        socket: RawWord,
    },
}

/// Set in a suspender's per-suspendee count (`ColdSuspendedState::suspendees`) once the
/// suspendee has applied the hold; the remaining bits count the suspender's holds.
pub const SUSPEND_HOLD_ACTIVE: u32 = 1 << 31;

/// One step of the suspend protocol between a suspender and its suspendee.
#[derive(Debug)]
pub enum SuspendSignal {
    /// The suspender's first `suspend_process` on this target: the target suspends.
    Monitor { suspender: RawWord },
    /// The suspender's count reached zero (or it exited): drop its hold.
    Demonitor { suspender: RawWord },
    /// Sent to a suspender when its suspendee exits, so `resume_process/1` fails `badarg`.
    SuspendeeGone { suspendee: RawWord },
    /// Sent to a suspender once its suspendee has applied the hold: from then on
    /// `process_info(_, suspending)` lists the hold as active rather than pending.
    Active { suspendee: RawWord },
    /// Reply `{Tag, Result}` to `requester` once every earlier signal is handled:
    /// `suspended_reply` when the target is suspended, `other_reply` otherwise
    /// (`not_suspended` for an asynchronous request and `internal_error` for a
    /// synchronous one, `sync_suspend_reply`).
    Sync {
        requester: RawWord,
        tag: DetachedTerm,
        suspended_reply: u32,
        other_reply: u32,
        /// The answer when the target is already exiting: `exited` for an asynchronous
        /// request, `badarg` for a synchronous one (`sync_suspend_reply`).
        exiting_reply: u32,
    },
}

/// Spawn specification pushed into a target scheduler's `spawn_inbox`.
pub enum SpawnTarget {
    BeamMfa {
        mod_atom: u32,
        fun_atom: u32,
        /// The argument list as the spawn received it. `erl_create_process`
        /// (erl_process.c) copies the list itself onto the new heap
        /// (`copy_struct_litopt`), and the child's call takes its elements.
        args: DetachedTerm,
        /// The list's length.
        arity: usize,
    },
    BeamOnLoad {
        mod_atom: u32,
        mod_id: u32,
        entry_pc: u32,
    },
    /// `spawn(Fun)` and its variants, which run `erlang:apply(Fun, [])`.
    BeamClosure {
        fun: DetachedTerm,
    },
    RustHome(Box<dyn AsyncActorBody>),
    RustFuture(Box<crate::homes::AsyncFutureHome>),
    RustService(Box<dyn crate::homes::ServiceHomeObj>),
    RustFiber(Box<dyn crate::homes::FiberCoroutine>),
    RustThread(Box<crate::homes::ThreadHomeHandle>),
}

pub use dreamvm_core_heap::MaxHeapSize;

#[derive(Clone, Copy, Debug, Default)]
pub struct SpawnMemOpts {
    /// `{max_heap_size, _}`; `None` takes the system default at spawn.
    pub max_heap: Option<MaxHeapSize>,
    /// `{message_queue_data, off_heap}`.
    pub off_heap_message_queue: bool,
    pub min_bin_vheap_size: u64,
    /// `{min_heap_size, N}` as the spawn rounds it; `0` takes the system minimum.
    pub min_heap_size: u64,
    /// `{fullsweep_after, N}`, or `None` to use the VM default.
    pub fullsweep_after: Option<u32>,
    /// `{scheduler, N}`: the 1-based scheduler the process is bound to, `0` unbound.
    pub bound_scheduler: u16,
    /// `{priority, P}`.
    pub priority: crate::ProcessPriority,
    /// A system process (`erts_internal:spawn_system_process/3`).
    pub system: bool,
    /// The process traps exits from its first turn. BEAM processes set it with
    /// `process_flag/2`; Rust homes request it at spawn.
    pub trap_exit: bool,
    /// `{async_dist, true}`.
    pub async_dist: bool,
}

/// A `max_heap_size` option as written. A flag it leaves out takes the system's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaxHeapRequest {
    pub size: u64,
    pub kill: Option<bool>,
    pub error_logger: Option<bool>,
    pub include_shared_binaries: Option<bool>,
}

impl MaxHeapRequest {
    #[must_use]
    pub fn resolve(self, system: MaxHeapSize) -> MaxHeapSize {
        MaxHeapSize {
            size: self.size,
            kill: self.kill.unwrap_or(system.kill),
            error_logger: self.error_logger.unwrap_or(system.error_logger),
            include_shared_binaries: self
                .include_shared_binaries
                .unwrap_or(system.include_shared_binaries),
        }
    }
}

/// The heap options of a spawn another node requested.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpawnHeapRequest {
    pub min_heap_size: Option<u64>,
    pub max_heap: Option<MaxHeapRequest>,
}

/// A [`SpawnHeapRequest`] under this node's system settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpawnHeap {
    pub young_cap: usize,
    /// As [`SpawnMemOpts::min_heap_size`].
    pub min_heap_size: u64,
    pub max_heap: MaxHeapSize,
}

/// Resolves a [`SpawnHeapRequest`], or returns `None` for a bad option.
pub type SpawnHeapResolver = Box<dyn Fn(SpawnHeapRequest) -> Option<SpawnHeap> + Send + Sync>;

/// What a process's slot says about it from the moment the process is visible.
#[derive(Clone, Copy, Debug, Default)]
pub struct NewProcess {
    /// `process_info(_, parent)`, `None` for `undefined`.
    pub parent: Option<RawWord>,
    /// `process_info(_, initial_call)`, `None` for a fun.
    pub initial_call: Option<(u32, u32, u8)>,
    pub max_heap: MaxHeapSize,
    pub off_heap_message_queue: bool,
}

/// The atoms [`parse_monitor_opts`] compares with.
#[derive(Clone, Copy, Debug)]
pub struct MonitorOptAtoms {
    pub priority: u32,
    pub alias: u32,
    pub explicit_unalias: u32,
    pub demonitor: u32,
    pub reply_demonitor: u32,
    pub tag: u32,
}

impl MonitorOptAtoms {
    /// Atoms no option matches.
    pub const NONE: Self = Self {
        priority: u32::MAX,
        alias: u32::MAX,
        explicit_unalias: u32::MAX,
        demonitor: u32::MAX,
        reply_demonitor: u32::MAX,
        tag: u32::MAX,
    };

    #[must_use]
    pub fn intern(atoms: &AtomTable) -> Self {
        Self {
            priority: atoms.intern("priority"),
            alias: atoms.intern("alias"),
            explicit_unalias: atoms.intern("explicit_unalias"),
            demonitor: atoms.intern("demonitor"),
            reply_demonitor: atoms.intern("reply_demonitor"),
            tag: atoms.intern("tag"),
        }
    }
}

/// When the alias a monitor creates stops working.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorAlias {
    /// Only `unalias/1` removes it.
    ExplicitUnalias,
    /// The monitor's end removes it.
    Demonitor,
    /// So does the first message sent through it, which also ends the monitor.
    ReplyDemonitor,
}

/// The options of `erlang:monitor/3` and of a spawn's `{monitor, Opts}`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonitorOpts {
    pub alias: Option<MonitorAlias>,
    /// `{tag, Tag}`: the term that replaces `'DOWN'`, on the heap the options were read from.
    pub tag: Option<RawWord>,
    /// The `'DOWN'` message is a priority message.
    pub priority: bool,
}

/// Reads monitor options as `erts_monitor_opts` (`bif.c`) does, or `None` for a bad option.
pub fn parse_monitor_opts(
    heap: &RegionOwner,
    atoms: &MonitorOptAtoms,
    opts: RawWord,
) -> Option<MonitorOpts> {
    let mut parsed = MonitorOpts::default();
    if opts.is_nil() {
        return Some(parsed);
    }
    heap.with_turn_read(opts, |read, mut rest| {
        while rest.raw().tag() == TAG_CONS {
            let (opt, tail) = read.as_cons(rest)?;
            rest = tail;
            if opt.raw().as_atom() == Some(atoms.priority) {
                parsed.priority = true;
                continue;
            }
            if read.tuple_arity(opt)? != 2 {
                return None;
            }
            let key = read.tuple_element_1based(opt, 1)?.as_atom()?;
            let value = read.tuple_element_1based(opt, 2)?;
            if key == atoms.tag {
                parsed.tag = Some(value.raw());
            } else if key == atoms.alias {
                let mode = value.as_atom()?;
                parsed.alias = Some(if mode == atoms.reply_demonitor {
                    MonitorAlias::ReplyDemonitor
                } else if mode == atoms.demonitor {
                    MonitorAlias::Demonitor
                } else if mode == atoms.explicit_unalias {
                    MonitorAlias::ExplicitUnalias
                } else {
                    return None;
                });
            } else {
                return None;
            }
        }
        rest.raw().is_nil().then_some(parsed)
    })
    .flatten()
}

/// The `node_type` option of `net_kernel:monitor_nodes/2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoreNodeTypeOpt {
    /// No `node_type` option given (admits visible peers only; omits `node_type` from info).
    #[default]
    None,
    /// `node_type => visible`
    Visible,
    /// `node_type => hidden`
    Hidden,
    /// `node_type => all`
    All,
}

impl CoreNodeTypeOpt {
    /// Whether a subscription hears about a peer that is visible or hidden.
    #[must_use]
    pub const fn admits(self, peer_visible: bool) -> bool {
        match self {
            Self::None | Self::Visible => peer_visible,
            Self::Hidden => !peer_visible,
            Self::All => true,
        }
    }
}

/// Subscription options for `net_kernel:monitor_nodes/1,2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoreMonitorNodesOpts {
    /// Emit `Info` as an OTP map (`#{...}`) instead of a proplist (`[{...}]`).
    pub info_map: bool,
    /// Include `connection_id`.
    pub conn_id: bool,
    /// Node visibility filter and `node_type` inclusion.
    pub node_type: CoreNodeTypeOpt,
    /// Include `nodedown_reason` on `nodedown` events.
    pub reason: bool,
}

impl CoreMonitorNodesOpts {
    /// `net_kernel:monitor_nodes(true)` (`{nodeup, Node}` / `{nodedown, Node}` for visible peers).
    #[must_use]
    pub const fn bare() -> Self {
        Self {
            info_map: false,
            conn_id: false,
            node_type: CoreNodeTypeOpt::None,
            reason: false,
        }
    }

    /// Proplist `{nodeup|nodedown, Node, InfoList}` options (`[{node_type, ...}, ...]`).
    #[must_use]
    pub const fn info_list(node_type: CoreNodeTypeOpt, reason: bool) -> Self {
        Self {
            info_map: false,
            conn_id: false,
            node_type,
            reason,
        }
    }

    /// Map `{nodeup|nodedown, Node, InfoMap}` options (`#{node_type => ..., ...}`).
    #[must_use]
    pub const fn info_map(node_type: CoreNodeTypeOpt, reason: bool) -> Self {
        Self {
            info_map: true,
            conn_id: false,
            node_type,
            reason,
        }
    }

    /// Whether messages carry no `Info`.
    #[must_use]
    pub const fn is_bare(self) -> bool {
        !self.info_map
            && !self.conn_id
            && !self.reason
            && matches!(self.node_type, CoreNodeTypeOpt::None)
    }
}

pub struct PendingSpawn {
    pub pid: RawWord,
    pub slot_idx: u32,
    pub target: SpawnTarget,
    pub initial_link: Option<RawWord>,
    /// A link the child starts with to a process on another node (a remote
    /// `spawn_request` with `link`).
    pub initial_remote_link: Option<crate::RemoteLink>,
    pub initial_monitor: Option<MonitorEntry>,
    pub young_cap: usize,
    pub old_cap: usize,
    pub mem_opts: SpawnMemOpts,
    /// The child's group leader: its parent's (`erl_create_process` copies
    /// `parent->group_leader`), or `None` when the spawner has none.
    pub group_leader: Option<DetachedTerm>,
    /// Process dictionary entries the child starts with, keyed by atom: the
    /// `'$ancestors'` and `'$initial_call'` `proc_lib` records for a Rust
    /// service BEAM code started.
    pub dictionary: Vec<(RawWord, DetachedTerm)>,
    /// The tracers the child starts with ([`crate::take_spawn_trace`]).
    pub trace: Vec<crate::InheritedTracer>,
    /// The `seq_trace` token the child starts holding, with its clock and
    /// last count, as a distributed spawn hands the requester's token over.
    pub seq_token: Option<(u64, u64, DetachedSeqTraceToken)>,
    /// The `spawn_request` answer owed once the child exists, or `None` when the
    /// spawner answers for itself or nobody asked.
    pub spawn_reply: Option<PendingSpawnReply>,
}

/// Which `spawn_request` outcomes the requester asked to hear about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpawnReplyMode {
    /// `{reply, yes}` (default): deliver both `ok` and `error` spawn replies.
    Yes,
    /// `{reply, no}`: suppress all `{spawn_reply, ...}` messages.
    No,
    /// `{reply, error_only}`: deliver `{spawn_reply, ..., error, Reason}` only (`erpc:call`).
    ErrorOnly,
    /// `{reply, success_only}`: deliver `{spawn_reply, ..., ok, Pid}` only.
    SuccessOnly,
}

impl SpawnReplyMode {
    /// The value of a `{reply, _}` option.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "yes" => Self::Yes,
            "no" => Self::No,
            "error_only" => Self::ErrorOnly,
            "success_only" => Self::SuccessOnly,
            _ => return None,
        })
    }

    #[must_use]
    pub const fn reports_success(self) -> bool {
        matches!(self, Self::Yes | Self::SuccessOnly)
    }

    #[must_use]
    pub const fn reports_error(self) -> bool {
        matches!(self, Self::Yes | Self::ErrorOnly)
    }
}

/// The `{ReplyTag, ReqRef, ok, Child}` message a [`PendingSpawn`] owes its requester.
#[derive(Clone, Debug)]
pub struct PendingSpawnReply {
    pub requester_pid: RawWord,
    /// `spawn_reply`, or the term `{reply_tag, Tag}` chose.
    pub reply_tag: DetachedTerm,
    pub req_ref_id: u64,
    pub reply_mode: SpawnReplyMode,
    /// The `seq_trace` token the reply carries when the requester's was active.
    pub reply_seq_token: Option<DetachedSeqTraceToken>,
}

/// Releases a reserved pid, and the name registered to it, unless the spawn commits.
#[must_use = "dropping the guard releases the pid"]
pub struct PidReservationGuard<'a> {
    dir: &'a PidSlotDirectory,
    pid: RawWord,
    armed: bool,
}

impl<'a> PidReservationGuard<'a> {
    pub fn new(dir: &'a PidSlotDirectory, pid: RawWord) -> Self {
        Self {
            dir,
            pid,
            armed: true,
        }
    }
}

impl Drop for PidReservationGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.dir.release_pid(self.pid);
        }
    }
}

/// An observer installed before its child exists, which must be told when the
/// child never will.
pub trait BirthWatcher {
    fn cancel(self);
}

/// [`SpawnCustody`] without a birth watcher.
impl BirthWatcher for core::convert::Infallible {
    fn cancel(self) {
        match self {}
    }
}

struct GatedThread<'a> {
    gate: ThreadStartGate,
    join: JoinHandle<()>,
    retain: Box<dyn FnOnce(JoinHandle<()>) + Send + 'a>,
}

/// Everything a spawner holds for a child that is not queued yet.
///
/// [`SchedulerShardDir::enqueue_spawn_with_custody`] hands it over in the same
/// critical section that queues the child. Dropped before that, it aborts and
/// joins the waiting thread, cancels the watcher, and releases the pid.
#[must_use = "dropping the custody rolls the spawn back"]
pub struct SpawnCustody<'a, W: BirthWatcher = core::convert::Infallible> {
    pid_guard: PidReservationGuard<'a>,
    birth_watcher: Option<W>,
    thread: Option<GatedThread<'a>>,
}

impl<'a> SpawnCustody<'a> {
    pub fn new(pid_guard: PidReservationGuard<'a>) -> Self {
        Self::with_birth_watcher(pid_guard, None)
    }
}

impl<'a, W: BirthWatcher> SpawnCustody<'a, W> {
    pub fn with_birth_watcher(
        pid_guard: PidReservationGuard<'a>,
        birth_watcher: Option<W>,
    ) -> Self {
        Self {
            pid_guard,
            birth_watcher,
            thread: None,
        }
    }

    /// Adds the child's OS thread, which must run nothing of the child's until
    /// [`ThreadStartGate::wait_to_start`] returns `true`. `retain` receives the
    /// join handle once the gate opens, before the child's scheduler is woken.
    pub fn hold_thread(
        &mut self,
        gate: ThreadStartGate,
        join: JoinHandle<()>,
        retain: impl FnOnce(JoinHandle<()>) + Send + 'a,
    ) {
        debug_assert!(self.thread.is_none(), "a child has one thread");
        self.thread = Some(GatedThread {
            gate,
            join,
            retain: Box::new(retain),
        });
    }

    /// Runs under the spawn inbox lock, so it only flips a flag.
    fn commit_in_lock(&mut self) {
        self.pid_guard.armed = false;
    }

    fn start_thread(&mut self) {
        if let Some(thread) = self.thread.take() {
            thread.gate.release_go();
            (thread.retain)(thread.join);
        }
    }
}

impl<W: BirthWatcher> Drop for SpawnCustody<'_, W> {
    fn drop(&mut self) {
        if !self.pid_guard.armed {
            return;
        }
        if let Some(thread) = self.thread.take() {
            thread.gate.abort();
            let _ = thread.join.join();
        }
        if let Some(watcher) = self.birth_watcher.take() {
            watcher.cancel();
        }
    }
}

const SLOT_GEN_MASK: u32 = 0x3FFF;
const SLOT_ALIVE_BIT: u32 = 1 << 16;
const SLOT_KILLED_BIT: u32 = 1 << 17;
const SLOT_RESERVED_BIT: u32 = 1 << 18;

/// Generational process directory entry (`(home_sched, slot_idx, generation)`) owning the
/// per-process inbound MPSC signal queue with an `AtomicBool` zero-lock empty fast path, plus
/// lock-free atomic telemetry for cross-scheduler `erlang:process_info/2`.
/// The Rust execution home of a native process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum NativeKind {
    RustHome = 1,
    RustFuture = 2,
    RustService = 3,
    RustFiber = 4,
    RustThread = 5,
}

/// What a native process is parked on, as of its last scheduler turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum NativePending {
    /// Runnable, or running.
    None = 0,
    /// Its Rust home is suspended while a same-pid BEAM apply runs.
    Trap = 1,
    /// Waiting for a message or a timer.
    Await = 2,
}

/// One live native process, read from its slot and the directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeProcess {
    pub pid: RawWord,
    pub kind: NativeKind,
    pub pending: NativePending,
    /// The registered type atom of a child started from BEAM, if any.
    pub type_name: Option<u32>,
    /// `OriginAlloc` `u16` slot leased for this native actor (`0` when unattributed).
    pub origin_slot: u16,
    /// VM `RegionOwner` heap bytes (`total_heap_words * 8`).
    pub vm_heap_bytes: u64,
    /// Pending mailbox + inbound signal queue depth.
    pub queue_depth: u32,
}

// `PidSlot::proc_flags_bits` layout, owned here. The owning scheduler publishes the
// whole word in one store at spawn commit and after every turn; BEAM processes leave
// the native fields zero.
/// `process_flag(trap_exit, true)`.
pub const PROC_FLAG_TRAP_EXIT: u32 = 1 << 0;
/// Waiting for a message or timer.
pub const PROC_FLAG_WAITING: u32 = 1 << 1;
/// Shift of the [`NativeKind`] field (`0` for a BEAM process).
pub const PROC_FLAG_NATIVE_KIND_SHIFT: u32 = 2;
/// Mask of the [`NativeKind`] field.
pub const PROC_FLAG_NATIVE_KIND_MASK: u32 = 0b111 << PROC_FLAG_NATIVE_KIND_SHIFT;
/// Shift of the [`NativePending`] field.
pub const PROC_FLAG_NATIVE_PENDING_SHIFT: u32 = 5;
/// Mask of the [`NativePending`] field.
pub const PROC_FLAG_NATIVE_PENDING_MASK: u32 = 0b11 << PROC_FLAG_NATIVE_PENDING_SHIFT;
/// Set while the process is held by `suspend_process/1,2`, so another scheduler's
/// `process_info(Pid, status)` reads `suspended`. The suspend fold sets and clears
/// it directly, ahead of the next whole-word publish.
pub const PROC_FLAG_SUSPENDED: u32 = 1 << 7;
/// A priority alias, link or monitor is live (`process_info(Pid, priority_messages)`).
pub const PROC_FLAG_PRIORITY_MESSAGES: u32 = 1 << 8;
/// Spawned by `erts_internal:spawn_system_process/3` (`erts_internal:is_system_process/1`).
pub const PROC_FLAG_SYSTEM: u32 = 1 << 9;
/// `process_flag(async_dist, true)`: a busy connection does not suspend the process.
pub const PROC_FLAG_ASYNC_DIST: u32 = 1 << 10;

const _: () = {
    let fields = [
        PROC_FLAG_TRAP_EXIT,
        PROC_FLAG_WAITING,
        PROC_FLAG_NATIVE_KIND_MASK,
        PROC_FLAG_NATIVE_PENDING_MASK,
        PROC_FLAG_SUSPENDED,
        PROC_FLAG_PRIORITY_MESSAGES,
        PROC_FLAG_SYSTEM,
        PROC_FLAG_ASYNC_DIST,
    ];
    let mut seen = 0u32;
    let mut i = 0;
    while i < fields.len() {
        assert!(seen & fields[i] == 0, "proc_flags_bits fields overlap");
        seen |= fields[i];
        i += 1;
    }
};

/// Packs the per-turn process flags published in `PidSlot::proc_flags_bits`.
#[inline(always)]
#[must_use]
pub const fn pack_proc_flags(
    trap_exit: bool,
    waiting: bool,
    native: Option<(NativeKind, NativePending)>,
) -> u32 {
    let mut bits =
        ((trap_exit as u32) * PROC_FLAG_TRAP_EXIT) | ((waiting as u32) * PROC_FLAG_WAITING);
    if let Some((kind, pending)) = native {
        bits |= (kind as u32) << PROC_FLAG_NATIVE_KIND_SHIFT;
        bits |= (pending as u32) << PROC_FLAG_NATIVE_PENDING_SHIFT;
    }
    bits
}

struct SlotInbox {
    signals: Vec<SignalEnvelope, OriginAlloc<Processes>>,
    quota: Option<Weak<IsolateQuotaAccount>>,
}

/// The BIF timers (`erlang:send_after/3,4`, `erlang:start_timer/3,4`) addressed
/// to a process by pid. They belong to that process (`setup_bif_timer` in OTP's
/// `erl_hl_timer.c`): its exit cancels them and suspending it pauses them. A
/// timer is linked only while the process is alive, so one created for a dead
/// pid is never armed. Lock order: this lock, then a timer stripe or the inbox.
#[derive(Default)]
struct SlotBifTimers {
    /// References of the armed timers, each held in its directory stripe.
    armed: HashSet<u64>,
    /// While the process is suspended: each paused timer's remaining time in
    /// milliseconds and its message. OTP 29 cancels them on suspend and creates
    /// them again with fresh references on resume (`erts_pause_bif_timers`,
    /// `erts_resume_paused_bif_timers`).
    paused: Option<Vec<(u64, DetachedTerm)>>,
}

/// The monitors a process held and was held by when its scheduler last
/// published them, for `process_info/2` from another process.
struct MonitorSnapshot {
    pid: RawWord,
    held: Vec<OriginMonitor>,
    observers: Vec<RawWord>,
}

pub struct PidSlot {
    state: AtomicU32,
    has_signals: AtomicBool,
    folding_signals: AtomicBool,
    /// The scheduler whose dirty list holds this slot, plus one; `0` for none.
    dirty_queued: AtomicU32,
    /// Where the process runs: its scheduler and its index there, as
    /// `(scheduler << 32) | index`. A pid keeps its numbers when
    /// `process_flag(scheduler, N)` moves the process; signals follow this.
    route: AtomicU64,
    inbox: Mutex<SlotInbox>,
    bif_timers: Mutex<SlotBifTimers>,
    pub cur_mfa_packed: AtomicU64,
    /// Seqlock counter over the code position: every `cur_*` and `parked_*` field and
    /// `frame_mod_bloom` (even = quiescent, odd = update in progress). Only the process's
    /// scheduler writes them.
    code_position_seq: AtomicU32,
    /// Full 32-bit `(module_atom << 32) | fun_atom` for `current_function` telemetry.
    cur_mfa_mf: AtomicU64,
    /// Arity for `current_function` telemetry (`0..=255` BEAM, `-1` native, `-2` unset).
    cur_mfa_arity: AtomicI32,
    /// Cached `(active_mod_id << 32) | pc` matching `cur_mfa_packed` so repeated
    /// turns parking at the same PC skip `CodeServer` lookup and binary search.
    cur_mod_pc: AtomicU64,
    pub total_heap_words: AtomicU64,
    pub minor_gc_count: AtomicU64,
    pub msg_queue_len: AtomicU32,
    /// Signals queued in `inbox` awaiting drain by the owning scheduler.
    pending_signals: AtomicU32,
    pub proc_flags_bits: AtomicU32,
    /// [`MaxHeapSize::pack`] of the owner's setting, for foreign `process_info`.
    pub max_heap_packed: AtomicU64,
    /// The owner's `message_queue_data` is `off_heap`, for foreign `process_info`.
    pub off_heap_message_queue: AtomicBool,
    /// The `{M, F, A}` the process was spawned with, as `(M << 32) | F` and
    /// `A`; `0` for one started from a fun or by the VM itself.
    initial_call_mf: AtomicU64,
    initial_call_arity: AtomicU32,
    /// Two-bit-per-frame 64-bit bloom summary of `caller_mod_id`s on the parked call/catch stack,
    /// allowing `< 200 µs` non-blocking `dreamvm:code_info/0,1` scans with zero `sys:get_state/2`.
    frame_mod_bloom: AtomicU64,
    /// Innermost non-current `(caller_mod_id << 32) | ret_pc` on the parked call stack (`u64::MAX` if none).
    parked_caller_mod_pc: AtomicU64,
    /// Exact up-to-8 distinct `mod_id`s on the parked call/catch stack (`u32::MAX` = empty) to
    /// eliminate bloom false positives on supervisors and worker call chains (`ADR 0066`).
    parked_frame_mods: [AtomicU32; 8],
    /// `true` iff the parked call/catch stack holds `> 8` distinct `mod_id`s.
    parked_frame_overflow: AtomicBool,
    /// `OriginAlloc` `u16` account slot attributed to a native Rust process (`0` for BEAM).
    pub native_origin_slot: AtomicU16,
    /// Spawning parent / supervisor PID word (`0` when unlinked/root), used for `tree` freeze scope.
    pub parent_pid: AtomicU64,
    /// Active [`crate::WaitBucket`] (`0..=4`), single-writer on the owning scheduler.
    wait_bucket: AtomicU8,
    /// Timestamp (`ns`) when the actor entered `wait_bucket`.
    wait_since_ns: AtomicU64,
    pub executing_ns: AtomicU64,
    pub run_queue_wait_ns: AtomicU64,
    pub receive_wait_ns: AtomicU64,
    pub trap_offload_wait_ns: AtomicU64,
    /// Monotonic minter of this slot's local reply-alias sequences, so a mint
    /// never repeats an id a still-unfolded stale reply could name.
    alias_seq: AtomicU64,
    /// Whether `monitor_snapshot` holds one, so a process without monitors
    /// publishes nothing under the lock.
    has_monitor_snapshot: AtomicBool,
    monitor_snapshot: Mutex<Option<Box<MonitorSnapshot>>>,
}

/// Computes the 2-bit 64-bit bloom mask for `mod_id` published in [`ParkedFrames::bloom`].
#[inline(always)]
#[must_use]
pub const fn mod_id_bloom_mask(mod_id: u32) -> u64 {
    let h1 = (mod_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let b1 = (h1 >> 58) as u32;
    let b2 = ((h1 >> 52) & 63) as u32;
    (1u64 << b1) | (1u64 << b2)
}

/// A `(mod_id << 32) | pc` position and the `(module, function, arity)` atoms it is in.
pub type RunningCode = (u64, Option<(u32, u32, i16)>);

/// The generations a process's call and catch stack returns into, as
/// [`PidSlot::publish_code_position`] takes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParkedFrames {
    /// Every generation's [`mod_id_bloom_mask`], `0` for an empty stack.
    pub bloom: u64,
    /// The innermost `(mod_id << 32) | ret_pc` outside the running module, or `u64::MAX`.
    pub caller_mod_pc: u64,
    /// Up to eight distinct generations, `u32::MAX` for none.
    pub mods: [u32; 8],
    /// Whether the stack holds more than eight.
    pub overflow: bool,
}

impl ParkedFrames {
    pub const NONE: Self = Self {
        bloom: 0,
        caller_mod_pc: u64::MAX,
        mods: [u32::MAX; 8],
        overflow: false,
    };

    fn holds(&self, mod_id: u32) -> bool {
        let mask = mod_id_bloom_mask(mod_id);
        self.bloom & mask == mask && (self.overflow || self.mods.contains(&mod_id))
    }
}

/// Published snapshot of a live process referencing a target `mod_id` (`dreamvm:code_info/1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LingeringCodeProcess {
    pub pid: RawWord,
    pub pc: u32,
    pub cur_mfa_packed: u64,
    pub direct_active: bool,
}

impl PidSlot {
    pub fn new_empty() -> Self {
        Self {
            state: AtomicU32::new(0),
            has_signals: AtomicBool::new(false),
            folding_signals: AtomicBool::new(false),
            dirty_queued: AtomicU32::new(0),
            route: AtomicU64::new(0),
            inbox: Mutex::new(SlotInbox {
                signals: Vec::new_in(OriginAlloc::new()),
                quota: None,
            }),
            bif_timers: Mutex::new(SlotBifTimers::default()),
            cur_mfa_packed: AtomicU64::new(0),
            code_position_seq: AtomicU32::new(0),
            cur_mfa_mf: AtomicU64::new(0),
            cur_mfa_arity: AtomicI32::new(-2),
            cur_mod_pc: AtomicU64::new(u64::MAX),
            total_heap_words: AtomicU64::new(0),
            minor_gc_count: AtomicU64::new(0),
            msg_queue_len: AtomicU32::new(0),
            pending_signals: AtomicU32::new(0),
            proc_flags_bits: AtomicU32::new(0),
            max_heap_packed: AtomicU64::new(MaxHeapSize::DEFAULT.pack()),
            off_heap_message_queue: AtomicBool::new(false),
            initial_call_mf: AtomicU64::new(0),
            initial_call_arity: AtomicU32::new(0),
            frame_mod_bloom: AtomicU64::new(0),
            parked_caller_mod_pc: AtomicU64::new(u64::MAX),
            parked_frame_mods: core::array::from_fn(|_| AtomicU32::new(u32::MAX)),
            parked_frame_overflow: AtomicBool::new(false),
            native_origin_slot: AtomicU16::new(0),
            parent_pid: AtomicU64::new(0),
            wait_bucket: AtomicU8::new(crate::WaitBucket::RunQueueWait as u8),
            wait_since_ns: AtomicU64::new(0),
            executing_ns: AtomicU64::new(0),
            run_queue_wait_ns: AtomicU64::new(0),
            receive_wait_ns: AtomicU64::new(0),
            trap_offload_wait_ns: AtomicU64::new(0),
            alias_seq: AtomicU64::new(0),
            has_monitor_snapshot: AtomicBool::new(false),
            monitor_snapshot: Mutex::new(None),
        }
    }

    /// Publishes the monitors `pid`, the live process of this slot, holds and
    /// the processes monitoring it. Only the process's scheduler calls this.
    pub fn publish_monitors(
        &self,
        pid: RawWord,
        held: impl Iterator<Item = OriginMonitor>,
        observers: impl Iterator<Item = RawWord>,
    ) {
        let mut held = held.peekable();
        let mut observers = observers.peekable();
        if held.peek().is_none() && observers.peek().is_none() {
            self.clear_monitors(pid);
            return;
        }
        let mut stored = self
            .monitor_snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.matches_live_pid(pid) {
            return;
        }
        let snapshot = stored.get_or_insert_with(|| {
            Box::new(MonitorSnapshot {
                pid,
                held: Vec::new(),
                observers: Vec::new(),
            })
        });
        snapshot.pid = pid;
        snapshot.held.clear();
        snapshot.held.extend(held);
        snapshot.observers.clear();
        snapshot.observers.extend(observers);
        self.has_monitor_snapshot.store(true, Ordering::Relaxed);
    }

    /// Drops the monitors published for `pid`, unless they are a later process's.
    fn clear_monitors(&self, pid: RawWord) {
        if !self.has_monitor_snapshot.load(Ordering::Relaxed) {
            return;
        }
        let mut stored = self
            .monitor_snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if stored.as_ref().is_some_and(|snapshot| snapshot.pid == pid) {
            let dropped = stored.take();
            self.has_monitor_snapshot.store(false, Ordering::Relaxed);
            drop(stored);
            drop(dropped);
        }
    }

    fn published_monitors<T>(
        &self,
        pid: RawWord,
        project: impl FnOnce(&MonitorSnapshot) -> Vec<T>,
    ) -> Vec<T> {
        let stored = self
            .monitor_snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match stored.as_deref() {
            Some(snapshot) if snapshot.pid == pid && self.matches_live_pid(pid) => {
                project(snapshot)
            }
            _ => Vec::new(),
        }
    }

    /// The monitors the live process `pid` last published as its own.
    #[must_use]
    pub fn held_monitors(&self, pid: RawWord) -> Vec<OriginMonitor> {
        self.published_monitors(pid, |snapshot| snapshot.held.clone())
    }

    /// The processes the live process `pid` last published as monitoring it.
    #[must_use]
    pub fn monitor_observers(&self, pid: RawWord) -> Vec<RawWord> {
        self.published_monitors(pid, |snapshot| snapshot.observers.clone())
    }

    /// Whether this slot's live process is `pid`, for a `pid` naming this slot.
    #[must_use]
    pub fn matches_live_pid(&self, pid: RawWord) -> bool {
        pid.as_pid()
            .is_some_and(|(_, generation, _)| self.matches_live(generation))
    }

    /// Binds a `dreamvm_alloc::NativeAccount` `u16` slot to this process for
    /// `process_info(Pid, memory)` and `dreamvm_native:info/0,1`.
    #[inline]
    pub fn set_native_origin_slot(&self, slot: u16) {
        self.native_origin_slot.store(slot, Ordering::Release);
    }

    /// Records the spawning parent PID word (`0` if root/unlinked) for `process_info(Pid, parent)`.
    #[inline]
    pub fn set_parent_pid(&self, parent: RawWord) {
        self.parent_pid.store(parent.0, Ordering::Release);
    }

    /// Returns the spawning parent PID if recorded (`None` when `0`, i.e. root process).
    #[inline]
    #[must_use]
    pub fn parent_pid(&self) -> Option<RawWord> {
        let raw = self.parent_pid.load(Ordering::Acquire);
        (raw != 0).then_some(RawWord(raw))
    }

    /// Returns whether `message_queue_data` is `off_heap` (`false` = OTP 29 default `on_heap`).
    #[inline]
    #[must_use]
    pub fn is_off_heap_message_queue(&self) -> bool {
        self.off_heap_message_queue.load(Ordering::Acquire)
    }

    /// Updates `message_queue_data` (`true` = `off_heap`, `false` = `on_heap`) and returns the
    /// previous setting.
    #[inline]
    pub fn set_off_heap_message_queue(&self, off_heap: bool) -> bool {
        self.off_heap_message_queue.swap(off_heap, Ordering::AcqRel)
    }

    /// Reads the `OriginAlloc` `u16` slot bound to this process (`0` if BEAM/unattributed).
    #[inline]
    #[must_use]
    pub fn native_origin_slot(&self) -> u16 {
        self.native_origin_slot.load(Ordering::Acquire)
    }

    /// Exact Rust heap bytes currently attributed to this process via `OriginAlloc`.
    #[inline]
    #[must_use]
    pub fn native_rust_heap_bytes(&self) -> usize {
        dreamvm_alloc::origin_live_bytes(self.native_origin_slot())
    }

    /// Single-writer 4-bucket wait-profile transition on the owning scheduler (`0` `LOCK` RMWs).
    #[inline]
    pub fn transition_wait_bucket(&self, next: crate::WaitBucket, now_ns: u64) {
        let prev = crate::WaitBucket::from_u8(self.wait_bucket.load(Ordering::Relaxed));
        let since = self.wait_since_ns.load(Ordering::Relaxed);
        if since != 0 && now_ns > since {
            let delta = now_ns - since;
            match prev {
                crate::WaitBucket::Executing => {
                    let cur = self.executing_ns.load(Ordering::Relaxed);
                    self.executing_ns
                        .store(cur.saturating_add(delta), Ordering::Relaxed);
                }
                crate::WaitBucket::RunQueueWait => {
                    let cur = self.run_queue_wait_ns.load(Ordering::Relaxed);
                    self.run_queue_wait_ns
                        .store(cur.saturating_add(delta), Ordering::Relaxed);
                }
                crate::WaitBucket::ReceiveWait => {
                    let cur = self.receive_wait_ns.load(Ordering::Relaxed);
                    self.receive_wait_ns
                        .store(cur.saturating_add(delta), Ordering::Relaxed);
                }
                crate::WaitBucket::TrapOffloadWait => {
                    let cur = self.trap_offload_wait_ns.load(Ordering::Relaxed);
                    self.trap_offload_wait_ns
                        .store(cur.saturating_add(delta), Ordering::Relaxed);
                }
                crate::WaitBucket::Exited => {}
            }
        }
        self.wait_bucket.store(next as u8, Ordering::Relaxed);
        self.wait_since_ns.store(now_ns, Ordering::Relaxed);
    }

    /// Samples this process's 4-bucket wait profile, adding any in-flight duration
    /// in the currently active bucket up to `now_ns`.
    ///
    /// The totals, the active bucket, and its start time are separate atomics the
    /// owner publishes one at a time, so a reader on another thread can combine
    /// values from either side of a transition. Only the owning scheduler gets an
    /// exact snapshot; other readers get sampled statistics.
    #[must_use]
    pub fn wait_profile_snapshot(&self, now_ns: u64) -> crate::ActorWaitProfile {
        let mut prof = crate::ActorWaitProfile {
            executing_ns: self.executing_ns.load(Ordering::Relaxed),
            run_queue_wait_ns: self.run_queue_wait_ns.load(Ordering::Relaxed),
            receive_wait_ns: self.receive_wait_ns.load(Ordering::Relaxed),
            trap_offload_wait_ns: self.trap_offload_wait_ns.load(Ordering::Relaxed),
        };
        let cur = crate::WaitBucket::from_u8(self.wait_bucket.load(Ordering::Relaxed));
        let since = self.wait_since_ns.load(Ordering::Relaxed);
        if since != 0 && now_ns > since {
            let delta = now_ns - since;
            match cur {
                crate::WaitBucket::Executing => {
                    prof.executing_ns = prof.executing_ns.saturating_add(delta);
                }
                crate::WaitBucket::RunQueueWait => {
                    prof.run_queue_wait_ns = prof.run_queue_wait_ns.saturating_add(delta);
                }
                crate::WaitBucket::ReceiveWait => {
                    prof.receive_wait_ns = prof.receive_wait_ns.saturating_add(delta);
                }
                crate::WaitBucket::TrapOffloadWait => {
                    prof.trap_offload_wait_ns = prof.trap_offload_wait_ns.saturating_add(delta);
                }
                crate::WaitBucket::Exited => {}
            }
        }
        prof
    }

    /// Records the `{M, F, A}` a process starts in (`p->u.initial`,
    /// `erl_create_process`).
    pub fn set_initial_call(&self, module: u32, function: u32, arity: u8) {
        self.initial_call_mf.store(
            (u64::from(module) << 32) | u64::from(function),
            Ordering::Release,
        );
        self.initial_call_arity
            .store(u32::from(arity), Ordering::Release);
    }

    /// `process_info(Pid, initial_call)`: the recorded `{M, F, A}`, or `None`
    /// for a process started from a fun (OTP reports `{erlang, apply, 2}`).
    #[must_use]
    pub fn initial_call(&self) -> Option<(u32, u32, u8)> {
        let mf = self.initial_call_mf.load(Ordering::Acquire);
        (mf != 0).then(|| {
            let arity = self.initial_call_arity.load(Ordering::Acquire);
            ((mf >> 32) as u32, mf as u32, arity as u8)
        })
    }

    /// The native kind and park state the owning scheduler last published, or
    /// `None` for a BEAM process.
    #[must_use]
    pub fn native_state(&self) -> Option<(NativeKind, NativePending)> {
        let bits = self.proc_flags_bits.load(Ordering::Acquire);
        let kind = match (bits & PROC_FLAG_NATIVE_KIND_MASK) >> PROC_FLAG_NATIVE_KIND_SHIFT {
            1 => NativeKind::RustHome,
            2 => NativeKind::RustFuture,
            3 => NativeKind::RustService,
            4 => NativeKind::RustFiber,
            5 => NativeKind::RustThread,
            _ => return None,
        };
        let pending = match (bits & PROC_FLAG_NATIVE_PENDING_MASK) >> PROC_FLAG_NATIVE_PENDING_SHIFT
        {
            1 => NativePending::Trap,
            2 => NativePending::Await,
            _ => NativePending::None,
        };
        Some((kind, pending))
    }

    fn sample_native(&self, pid: RawWord, generation: u16) -> Option<NativeProcess> {
        if self.proc_flags_bits.load(Ordering::Acquire) & PROC_FLAG_NATIVE_KIND_MASK == 0 {
            return None;
        }
        // Activation and release take this same lock. The fields are sampled
        // independently within one reservation.
        let _inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.matches_live(generation) {
            return None;
        }
        let (kind, pending) = self.native_state()?;
        Some(NativeProcess {
            pid,
            kind,
            pending,
            type_name: None,
            origin_slot: self.native_origin_slot(),
            vm_heap_bytes: self
                .total_heap_words
                .load(Ordering::Acquire)
                .saturating_mul(8),
            queue_depth: self
                .msg_queue_len
                .load(Ordering::Acquire)
                .saturating_add(self.pending_signals.load(Ordering::Acquire)),
        })
    }

    /// Resets the slot for a new occupant and publishes it live last.
    ///
    /// The caller must hold the slot's exclusive reservation: the inbox is cleared
    /// under its mutex but the other resets are separate stores that nothing else
    /// may race.
    fn activate(
        &self,
        generation: u16,
        sched_id: u16,
        slot_idx: u32,
        quota: Option<&Arc<IsolateQuotaAccount>>,
        new: &NewProcess,
    ) {
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        inbox.signals.clear();
        inbox.quota = quota.map(Arc::downgrade);
        self.route.store(
            (u64::from(sched_id) << 32) | u64::from(slot_idx),
            Ordering::Relaxed,
        );
        self.publish_code_position(Some((u64::MAX, None)), ParkedFrames::NONE);
        let (module, function, arity) = new.initial_call.unwrap_or_default();
        self.set_initial_call(module, function, arity);
        self.total_heap_words.store(0, Ordering::Relaxed);
        self.minor_gc_count.store(0, Ordering::Relaxed);
        self.msg_queue_len.store(0, Ordering::Relaxed);
        self.pending_signals.store(0, Ordering::Relaxed);
        self.proc_flags_bits.store(0, Ordering::Relaxed);
        self.max_heap_packed
            .store(new.max_heap.pack(), Ordering::Relaxed);
        self.off_heap_message_queue
            .store(new.off_heap_message_queue, Ordering::Relaxed);
        self.native_origin_slot.store(0, Ordering::Relaxed);
        self.parent_pid
            .store(new.parent.map_or(0, |parent| parent.0), Ordering::Relaxed);
        self.wait_bucket
            .store(crate::WaitBucket::RunQueueWait as u8, Ordering::Relaxed);
        self.wait_since_ns.store(0, Ordering::Relaxed);
        self.executing_ns.store(0, Ordering::Relaxed);
        self.run_queue_wait_ns.store(0, Ordering::Relaxed);
        self.receive_wait_ns.store(0, Ordering::Relaxed);
        self.trap_offload_wait_ns.store(0, Ordering::Relaxed);
        self.has_signals.store(false, Ordering::Release);
        self.dirty_queued.store(0, Ordering::Release);
        self.state.store(
            (u32::from(generation) & SLOT_GEN_MASK) | SLOT_ALIVE_BIT | SLOT_RESERVED_BIT,
            Ordering::Release,
        );
    }

    /// Ends admission and drains the inbox. On final release it also consumes
    /// the reservation, which remains held between begin-exit and final cleanup.
    fn close_inbox(
        &self,
        generation: u16,
        release: bool,
    ) -> Option<Vec<SignalEnvelope, OriginAlloc<Processes>>> {
        let mut q = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        let state = self.state.load(Ordering::Acquire);
        let reservation = u32::from(generation) | SLOT_RESERVED_BIT;
        if state & (SLOT_GEN_MASK | SLOT_RESERVED_BIT) != reservation
            || (!release && state & SLOT_ALIVE_BIT == 0)
        {
            return None;
        }
        self.state
            .store(if release { 0 } else { reservation }, Ordering::Release);
        let residual = core::mem::replace(&mut q.signals, Vec::new_in(OriginAlloc::new()));
        self.pending_signals.store(0, Ordering::Release);
        self.has_signals.store(false, Ordering::Release);
        self.dirty_queued.store(0, Ordering::Release);
        let quota = if release { q.quota.take() } else { None };
        drop(q);
        if let Some(acct) = quota.and_then(|quota| quota.upgrade()) {
            acct.release_process();
        }
        Some(residual)
    }

    /// The owner drains the slot: whichever dirty list held it, it is queued on
    /// none now.
    #[inline(always)]
    pub fn clear_dirty_queued(&self) {
        // SeqCst RMW orders clearing `dirty_queued` before the scheduler's
        // subsequent Acquire checks of `has_pending_signals()` / `is_killed()`.
        let _ = self.dirty_queued.swap(0, Ordering::SeqCst);
    }

    /// The scheduler the process runs on and its slot index there.
    #[inline(always)]
    pub fn route(&self) -> (u16, u32) {
        let packed = self.route.load(Ordering::SeqCst);
        ((packed >> 32) as u16, packed as u32)
    }

    /// Moves the process's route to `index` on scheduler `sched`. Its new owner
    /// sets it before draining the slot; a sender reads it after queuing its
    /// signal, so one of them sees the other's write.
    #[inline(always)]
    pub fn set_route(&self, sched: u16, index: u32) {
        self.route.store(
            (u64::from(sched) << 32) | u64::from(index),
            Ordering::SeqCst,
        );
        core::sync::atomic::fence(Ordering::SeqCst);
    }

    #[inline(always)]
    pub fn matches_live(&self, generation: u16) -> bool {
        let s = self.state.load(Ordering::Acquire);
        (s & SLOT_ALIVE_BIT) != 0 && ((s & SLOT_GEN_MASK) as u16) == (generation & 0x3FFF)
    }

    #[inline(always)]
    pub fn live_generation(&self) -> Option<u16> {
        let s = self.state.load(Ordering::Acquire);
        if (s & SLOT_ALIVE_BIT) != 0 {
            Some((s & SLOT_GEN_MASK) as u16)
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn mark_direct_kill(&self, generation: u16) -> bool {
        loop {
            let cur = self.state.load(Ordering::Acquire);
            if (cur & SLOT_ALIVE_BIT) == 0
                || ((cur & SLOT_GEN_MASK) as u16) != (generation & 0x3FFF)
            {
                return false;
            }
            if self
                .state
                .compare_exchange_weak(
                    cur,
                    cur | SLOT_KILLED_BIT,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return true;
            }
        }
    }

    #[inline(always)]
    pub fn is_killed(&self) -> bool {
        (self.state.load(Ordering::Acquire) & SLOT_KILLED_BIT) != 0
    }

    #[inline(always)]
    pub fn has_pending_signals(&self) -> bool {
        self.has_signals.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn is_folding_signals(&self) -> bool {
        self.folding_signals.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn finish_folding_signals(&self, msg_queue_len: u32) {
        if self.msg_queue_len.load(Ordering::Relaxed) != msg_queue_len {
            self.msg_queue_len.store(msg_queue_len, Ordering::Release);
        }
        self.folding_signals.store(false, Ordering::Release);
    }

    /// Number of queued signals currently awaiting drain in this slot's inbox.
    #[inline(always)]
    pub fn pending_signal_len(&self) -> u32 {
        self.pending_signals.load(Ordering::Acquire)
    }

    pub fn push_signal(&self, generation: u16, sig: SignalEnvelope) -> bool {
        let mut guard = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.matches_live(generation) {
            return false;
        }
        guard.signals.push(sig);
        self.pending_signals
            .store(guard.signals.len() as u32, Ordering::Release);
        self.has_signals.store(true, Ordering::SeqCst);
        drop(guard);
        core::sync::atomic::fence(Ordering::SeqCst);
        true
    }

    /// Whether the last published position is `mod_pc`, the `(mod_id << 32) | pc` key
    /// [`Self::publish_code_position`] took.
    #[inline]
    pub fn is_at_mod_pc(&self, mod_pc: u64) -> bool {
        self.cur_mod_pc.load(Ordering::Relaxed) == mod_pc
    }

    /// Publishes where the process is and what it returns into as one observation.
    /// `current` is its `(mod_id << 32) | pc` key and function (`arity = -1` for native
    /// homes), or `None` when they have not changed.
    pub fn publish_code_position(&self, current: Option<RunningCode>, frames: ParkedFrames) {
        let is_empty = frames.bloom == 0 && self.frame_mod_bloom.load(Ordering::Relaxed) == 0;
        let same_frames = is_empty || self.load_parked_frames() == frames;
        if current.is_none() && same_frames {
            return;
        }
        let seq = self.code_position_seq.load(Ordering::Relaxed);
        self.code_position_seq
            .store(seq.wrapping_add(1), Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Release);
        if let Some((mod_pc, mfa)) = current {
            self.cur_mod_pc.store(mod_pc, Ordering::Relaxed);
            self.store_current_mfa(mfa);
        }
        if !same_frames {
            self.frame_mod_bloom.store(frames.bloom, Ordering::Relaxed);
            self.parked_caller_mod_pc
                .store(frames.caller_mod_pc, Ordering::Relaxed);
            for (cell, mod_id) in self.parked_frame_mods.iter().zip(frames.mods) {
                cell.store(mod_id, Ordering::Relaxed);
            }
            self.parked_frame_overflow
                .store(frames.overflow, Ordering::Relaxed);
        }
        self.code_position_seq
            .store(seq.wrapping_add(2), Ordering::Release);
    }

    fn load_parked_frames(&self) -> ParkedFrames {
        ParkedFrames {
            bloom: self.frame_mod_bloom.load(Ordering::Relaxed),
            caller_mod_pc: self.parked_caller_mod_pc.load(Ordering::Relaxed),
            mods: core::array::from_fn(|i| self.parked_frame_mods[i].load(Ordering::Relaxed)),
            overflow: self.parked_frame_overflow.load(Ordering::Relaxed),
        }
    }

    /// Runs `read` until it sees the fields of a single [`Self::publish_code_position`].
    fn read_code_position<T>(&self, read: impl Fn(&Self) -> T) -> T {
        loop {
            let before = self.code_position_seq.load(Ordering::Acquire);
            if before & 1 == 0 {
                let seen = read(self);
                core::sync::atomic::fence(Ordering::Acquire);
                if self.code_position_seq.load(Ordering::Relaxed) == before {
                    return seen;
                }
            }
            core::hint::spin_loop();
        }
    }

    fn store_current_mfa(&self, mfa: Option<(u32, u32, i16)>) {
        let (packed, mf, arity_i32) = match mfa {
            Some((m_atom, f_atom, arity)) => {
                let packed = if arity < 0 {
                    (1u64 << 63)
                        | (1u64 << 62)
                        | ((u64::from(m_atom) & 0xFF_FFFF) << 24)
                        | (u64::from(f_atom) & 0xFF_FFFF)
                } else {
                    (1u64 << 63)
                        | (u64::from(arity as u8) << 48)
                        | ((u64::from(m_atom) & 0xFF_FFFF) << 24)
                        | (u64::from(f_atom) & 0xFF_FFFF)
                };
                (
                    packed,
                    (u64::from(m_atom) << 32) | u64::from(f_atom),
                    i32::from(arity),
                )
            }
            None => (0, 0, -2),
        };
        self.cur_mfa_mf.store(mf, Ordering::Relaxed);
        self.cur_mfa_arity.store(arity_i32, Ordering::Relaxed);
        if self.cur_mfa_packed.load(Ordering::Relaxed) != packed {
            self.cur_mfa_packed.store(packed, Ordering::Release);
        }
    }

    /// Reads the full 32-bit `(module_atom, fun_atom, arity)` (`arity = -1` for native homes)
    /// without tearing or 24-bit atom truncation.
    #[must_use]
    pub fn current_mfa(&self) -> Option<(u32, u32, i16)> {
        let (mf, arity) = self.read_code_position(|slot| {
            (
                slot.cur_mfa_mf.load(Ordering::Relaxed),
                slot.cur_mfa_arity.load(Ordering::Relaxed),
            )
        });
        (arity >= -1).then_some(((mf >> 32) as u32, mf as u32, arity as i16))
    }

    pub fn push_alias_signal(&self, sig: SignalEnvelope) -> bool {
        let alias_ref = match &sig {
            SignalEnvelope::AliasReply { alias_ref, .. }
            | SignalEnvelope::CausalAliasReply { alias_ref, .. }
            | SignalEnvelope::AliasExit { alias_ref, .. } => Some(*alias_ref),
            _ => None,
        };
        let mut guard = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        let state = self.state.load(Ordering::Acquire);
        if (state & SLOT_ALIVE_BIT) == 0 {
            return false;
        }
        if let Some(aref) = alias_ref
            && !alias_matches_generation(aref, (state & SLOT_GEN_MASK) as u16)
        {
            return false;
        }
        guard.signals.push(sig);
        self.pending_signals
            .store(guard.signals.len() as u32, Ordering::Release);
        self.has_signals.store(true, Ordering::SeqCst);
        drop(guard);
        core::sync::atomic::fence(Ordering::SeqCst);
        true
    }

    /// Moves every queued signal into `out` in arrival order. Lock-free when the
    /// inbox is empty; otherwise it appends under the inbox mutex and drops the
    /// inbox's backing, so the next enqueue allocates afresh.
    #[inline]
    pub fn drain_into(&self, out: &mut Vec<SignalEnvelope, OriginAlloc<Processes>>) {
        if !self.has_signals.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.signals.is_empty() {
            self.folding_signals.store(true, Ordering::Release);
        }
        self.pending_signals.store(0, Ordering::Release);
        self.has_signals.store(false, Ordering::Release);
        out.append(&mut guard.signals);
        if guard.signals.capacity() > 0 {
            guard.signals = Vec::new_in(OriginAlloc::new());
        }
    }

    /// Drains queued signals in-turn iff `!is_killed`, no isolate quota is active, and every
    /// queued signal is an ordinary [`SignalEnvelope::Message`] (preserving strict FIFO causal
    /// ordering with exits/monitors and returning `(from, payload)` pairs for `seq_trace` /
    /// `causal` preservation). The eligibility scan runs under the inbox mutex; the whole
    /// batch is then taken and converted to pairs outside it, with no size budget.
    pub fn try_drain_messages_only(&self) -> Option<Vec<(RawWord, DetachedTerm)>> {
        if !self.has_signals.load(Ordering::Acquire)
            || self.is_killed()
            || dreamvm_core_heap::quota::has_active_isolate_quota()
        {
            return None;
        }
        let mut guard = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.signals.is_empty()
            || self.is_killed()
            || !guard
                .signals
                .iter()
                .all(|s| matches!(s, SignalEnvelope::Message { .. }))
        {
            return None;
        }
        self.pending_signals.store(0, Ordering::Release);
        self.has_signals.store(false, Ordering::Release);
        self.clear_dirty_queued();
        let taken = core::mem::replace(&mut guard.signals, Vec::new_in(OriginAlloc::new()));
        drop(guard);
        let mut out = Vec::with_capacity(taken.len());
        for sig in taken {
            if let SignalEnvelope::Message { from, payload } = sig {
                out.push((from, payload));
            }
        }
        Some(out)
    }
}

/// Store-buffering-safe (`SeqCst`) scheduler wakeup parker: `notify()` is a single atomic
/// swap (`0` locks, `0` syscalls) whenever the target scheduler is unparked.
///
/// One doorbell serves one waiting consumer (its scheduler thread): it keeps one parked
/// flag and one pending notification, so notifications coalesce and `notify` wakes at
/// most one waiter. [`Self::park_timeout`] returns on a notification, a timeout, or a
/// spurious wakeup without saying which; the consumer rechecks its work in a loop.
pub struct SchedulerDoorbell {
    notified: AtomicBool,
    parked: AtomicBool,
    mtx: Mutex<()>,
    cvar: Condvar,
}

impl Default for SchedulerDoorbell {
    fn default() -> Self {
        Self::new()
    }
}

impl SchedulerDoorbell {
    pub fn new() -> Self {
        Self {
            notified: AtomicBool::new(false),
            parked: AtomicBool::new(false),
            mtx: Mutex::new(()),
            cvar: Condvar::new(),
        }
    }

    #[inline]
    pub fn notify(&self) {
        if !self.notified.swap(true, Ordering::SeqCst) && self.parked.load(Ordering::SeqCst) {
            let _guard = self.mtx.lock().unwrap_or_else(PoisonError::into_inner);
            self.cvar.notify_one();
        }
    }

    /// Parks until notified or `timeout` elapses, consuming a pending notification
    /// at once. Only the doorbell's single consumer may call this.
    pub fn park_timeout(&self, timeout: Duration) {
        if self.notified.swap(false, Ordering::SeqCst) {
            return;
        }
        let guard = self.mtx.lock().unwrap_or_else(PoisonError::into_inner);
        self.parked.store(true, Ordering::SeqCst);
        if !self.notified.swap(false, Ordering::SeqCst) {
            let _ = self.cvar.wait_timeout(guard, timeout);
        }
        self.parked.store(false, Ordering::SeqCst);
    }
}

pub struct SchedulerShardDir {
    pub sched_id: u16,
    slots: RwLock<Vec<Arc<PidSlot>>>,
    free_slots: Mutex<Vec<(u32, u16)>>,
    has_spawns: AtomicBool,
    spawn_inbox: Mutex<Vec<PendingSpawn, OriginAlloc<Processes>>>,
    has_dirty_signals: AtomicBool,
    dirty_slots: Mutex<Vec<u32, OriginAlloc<Processes>>>,
    #[cfg(feature = "beam")]
    has_code_events: AtomicBool,
    #[cfg(feature = "beam")]
    code_events: Mutex<Vec<CodeEvent>>,
    /// Trace-delivered barriers and profile changes. Posting one raises `has_spawns`, so
    /// a scheduler with no control work pays nothing new between turns.
    control: Mutex<Vec<crate::trace_registry::ShardControl>>,
    /// Processes `process_flag(scheduler, N)` moves here. Posting one raises
    /// `has_spawns`, as control work does.
    immigrants: Mutex<Vec<crate::Actor>>,
    /// Counts this scheduler's admissions and completed work, summed by
    /// [`PidSlotDirectory::idle_epoch`]. Per scheduler, so spawns do not contend.
    idle_epoch: AtomicU64,
    /// Control items posted and not yet handled.
    in_flight_control: AtomicUsize,
    /// Processes posted to this scheduler and not yet resident on it.
    in_flight_immigrants: AtomicUsize,
    /// Processes exiting here whose exit hooks have not finished.
    exit_in_flight: AtomicUsize,
    /// Whether this scheduler is handling what it took off its queues.
    shard_draining: AtomicBool,
    next_timer_wheel_deadline_ms: AtomicU64,
    /// Number of local actors currently parked on `AwaitDirty` (`DIRTY_NIF_WAIT_TRAP`)
    /// on this scheduler shard, so only shards with a parked dirty waiter spin before
    /// sleeping on `doorbell`.
    dirty_waiters: AtomicU32,
    worker_started: AtomicBool,
    lazy_spawner: std::sync::OnceLock<Arc<dyn Fn(u16) + Send + Sync>>,
    pub doorbell: SchedulerDoorbell,
    /// This scheduler's counters read by `erlang:statistics/1`.
    pub stats: ShardStatistics,
}

/// Per-scheduler counters behind `erlang:statistics/1`. The owning scheduler
/// records work and queue state. Timing increments are atomic because another
/// scheduler can reset those counters.
#[derive(Debug, Default)]
pub struct ShardStatistics {
    reductions: AtomicU64,
    turns: AtomicU64,
    queued: AtomicU32,
    running: AtomicBool,
    busy_ns: AtomicU64,
    /// Microstate time in nanoseconds: running process code, collecting
    /// garbage within a turn, and parked waiting for work.
    msacc_emulator_ns: AtomicU64,
    msacc_gc_ns: AtomicU64,
    msacc_sleep_ns: AtomicU64,
}

/// Which scheduler this thread is, for a `scheduler_id` trace flag
/// (`erts_get_scheduler_id`): the 1-based id on a scheduler thread, none on any
/// other.
pub mod scheduler_thread {
    use std::cell::Cell;

    thread_local! {
        static ID: Cell<u32> = const { Cell::new(0) };
    }

    /// Marks this thread as scheduler `id` (1-based).
    pub fn enter(id: u32) {
        ID.with(|cell| cell.set(id));
    }

    /// This thread's scheduler id, or `None` off the schedulers.
    #[must_use]
    pub fn current() -> Option<u32> {
        let id = ID.with(Cell::get);
        (id != 0).then_some(id)
    }
}

/// Microstate accounting for the process turn running on this thread.
///
/// A scheduler arms it at the start of a turn while
/// `microstate_accounting` is on, and turning accounting on arms the caller's
/// turn at once. Garbage collections inside the turn add their time, which the
/// turn then counts as `gc` rather than `emulator`. While accounting is off a
/// turn pays one relaxed load at its start and one thread-local read at its
/// end.
pub mod msacc_turn {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    thread_local! {
        static SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
        static GC_NS: Cell<u64> = const { Cell::new(0) };
    }

    /// Start accounting the current turn from now.
    #[inline]
    pub fn begin() {
        SINCE.with(|cell| cell.set(Some(Instant::now())));
        GC_NS.with(|cell| cell.set(0));
    }

    /// Whether the current turn is accounted.
    #[inline]
    #[must_use]
    pub fn armed() -> bool {
        SINCE.with(Cell::get).is_some()
    }

    /// Count a garbage collection inside the current turn.
    pub fn record_gc(elapsed: Duration) {
        let add = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        GC_NS.with(|cell| cell.set(cell.get().saturating_add(add)));
    }

    /// End the turn, returning its accounted time and the collections within
    /// it, in nanoseconds, when it was armed.
    #[inline]
    pub fn finish() -> Option<(u64, u64)> {
        let since = SINCE.with(Cell::take)?;
        let busy = u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX);
        Some((busy, GC_NS.with(|cell| cell.replace(0)).min(busy)))
    }
}

/// `VmStatistics::sampling` bit: sample busy time for `scheduler_wall_time`.
pub const SAMPLE_WALL_TIME: u8 = 1 << 0;
/// `VmStatistics::sampling` bit: account microstates.
pub const SAMPLE_MSACC: u8 = 1 << 1;

fn add_ns(counter: &AtomicU64, ns: u64) {
    counter.fetch_add(ns, Ordering::Relaxed);
}

impl ShardStatistics {
    /// Marks a process turn as started with `queued` processes still waiting.
    #[inline]
    pub fn begin_turn(&self, queued: usize) {
        self.queued.store(queued as u32, Ordering::Relaxed);
        self.running.store(true, Ordering::Relaxed);
    }

    /// Records a finished turn slice's reductions, turn count, and busy/msacc
    /// time while keeping `running` raised until post-turn dispatch finishes.
    #[inline]
    pub fn record_turn_slice(&self, reductions: u32, busy: Option<Duration>) {
        let total = self.reductions.load(Ordering::Relaxed);
        self.reductions
            .store(total.wrapping_add(u64::from(reductions)), Ordering::Relaxed);
        let turns = self.turns.load(Ordering::Relaxed);
        self.turns.store(turns.wrapping_add(1), Ordering::Relaxed);
        if let Some(busy) = busy {
            add_ns(
                &self.busy_ns,
                u64::try_from(busy.as_nanos()).unwrap_or(u64::MAX),
            );
        }
        if let Some((busy, gc)) = msacc_turn::finish() {
            add_ns(&self.msacc_gc_ns, gc);
            add_ns(&self.msacc_emulator_ns, busy - gc);
        }
    }

    /// Publishes `queued` after post-turn outcome/signal dispatch and clears `running`.
    #[inline]
    pub fn finish_turn_dispatch(&self, queued: usize) {
        self.queued.store(queued as u32, Ordering::Release);
        self.running.store(false, Ordering::Release);
    }

    /// Records a finished turn that consumed `reductions` and left `queued`
    /// processes waiting; `busy` is its wall time while `scheduler_wall_time`
    /// sampling is on. A turn [`msacc_turn`] armed adds its microstates.
    #[inline]
    pub fn end_turn(&self, reductions: u32, queued: usize, busy: Option<Duration>) {
        self.record_turn_slice(reductions, busy);
        self.finish_turn_dispatch(queued);
    }

    /// Records `elapsed` spent parked waiting for work.
    #[inline]
    pub fn record_sleep(&self, elapsed: Duration) {
        add_ns(
            &self.msacc_sleep_ns,
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
        );
    }

    /// `(emulator, gc, sleep)` microstate nanoseconds.
    #[must_use]
    pub fn msacc_ns(&self) -> (u64, u64, u64) {
        (
            self.msacc_emulator_ns.load(Ordering::Relaxed),
            self.msacc_gc_ns.load(Ordering::Relaxed),
            self.msacc_sleep_ns.load(Ordering::Relaxed),
        )
    }

    fn reset_msacc(&self) {
        self.msacc_emulator_ns.store(0, Ordering::Relaxed);
        self.msacc_gc_ns.store(0, Ordering::Relaxed);
        self.msacc_sleep_ns.store(0, Ordering::Relaxed);
    }

    /// Records an empty run queue.
    #[inline]
    pub fn idle(&self) {
        self.queued.store(0, Ordering::Relaxed);
    }

    /// Reductions completed by finished turns on this scheduler.
    #[must_use]
    pub fn reductions(&self) -> u64 {
        self.reductions.load(Ordering::Relaxed)
    }

    /// Process turns completed on this scheduler.
    #[must_use]
    pub fn turns(&self) -> u64 {
        self.turns.load(Ordering::Relaxed)
    }

    /// Runnable processes waiting in this scheduler's run queue.
    #[must_use]
    pub fn run_queue_length(&self) -> u64 {
        u64::from(self.queued.load(Ordering::Relaxed))
    }

    /// Waiting plus currently running processes on this scheduler.
    #[must_use]
    pub fn active_tasks(&self) -> u64 {
        self.run_queue_length() + u64::from(self.running.load(Ordering::Relaxed))
    }

    /// Wall time spent running process turns since sampling was enabled.
    #[must_use]
    pub fn busy_ns(&self) -> u64 {
        self.busy_ns.load(Ordering::Relaxed)
    }

    fn reset_busy(&self) {
        self.busy_ns.store(0, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct WallTimeState {
    since: Instant,
    holders: HashMap<RawWord, u64>,
}

/// VM-wide state behind `erlang:statistics/1`: the boot instant, the
/// previous readings the `SinceLastCall` elements subtract, and the
/// `scheduler_wall_time` system flag.
#[derive(Debug)]
pub struct VmStatistics {
    started: Instant,
    last_wall_clock_ms: AtomicU64,
    last_runtime_ms: AtomicU64,
    last_reductions: AtomicU64,
    /// [`SAMPLE_WALL_TIME`] | [`SAMPLE_MSACC`]: what schedulers time.
    sampling: AtomicU8,
    wall_time: Mutex<WallTimeState>,
    io_input_bytes: AtomicU64,
    io_output_bytes: AtomicU64,
}

impl VmStatistics {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last_wall_clock_ms: AtomicU64::new(0),
            last_runtime_ms: AtomicU64::new(0),
            last_reductions: AtomicU64::new(0),
            sampling: AtomicU8::new(0),
            wall_time: Mutex::new(WallTimeState {
                since: now,
                holders: HashMap::new(),
            }),
            io_input_bytes: AtomicU64::new(0),
            io_output_bytes: AtomicU64::new(0),
        }
    }

    /// Counts `bytes` received from a port, for `statistics(io)`.
    pub fn record_io_input(&self, bytes: usize) {
        self.io_input_bytes
            .fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Counts `bytes` sent to a port, for `statistics(io)`.
    pub fn record_io_output(&self, bytes: usize) {
        self.io_output_bytes
            .fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// `{Input, Output}` bytes through ports since boot.
    #[must_use]
    pub fn io_bytes(&self) -> (u64, u64) {
        (
            self.io_input_bytes.load(Ordering::Relaxed),
            self.io_output_bytes.load(Ordering::Relaxed),
        )
    }

    /// `{Total, SinceLastCall}` for `wall_clock`, in milliseconds since boot.
    pub fn wall_clock_ms(&self) -> (u64, u64) {
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Self::sample_delta(&self.last_wall_clock_ms, now)
    }

    /// `{Total, SinceLastCall}` for a cumulative reading `now` of `runtime`.
    pub fn runtime_ms(&self, now: u64) -> (u64, u64) {
        Self::sample_delta(&self.last_runtime_ms, now)
    }

    /// `{Total, SinceLastCall}` for a cumulative reading `now` of `reductions`.
    pub fn reductions(&self, now: u64) -> (u64, u64) {
        Self::sample_delta(&self.last_reductions, now)
    }

    fn sample_delta(baseline: &AtomicU64, now: u64) -> (u64, u64) {
        // Concurrent callers can publish samples in a different order from sampling.
        let last = baseline.fetch_max(now, Ordering::Relaxed);
        (now, now.saturating_sub(last))
    }

    /// What schedulers time, as [`SAMPLE_WALL_TIME`] and [`SAMPLE_MSACC`]
    /// bits, read once at the start of each turn.
    #[inline(always)]
    pub fn sampling(&self) -> u8 {
        self.sampling.load(Ordering::Relaxed)
    }

    /// Whether schedulers sample their busy time for `scheduler_wall_time`.
    #[inline(always)]
    pub fn scheduler_wall_time_enabled(&self) -> bool {
        self.sampling() & SAMPLE_WALL_TIME != 0
    }

    /// Whether `microstate_accounting` is on.
    #[inline(always)]
    pub fn msacc_enabled(&self) -> bool {
        self.sampling() & SAMPLE_MSACC != 0
    }

    /// Wall time since `scheduler_wall_time` was last turned on.
    pub fn scheduler_wall_time_total_ns(&self) -> u64 {
        let since = self
            .wall_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .since;
        u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

impl SchedulerShardDir {
    /// Park this scheduler for up to `timeout`, counting the wait as `sleep`
    /// while `msacc` (whether microstate accounting is on) is set.
    #[inline]
    pub fn park(&self, timeout: Duration, msacc: bool) {
        if msacc {
            let start = Instant::now();
            self.doorbell.park_timeout(timeout);
            self.stats.record_sleep(start.elapsed());
        } else {
            self.doorbell.park_timeout(timeout);
        }
    }

    fn new(sched_id: u16, initial_slots: usize) -> Self {
        let mut slots = Vec::with_capacity(initial_slots);
        let mut free_slots = Vec::with_capacity(initial_slots);
        for idx in (0..initial_slots as u32).rev() {
            slots.push(Arc::new(PidSlot::new_empty()));
            free_slots.push((idx, 1u16));
        }
        Self {
            sched_id,
            slots: RwLock::new(slots),
            free_slots: Mutex::new(free_slots),
            has_spawns: AtomicBool::new(false),
            spawn_inbox: Mutex::new(Vec::new_in(OriginAlloc::new())),
            has_dirty_signals: AtomicBool::new(false),
            dirty_slots: Mutex::new(Vec::new_in(OriginAlloc::new())),
            #[cfg(feature = "beam")]
            has_code_events: AtomicBool::new(false),
            #[cfg(feature = "beam")]
            code_events: Mutex::new(Vec::new()),
            control: Mutex::new(Vec::new()),
            immigrants: Mutex::new(Vec::new()),
            idle_epoch: AtomicU64::new(0),
            in_flight_control: AtomicUsize::new(0),
            in_flight_immigrants: AtomicUsize::new(0),
            exit_in_flight: AtomicUsize::new(0),
            shard_draining: AtomicBool::new(false),
            next_timer_wheel_deadline_ms: AtomicU64::new(u64::MAX),
            dirty_waiters: AtomicU32::new(0),
            worker_started: AtomicBool::new(false),
            lazy_spawner: std::sync::OnceLock::new(),
            doorbell: SchedulerDoorbell::new(),
            stats: ShardStatistics::default(),
        }
    }

    /// Marks this shard's OS worker thread as started, returning `true` on the `false -> true` transition.
    #[inline]
    pub fn mark_worker_started(&self) -> bool {
        self.worker_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Increments the count of local actors parked on `AwaitDirty` on this shard.
    #[inline(always)]
    pub fn inc_dirty_waiters(&self) {
        self.dirty_waiters.fetch_add(1, Ordering::Relaxed);
    }

    /// Decrements the count of local actors parked on `AwaitDirty` on this shard.
    #[inline(always)]
    pub fn dec_dirty_waiters(&self) {
        let _ = self
            .dirty_waiters
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                Some(n.saturating_sub(1))
            });
    }

    /// Number of local actors currently parked on `AwaitDirty` on this shard.
    #[inline(always)]
    #[must_use]
    pub fn dirty_waiters(&self) -> u32 {
        self.dirty_waiters.load(Ordering::Relaxed)
    }

    /// Whether this shard's OS worker thread has been started.
    #[inline(always)]
    #[must_use]
    pub fn is_worker_started(&self) -> bool {
        self.worker_started.load(Ordering::Acquire)
    }

    /// Registers the first lazy worker spawner. Later registrations have no
    /// effect. The callback must tolerate concurrent calls until it starts the worker.
    pub fn set_lazy_spawner(&self, spawner: Arc<dyn Fn(u16) + Send + Sync>) {
        let _ = self.lazy_spawner.set(spawner);
    }

    #[inline(always)]
    pub fn ensure_worker_started(&self) {
        if !self.worker_started.load(Ordering::Acquire) {
            self.start_worker_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn start_worker_cold(&self) {
        if let Some(spawner) = self.lazy_spawner.get() {
            spawner(self.sched_id);
        }
    }

    /// Publishes this shard's earliest `LocalTimerWheel` deadline (`u64::MAX` when none).
    #[inline]
    pub fn set_timer_wheel_deadline_hint(&self, deadline_ms: u64) {
        self.next_timer_wheel_deadline_ms
            .store(deadline_ms, Ordering::Release);
    }

    /// Earliest `LocalTimerWheel` deadline published by this shard, if any.
    #[inline]
    #[must_use]
    pub fn timer_wheel_deadline_hint(&self) -> Option<u64> {
        let d = self.next_timer_wheel_deadline_ms.load(Ordering::Acquire);
        (d != u64::MAX).then_some(d)
    }

    #[inline]
    /// Queues `slot`, the process at `slot_idx` here, for this scheduler's next
    /// signal drain, unless this scheduler's list already holds it. A mark left
    /// on another scheduler's list by a sender that read the process's route
    /// before a move does not stop it: that scheduler finds no process there.
    pub fn notify_slot_dirty(&self, slot: &PidSlot, slot_idx: u32) {
        let mark = u32::from(self.sched_id) + 1;
        if slot.dirty_queued.swap(mark, Ordering::AcqRel) != mark {
            let mut guard = self
                .dirty_slots
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.push(slot_idx);
            self.has_dirty_signals.store(true, Ordering::Release);
        }
    }

    #[inline(always)]
    pub fn has_pending_dirty_signals(&self) -> bool {
        self.has_dirty_signals.load(Ordering::Acquire)
    }

    /// Swaps the dirty list into an empty reusable buffer owned by this scheduler.
    #[inline]
    pub fn drain_dirty_slots(&self, out: &mut Vec<u32, OriginAlloc<Processes>>) {
        debug_assert!(out.is_empty());
        if !self.has_dirty_signals.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self
            .dirty_slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.has_dirty_signals.store(false, Ordering::Release);
        core::mem::swap(&mut *guard, out);
    }

    fn note_idle_change(&self) {
        self.idle_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Marks a process on this scheduler as exiting until [`Self::note_exit_finished`].
    pub fn note_exit_started(&self) {
        self.exit_in_flight.fetch_add(1, Ordering::AcqRel);
    }

    /// Ends an exit whose hooks ran and whose waiters can see its record.
    pub fn note_exit_finished(&self) {
        self.note_idle_change();
        self.exit_in_flight.fetch_sub(1, Ordering::AcqRel);
    }

    /// Whether this scheduler has no queued or half-handled spawns, control work,
    /// migrations or exits.
    fn is_settled(&self) -> bool {
        !self.has_pending_spawns()
            && !self.shard_draining.load(Ordering::Acquire)
            && self.in_flight_control.load(Ordering::Acquire) == 0
            && self.in_flight_immigrants.load(Ordering::Acquire) == 0
            && self.exit_in_flight.load(Ordering::Acquire) == 0
    }

    /// An estimate of this shard's process-table entries in bytes, as
    /// `(allocated, used)`: a fixed per-entry size times every slot, and times
    /// every slot not on the free list. Used therefore includes slots held by a
    /// reservation in progress or a guest reservation, not only live processes.
    /// The two counts are read under separate locks, and spare vector capacity
    /// is not counted.
    fn process_table_bytes(&self) -> (usize, usize) {
        // An entry is the table's `Arc` pointer and its shared allocation:
        // the two reference counts and the slot.
        const ENTRY: usize = core::mem::size_of::<Arc<PidSlot>>()
            + 2 * core::mem::size_of::<usize>()
            + core::mem::size_of::<PidSlot>();
        let slots = self
            .slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        let vacant = self
            .free_slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        (slots * ENTRY, slots.saturating_sub(vacant) * ENTRY)
    }

    pub(crate) fn reserve_slot(
        &self,
        quota: Option<&Arc<IsolateQuotaAccount>>,
        new: &NewProcess,
    ) -> (RawWord, u32, Arc<PidSlot>) {
        let popped = self
            .free_slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        if let Some((slot_idx, generation)) = popped {
            let slot_arc = Arc::clone(
                &self.slots.read().unwrap_or_else(PoisonError::into_inner)[slot_idx as usize],
            );
            slot_arc.activate(generation, self.sched_id, slot_idx, quota, new);
            let pid = RawWord::local_pid(self.sched_id, generation, slot_idx);
            return (pid, slot_idx, slot_arc);
        }
        let mut guard = self.slots.write().unwrap_or_else(PoisonError::into_inner);
        let slot_idx = guard.len() as u32;
        let generation = 1u16;
        let slot_arc = Arc::new(PidSlot::new_empty());
        slot_arc.activate(generation, self.sched_id, slot_idx, quota, new);
        guard.push(Arc::clone(&slot_arc));
        let pid = RawWord::local_pid(self.sched_id, generation, slot_idx);
        (pid, slot_idx, slot_arc)
    }

    /// Restores a resident boot-snapshot process at its exact `(slot_idx, generation)` coordinate.
    fn restore_slot_exact(
        &self,
        slot_idx: u32,
        generation: u16,
        initial_call: Option<(u32, u32, u8)>,
        quota: Option<&Arc<IsolateQuotaAccount>>,
    ) {
        let mut slots_guard = self.slots.write().unwrap_or_else(PoisonError::into_inner);
        let mut free_guard = self
            .free_slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let need_len = (slot_idx as usize) + 1;
        while slots_guard.len() < need_len {
            let new_idx = slots_guard.len() as u32;
            slots_guard.push(Arc::new(PidSlot::new_empty()));
            if new_idx != slot_idx {
                free_guard.push((new_idx, 1u16));
            }
        }
        free_guard.retain(|&(idx, _)| idx != slot_idx);
        let slot_arc = Arc::clone(&slots_guard[slot_idx as usize]);
        let new = NewProcess {
            initial_call,
            ..NewProcess::default()
        };
        slot_arc.activate(generation, self.sched_id, slot_idx, quota, &new);
    }

    /// Reserves an index here for a process another scheduler's pid names, which
    /// `process_flag(scheduler, N)` moved here. No pid of this scheduler names the
    /// index while it is held; [`Self::release_guest_slot`] returns it.
    pub fn reserve_guest_slot(&self) -> (u32, u16) {
        if let Some(free) = self
            .free_slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
        {
            return free;
        }
        let mut guard = self.slots.write().unwrap_or_else(PoisonError::into_inner);
        let slot_idx = guard.len() as u32;
        guard.push(Arc::new(PidSlot::new_empty()));
        (slot_idx, 1)
    }

    /// Returns a guest index [`Self::reserve_guest_slot`] reserved, with the
    /// generation its next pid takes.
    pub fn release_guest_slot(&self, slot_idx: u32, generation: u16) {
        self.free_slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((slot_idx, generation));
    }

    /// Frees `pid`'s slot and returns the signals that reached it after its owner's
    /// last drain. Returns `None` if `pid` has no current reservation here.
    #[must_use]
    pub fn release_slot(
        &self,
        pid: RawWord,
    ) -> Option<Vec<SignalEnvelope, OriginAlloc<Processes>>> {
        let (sched, cur_gen, slot_idx) = pid.as_pid()?;
        if sched != self.sched_id {
            return None;
        }
        let slot = self.slot_arc(slot_idx)?;
        let residual = slot.close_inbox(cur_gen, true)?;
        let mut next_gen = cur_gen.wrapping_add(1) & 0x3FFF;
        if next_gen == 0 {
            next_gen = 1;
        }
        self.free_slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((slot_idx, next_gen));
        Some(residual)
    }

    #[inline]
    pub fn slot_arc(&self, slot_idx: u32) -> Option<Arc<PidSlot>> {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(slot_idx as usize)
            .cloned()
    }

    pub fn enqueue_spawn(&self, req: PendingSpawn) {
        self.push_spawn(req, || {});
        self.ensure_worker_started();
        self.doorbell.notify();
    }

    /// [`Self::enqueue_spawn`] for a spawner that still holds `custody` of the
    /// child. The scheduler takes over as the child is queued, so no unwind can
    /// release a pid the scheduler may already run. Returns the birth watcher.
    pub fn enqueue_spawn_with_custody<W: BirthWatcher>(
        &self,
        req: PendingSpawn,
        mut custody: SpawnCustody<'_, W>,
    ) -> Option<W> {
        debug_assert_eq!(req.pid, custody.pid_guard.pid);
        self.push_spawn(req, || custody.commit_in_lock());
        custody.start_thread();
        self.ensure_worker_started();
        self.doorbell.notify();
        custody.birth_watcher.take()
    }

    /// Queues `req` and runs `committed`, which must not fail, lock or drop
    /// anything, before a worker can take it.
    fn push_spawn(&self, req: PendingSpawn, committed: impl FnOnce()) {
        let mut guard = self
            .spawn_inbox
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push(req);
        committed();
        self.note_idle_change();
        self.has_spawns.store(true, Ordering::Release);
    }

    #[inline(always)]
    pub fn has_pending_spawns(&self) -> bool {
        self.has_spawns.load(Ordering::Acquire)
    }

    /// Queues control work for this scheduler's next drain and wakes it.
    pub fn post_control(&self, item: crate::trace_registry::ShardControl) {
        self.in_flight_control.fetch_add(1, Ordering::AcqRel);
        self.note_idle_change();
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(item);
        self.has_spawns.store(true, Ordering::Release);
        self.ensure_worker_started();
        self.doorbell.notify();
    }

    /// Takes the queued control work. Call after [`Self::drain_spawns`] found the
    /// shared `has_spawns` flag raised.
    pub fn take_control(&self) -> Vec<crate::trace_registry::ShardControl> {
        core::mem::take(&mut *self.control.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Hands `immigrant`, a runnable process `process_flag(scheduler, N)` moves
    /// here between its turns, to this scheduler and wakes it.
    pub fn post_immigrant(&self, immigrant: crate::Actor) {
        self.in_flight_immigrants.fetch_add(1, Ordering::AcqRel);
        self.note_idle_change();
        self.immigrants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(immigrant);
        self.has_spawns.store(true, Ordering::Release);
        self.ensure_worker_started();
        self.doorbell.notify();
    }

    /// The processes moved here since the last call, in the order they came.
    pub fn take_immigrants(&self) -> Vec<crate::Actor> {
        core::mem::take(&mut *self.immigrants.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Records that one item from [`Self::take_control`] was handled.
    pub fn control_handled(&self) {
        self.in_flight_control.fetch_sub(1, Ordering::AcqRel);
    }

    /// Records that one process from [`Self::take_immigrants`] is resident here.
    pub fn immigrant_settled(&self) {
        self.in_flight_immigrants.fetch_sub(1, Ordering::AcqRel);
    }

    /// Ends the drain [`Self::drain_spawns`] began, once the owning worker has
    /// handled everything it took.
    pub fn finish_drain(&self) {
        self.note_idle_change();
        self.shard_draining.store(false, Ordering::Release);
    }

    /// The owning worker supplies an empty reusable buffer. The wake flag also
    /// covers control work and immigrants, so drain those lanes after this call,
    /// then call [`Self::finish_drain`].
    pub fn drain_spawns(&self, out: &mut Vec<PendingSpawn, OriginAlloc<Processes>>) {
        debug_assert!(out.is_empty());
        if !self.has_spawns.load(Ordering::Acquire) {
            return;
        }
        // Raised before the wake flag drops, so an idle check sees one or the other.
        self.shard_draining.store(true, Ordering::Release);
        let mut guard = self
            .spawn_inbox
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.has_spawns.store(false, Ordering::Release);
        core::mem::swap(&mut *guard, out);
    }

    /// Delivers a code coordinator decision to this scheduler and wakes it.
    #[cfg(feature = "beam")]
    pub fn push_code_event(&self, event: CodeEvent) {
        if self.lazy_spawner.get().is_some() && !self.worker_started.load(Ordering::Acquire) {
            return;
        }
        {
            let mut guard = self
                .code_events
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.push(event);
            self.has_code_events.store(true, Ordering::Release);
        }
        self.doorbell.notify();
    }

    #[cfg(feature = "beam")]
    #[inline(always)]
    pub fn has_pending_code_events(&self) -> bool {
        self.has_code_events.load(Ordering::Acquire)
    }

    #[cfg(feature = "beam")]
    pub fn drain_code_events(&self, out: &mut Vec<CodeEvent>) {
        if !self.has_code_events.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self
            .code_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.has_code_events.store(false, Ordering::Release);
        core::mem::swap(&mut *guard, out);
    }
}

/// Cross-scheduler OTP BIF timer entry (`erlang:start_timer/3,4`, `erlang:send_after/3,4`).
pub struct ScheduledBifTimer {
    /// Local `Pid` or registered `Atom` destination.
    pub dest: RawWord,
    /// Virtual or monotonic expiration timestamp in milliseconds.
    pub deadline_ms: u64,
    /// Detached message (`{timeout, TimerRef, Msg}` or `Msg`).
    pub payload: DetachedTerm,
}

/// The cookie a distribution handshake uses, as `auth:get_cookie(Node)` answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreCookieReply {
    /// The atom `auth` holds for the peer.
    Cookie(String),
    /// `auth` holds a value that is not an atom; the handshake fails.
    Invalid,
    /// No `auth` process runs: OTP then authenticates with `nocookie`.
    Absent,
    /// `auth` did not answer; the handshake fails.
    Unavailable,
    /// This node has no `auth` of its own; the node's configured cookie applies.
    Default,
}

/// The completed `net_kernel` start options handed to [`CoreSubsystemHooks::dist_start`]
/// (`net_kernel:make_init_opts/1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreDistStartRequest {
    /// The `name` option: a bare name or `Name@Host`.
    pub name_atom: u32,
    /// `name_domain =:= longnames`.
    pub longnames: bool,
    /// `net_ticktime`, in milliseconds and already a multiple of `tick_intensity`.
    pub net_ticktime_ms: u64,
    /// `net_tickintensity` (`4..=1000`).
    pub tick_intensity: u32,
    /// `hidden`.
    pub hidden: bool,
    /// `dist_listen`: whether the node accepts connections and registers with
    /// EPMD. A node named `undefined` never listens; its first peer names it.
    pub listen: bool,
    /// Whether the node's registrar is OTP's `erl_epmd`, which registers with an
    /// EPMD the VM provides. A custom `epmd_module` needs none.
    pub erl_epmd: bool,
}

/// What a send hook answers when the sender must suspend and re-run the send
/// once its destination resumes it with `PollHome`: a busy port or a busy
/// distribution connection (`busy_dist_port`).
pub const ERR_SENDER_SUSPENDED: u32 = u32::MAX;

/// The requester's side of a sequentially traced distributed spawn
/// (`dsig_send_spawn_request`, `dist.c`): the request is presented as two sends,
/// `{spawn_request, Ref, From, GroupLeader, MFA, Opts}` at `first_serial` and the
/// argument list at `token.serial`, and `DOP_SPAWN_REQUEST_TT` carries `token`.
#[derive(Clone, Debug)]
pub struct SpawnSeqTrace {
    /// The token after both sends.
    pub token: DetachedSeqTraceToken,
    /// The serial of the first send.
    pub first_serial: u64,
    /// The system sequential tracer when the token traces sends.
    pub tracer: Option<RawWord>,
}

/// Error returned by upfront admission reservation or commit for a same-pid
/// reentrant `#[bif(typed)]` invocation.
#[cfg(feature = "beam")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReentrantBifReserveErr {
    /// Host does not support reentrant BIFs (for example an unattached host or a
    /// synchronous sandbox rejecting `Thread` admission).
    Unsupported,
    /// Requested schedule feature is disabled (for example `Fiber` without `feature = "fiber"`).
    FeatureDisabled,
    /// Thread pool saturated, persistent fiber-stack quota exceeded, or OS thread spawn failed.
    SystemLimit,
}

/// Opaque RAII admission reservation (holding a `ThreadPermit` or persistent
/// fiber-stack quota guard). Dropping without calling
/// [`CoreSubsystemHooks::commit_reentrant_bif`] rolls the reservation back automatically.
#[cfg(feature = "beam")]
pub type ReentrantReservationGuard = Box<dyn core::any::Any + Send>;

/// Pluggable VM-wide runtime subsystem hooks (ports, socket monitors, distribution,
/// OS-scheduler thread TLS bindings, and actor-exit resource cleanup) installed on
/// [`PidSlotDirectory`] without introducing Tokio or upper-layer dependencies into `dreamvm-core-*`.
///
/// On process exit the scheduler calls the exit hooks in this order: ports are closed
/// ([`Self::on_exit_close_ports`]) and tables settled ([`Self::on_exit_release_tables`]),
/// owner resources are notified ([`Self::on_exit_owner_resources`]) before the heap is
/// dropped, the process's links and monitors are signalled, the closed ports'
/// notices are delivered ([`Self::deliver_port_notices`]), and then
/// [`Self::on_actor_exit`] runs. Each method's own documentation states its constraint.
#[allow(unused_variables, clippy::too_many_arguments)]
pub trait CoreSubsystemHooks: Send + Sync {
    /// Invoked on each OS scheduler worker thread when subsystem hooks are installed or refreshed.
    fn on_scheduler_thread_start(&self, sched_id: u16) {}

    /// Invoked on each OS scheduler worker thread immediately before thread exit.
    fn on_scheduler_thread_stop(&self, sched_id: u16) {}

    /// Invoked synchronously whenever an actor exits (`terminate_actor`).
    /// Closes the ports `dead_pid` is linked to, with the exit `reason`. The scheduler calls
    /// it before the dead process's links and monitors are signalled, so a monitor's `'DOWN'`
    /// is never observable while a port the process owned is still open
    /// (`erts_continue_exit_process`: links, which close ports, precede monitors).
    ///
    /// The ports' own notices (`'EXIT'` to their links, `'DOWN'` to their monitors) are
    /// returned and sent by [`Self::deliver_port_notices`] after the process's own monitors
    /// are signalled: OTP schedules them, so they arrive later.
    fn on_exit_close_ports(&self, dead_pid: RawWord, reason: &DetachedTerm) -> Vec<PortNotice> {
        Vec::new()
    }

    /// Sends the notices [`Self::on_exit_close_ports`] returned.
    fn deliver_port_notices(&self, notices: Vec<PortNotice>) {}

    /// Settles the ETS tables `dead_pid` owned or fixed: each owned table passes to a live
    /// heir, which is sent `'ETS-TRANSFER'`, or is deleted. The scheduler calls it once the
    /// process is dead and before its links and monitors are signalled, as
    /// `erts_continue_exit_process` runs `erts_db_process_exiting` before either: whoever
    /// observes the exit finds the heir owning the table, and the heir receives
    /// `'ETS-TRANSFER'` before the process's `'EXIT'` and `'DOWN'`.
    fn on_exit_release_tables(&self, dead_pid: RawWord) {}

    /// Invoked during an owner process's exit sweep **strictly before** `drop(actor)`
    /// retires its heap `ColdCustodyTable`, so `#[resource(on_owner_down = ...)]`
    /// hooks run deterministically before the resources' drop-driven `force_close`.
    fn on_exit_owner_resources(&self, dead_pid: RawWord, reason: &DetachedTerm) {}

    /// A process has exited with `reason`. `seq_token` is the `seq_trace` token it
    /// held, which its link exits to other nodes carry.
    fn on_actor_exit(
        &self,
        dead_pid: RawWord,
        reason_atom: u32,
        reason: &DetachedTerm,
        seq_token: Option<&DetachedSeqTraceToken>,
    ) {
    }

    /// Runs the VM resource table's pending finalizers on a scheduler thread. A host with
    /// native resource callbacks (Rustler destructors) also runs those here.
    fn drain_resource_finalizers(&self, table: &SharedColdResourceTable) {
        let _ = table.drain_finalizers();
    }

    /// `erlang:open_port/2` / `erts_internal:open_port/2`.
    fn open_port(
        &self,
        sched_home: u16,
        caller_pid: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
        name_w: RawWord,
        opts_w: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<RawWord, u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:port_command/2,3` / `erts_internal:port_command/2,3`.
    ///
    /// The port operations a process calls leave the trace messages the port
    /// reports in `traces`, which the caller delivers after its own. `data` is
    /// `None` for iodata the caller could not flatten: a busy port suspends the
    /// caller before that is reported as `badarg`.
    fn port_command(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        data: Option<&[u8]>,
        flags: u32,
        traces: &mut dyn PortTraceSink,
    ) -> Result<PortCmdResult, u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:exit(Port, Reason)`: terminates `port` with `reason`, which its links and
    /// monitors observe. A closed or unknown port is ignored.
    fn port_exit(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        reason: &DetachedTerm,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        Err(ATOM_BADARG)
    }

    /// Whether `port`'s driver is soft-busy capable (`ERL_DRV_FLAG_SOFT_BUSY`), the only
    /// drivers that accept `port_command(Port, Data, [force])`.
    fn port_supports_force(&self, port: RawWord) -> bool {
        false
    }

    /// `erlang:port_close/1` (`via_msg = false`) or `Port ! {Owner, close}` (`via_msg = true`).
    fn port_close(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        via_msg: bool,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:port_connect/2` or `Port ! {Owner, {connect, Pid}}`.
    fn port_connect(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner: RawWord,
        via_msg: bool,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:port_control/3` / `erts_internal:port_control/3`.
    fn port_control(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        cmd: u32,
        data: &[u8],
        traces: &mut dyn PortTraceSink,
    ) -> Result<Vec<u8>, u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:port_control/3` from a process that can park: the driver may
    /// answer later with a [`SignalEnvelope::PortControlComplete`].
    fn port_control_start(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        cmd: u32,
        data: &[u8],
        traces: &mut dyn PortTraceSink,
    ) -> Result<PortControlStart, u32> {
        let reply = self.port_control(port, caller_pid, cmd, data, traces)?;
        Ok(PortControlStart::Ready {
            reply,
            return_binary: false,
        })
    }

    /// `erlang:port_call/3` / `erts_internal:port_call/3`.
    fn port_call(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:port_info/1,2` / `erts_internal:port_info/1,2`.
    fn port_info(
        &self,
        port: RawWord,
        item_atom: Option<u32>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<RawWord, u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:port_set_data/2`: stores `data` in the port's data cell.
    fn port_set_data(&self, port: RawWord, data: DetachedTerm) -> Result<(), u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:port_get_data/1`: the port's data cell as a term on `heap`
    /// (`undefined` until one is stored).
    fn port_get_data(&self, port: RawWord, heap: &mut RegionOwner) -> Result<RawWord, u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:ports/0`.
    fn live_ports(&self) -> Vec<RawWord> {
        Vec::new()
    }

    /// Returns `true` iff `port` currently names an open local port.
    fn is_port_alive(&self, port: RawWord) -> bool {
        false
    }

    /// Returns the connected owner `Pid` of `port` if `port` is currently open.
    fn port_connected_owner(&self, port: RawWord) -> Option<RawWord> {
        None
    }

    /// `erlang:link(Port)`.
    fn link_port(
        &self,
        port: RawWord,
        pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:unlink(Port)`.
    fn unlink_port(
        &self,
        port: RawWord,
        pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:trace(Port, How, Flags)` for one session (`None` is the legacy
    /// one); `None` for a closed port.
    fn set_port_tracing(
        &self,
        port: RawWord,
        session: Option<i64>,
        on: bool,
        mask: u32,
        tracer: RawWord,
    ) -> Option<Result<(), AlreadyTraced>> {
        None
    }

    /// The sessions tracing a live port.
    fn port_tracing(&self, port: RawWord) -> Option<Vec<PortTracer>> {
        None
    }

    /// Stops a destroyed trace session's tracing of every port.
    fn clear_port_session_tracing(&self, session: i64) {}

    /// `erlang:monitor(port, Port)`; `name` is the registered name monitored by, or `0`.
    fn monitor_port(
        &self,
        port: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        name: u32,
    ) -> bool {
        false
    }

    /// `erlang:demonitor(Ref)` for a port monitor.
    fn demonitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        false
    }

    /// `erlang:monitor(socket, {'$socket', Handle})`. A live socket that closes
    /// sends a [`SignalEnvelope::SocketDown`].
    fn monitor_socket(
        &self,
        sock_word: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<SocketMonitorAttach, u32> {
        Err(ATOM_BADARG)
    }

    /// `erlang:demonitor(Ref)` for a socket monitor.
    fn demonitor_socket(&self, sock_handle: (u32, u32), mon_ref_id: u64) {}

    /// The distribution hooks to which the default methods forward. A partial
    /// implementation can override individual methods. The delegation chain
    /// must be acyclic. With no delegate, each method uses its documented default.
    fn dist_delegate(&self) -> Option<&dyn CoreSubsystemHooks> {
        None
    }

    /// What a remote monitor `mon_ref_id` watches, as `process_info(_, monitors)`
    /// lists it: the remote pid, or `{Name, Node}` for one made by name. `None`
    /// when no such monitor is armed.
    fn dist_remote_monitor_target(&self, mon_ref_id: u64) -> Option<DetachedTerm> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_remote_monitor_target(mon_ref_id);
        }
        None
    }

    /// `erlang:is_alive/0`.
    fn dist_is_alive(&self) -> bool {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_is_alive();
        }
        false
    }

    /// `net_kernel:longnames/0` (`None` => `ignored`, `Some(b)` => `true | false`).
    fn dist_longnames(&self) -> Option<bool> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_longnames();
        }
        None
    }

    /// `net_kernel:get_net_ticktime/0`.
    fn dist_get_net_ticktime(&self) -> u64 {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_get_net_ticktime();
        }
        60
    }

    /// `net_kernel:set_net_ticktime/1,2` (`"unchanged"`, `"change_initiated"`, or `"ignored"`).
    fn dist_set_net_ticktime(&self, secs: u64) -> &'static str {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_set_net_ticktime(secs);
        }
        "ignored"
    }

    /// `erlang:nodes/0,1`.
    fn dist_nodes(
        &self,
        filter_words: Option<&[RawWord]>,
        atoms: &AtomTable,
    ) -> Result<Vec<u32>, u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_nodes(filter_words, atoms);
        }
        Ok(Vec::new())
    }

    /// `net_kernel`'s connection setup for `net_kernel:connect_node/1`: dials
    /// `node_atom` without waiting, then sends `caller_pid` `{Ref, true | false}`
    /// once the attempt settles.
    ///
    /// # Errors
    ///
    /// The atom the call raises when there is no distribution to dial with.
    fn dist_connect_node(
        &self,
        caller_pid: RawWord,
        reply_ref_id: u64,
        node_atom: u32,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_connect_node(caller_pid, reply_ref_id, node_atom, atoms);
        }
        Err(atoms.intern("not_supported"))
    }

    /// `erlang:disconnect_node/1` (`true`, `false`, or `ignored` atom id).
    fn dist_disconnect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_disconnect_node(node_atom, atoms);
        }
        Ok(atoms.intern("ignored"))
    }

    /// `net_kernel:monitor_nodes/1,2` with options the caller has validated. A node that
    /// can never be distributed sees no other node come or go, so the default accepts.
    fn dist_monitor_nodes(
        &self,
        caller_pid: RawWord,
        flag: bool,
        opts: CoreMonitorNodesOpts,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_monitor_nodes(caller_pid, flag, opts);
        }
        Ok(())
    }

    /// `erlang:monitor_node/2,3`; the default is a node that is not alive.
    fn dist_monitor_node(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_monitor_node(caller_pid, node_atom, flag, atoms);
        }
        monitor_node_when_not_alive(node_atom, atoms)
    }

    /// `erlang:monitor_node/3` with `allow_passive_connect`.
    /// Without a delegate this uses `dist_monitor_node`, ignoring the option.
    fn dist_monitor_node_opts(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        allow_passive_connect: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_monitor_node_opts(
                caller_pid,
                node_atom,
                flag,
                allow_passive_connect,
                atoms,
            );
        }
        self.dist_monitor_node(caller_pid, node_atom, flag, atoms)
    }

    /// Outbound send to an external remote `Pid` (`HDR_EXTERNAL_ID`).
    /// A distribution owner reports `"ok"`, `"noconnect"`, or `"nosuspend"`
    /// for `erlang:send/3`. Without a delegate the default discards the message
    /// and returns `"noconnect"` when requested, otherwise `"ok"`.
    /// `seq_token` is the sender's token for a `DOP_SEND_TT`, already advanced
    /// and traced as the send.
    #[allow(clippy::too_many_arguments)]
    fn dist_send_remote_pid(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_send_remote_pid(
                caller_pid,
                remote_pid_word,
                msg_word,
                noconnect,
                nosuspend,
                seq_token,
                heap,
                atoms,
            );
        }
        Ok(if noconnect { "noconnect" } else { "ok" })
    }

    /// Outbound send to an external remote alias `Ref` (`HDR_EXTERNAL_ID` / `EXT_KIND_REF`).
    /// Uses the same return values and default as [`Self::dist_send_remote_pid`].
    #[allow(clippy::too_many_arguments)]
    fn dist_send_remote_alias(
        &self,
        caller_pid: RawWord,
        remote_alias_ref_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_send_remote_alias(
                caller_pid,
                remote_alias_ref_word,
                msg_word,
                noconnect,
                nosuspend,
                seq_token,
                heap,
                atoms,
            );
        }
        Ok(if noconnect { "noconnect" } else { "ok" })
    }

    /// Outbound send to `{RegName, RemoteNode}`.
    /// Uses the same return values and default as [`Self::dist_send_remote_pid`].
    fn dist_send_remote_reg(
        &self,
        caller_pid: RawWord,
        reg_atom: u32,
        node_atom: u32,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_send_remote_reg(
                caller_pid, reg_atom, node_atom, msg_word, noconnect, nosuspend, seq_token, heap,
                atoms,
            );
        }
        Ok(if noconnect { "noconnect" } else { "ok" })
    }

    /// Outbound `erlang:link(RemotePid)`.
    /// Without a delegate the default returns `Ok(())` without creating a link.
    fn dist_link_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        trap_exit: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_link_remote(caller_pid, remote_pid_word, trap_exit, heap, atoms);
        }
        Ok(())
    }

    /// Outbound `erlang:unlink(RemotePid)`.
    /// Without a delegate the default returns `Ok(())` without removing a link.
    fn dist_unlink_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        heap: &RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_unlink_remote(caller_pid, remote_pid_word, heap, atoms);
        }
        Ok(())
    }

    /// Outbound `erlang:monitor(process, RemotePid | {RegName, RemoteNode}, Opts)`.
    /// `tag` is `{tag, Tag}`'s term on `heap`, which replaces `'DOWN'` in the
    /// monitor's down message.
    /// Without a delegate the default returns `Ok(())` without creating a monitor.
    fn dist_monitor_remote(
        &self,
        caller_pid: RawWord,
        target_word: RawWord,
        mon_ref_id: u64,
        tag: Option<RawWord>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_monitor_remote(
                caller_pid,
                target_word,
                mon_ref_id,
                tag,
                heap,
                atoms,
            );
        }
        Ok(())
    }

    /// Outbound `erlang:demonitor(Ref)` for a remote monitor.
    fn dist_demonitor_remote(&self, caller_pid: RawWord, mon_ref_id: u64) {
        if let Some(delegate) = self.dist_delegate() {
            delegate.dist_demonitor_remote(caller_pid, mon_ref_id);
        }
    }

    /// Outbound `erlang:exit(Target, Reason)` to a pid or process alias on another node.
    /// Without a delegate the default returns `Ok(())` without sending a signal.
    fn dist_exit_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        reason_word: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_exit_remote(
                caller_pid,
                remote_pid_word,
                reason_word,
                heap,
                atoms,
            );
        }
        Ok(())
    }

    /// Outbound `erlang:group_leader(Leader, Pid)` for a `Pid` on another node
    /// (`DOP_GROUP_LEADER`). `Err(badarg)` when `remote_pid_word` names this node's own
    /// earlier incarnation. Without a delegate the default sends nothing.
    fn dist_group_leader_remote(
        &self,
        caller_pid: RawWord,
        leader_word: RawWord,
        remote_pid_word: RawWord,
        heap: &mut RegionOwner,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_group_leader_remote(
                caller_pid,
                leader_word,
                remote_pid_word,
                heap,
            );
        }
        Ok(())
    }

    /// The `net_kernel` process's answer to cookie request `req_id`, which a
    /// distribution handshake sent it (`dreamvm_internal:cookie_reply/2`).
    fn dist_cookie_reply(&self, req_id: u64, reply: CoreCookieReply) {
        if let Some(delegate) = self.dist_delegate() {
            delegate.dist_cookie_reply(req_id, reply);
        }
    }

    /// The `net_kernel` process's answer to address request `req_id`, which a dial
    /// sent it (`dreamvm_internal:address_reply/2`): the peer's distribution
    /// address, or `None` when its `epmd_module` could not resolve it.
    fn dist_address_reply(&self, req_id: u64, address: Option<std::net::SocketAddr>) {
        if let Some(delegate) = self.dist_delegate() {
            delegate.dist_address_reply(req_id, address);
        }
    }

    /// Starts distribution for `net_kernel:start/1,2` without blocking the caller's scheduler.
    ///
    /// On `Ok(())` the owner later sends `{Ref, Result}` to `caller_pid`, where `Ref` is
    /// the local reference with id `reply_ref_id`. `Result` is `ok` for a node that is
    /// already running, `{listen, Node}` when the caller must bind and register the
    /// node `Node` ([`Self::dist_listen`], then [`Self::dist_publish`]), or
    /// `{error, Reason}`. An `Err` atom means no bring-up was attempted and no reply
    /// follows.
    fn dist_start(
        &self,
        caller_pid: RawWord,
        reply_ref_id: u64,
        request: CoreDistStartRequest,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_start(caller_pid, reply_ref_id, request, atoms);
        }
        let _ = (caller_pid, reply_ref_id, request);
        Err(atoms.intern("not_supported"))
    }

    /// Hands the node name prepared at boot to `caller_pid`, the bare `net_kernel`
    /// of a boot that runs no kernel `net_sup`. The caller then binds the listener
    /// and registers the node, as it does after [`Self::dist_start`] answers
    /// `{listen, Node}`. Returns the node's name atom, or `None` when no boot node
    /// is waiting or a start is already in progress.
    fn dist_take_boot_node(&self, caller_pid: RawWord, atoms: &AtomTable) -> Option<u32> {
        self.dist_delegate()
            .and_then(|delegate| delegate.dist_take_boot_node(caller_pid, atoms))
    }

    /// Binds the listener of the node [`Self::dist_start`] answered `{listen, Node}`
    /// for, on the first free port of `first..=last` (port `0` picks any), as
    /// `inet_tcp_dist:listen_loop/4` does. Returns the bound port, or the reason atom.
    fn dist_listen(&self, first: u16, last: u16, atoms: &AtomTable) -> Result<u16, u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_listen(first, last, atoms);
        }
        let _ = (first, last);
        Err(atoms.intern("not_supported"))
    }

    /// Publishes the node [`Self::dist_listen`] bound, under the `creation` its
    /// registrar assigned, and starts accepting on it.
    fn dist_publish(&self, creation: u32, atoms: &AtomTable) -> Result<(), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_publish(creation, atoms);
        }
        let _ = creation;
        Err(atoms.intern("not_supported"))
    }

    /// The connection id of the live connection to `node_atom`, if any
    /// (`erlang:nodes/2`'s `connection_id`).
    fn dist_connection_id(&self, node_atom: u32, atoms: &AtomTable) -> Option<u64> {
        self.dist_delegate()
            .and_then(|delegate| delegate.dist_connection_id(node_atom, atoms))
    }

    /// Tears down distribution that [`Self::dist_start`] brought up, or abandons one
    /// not yet published, and restores the `nonode@nohost` identity. Returns `false`
    /// when no such distribution exists.
    fn dist_stop(&self) -> bool {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_stop();
        }
        false
    }

    /// `erts_internal:dist_spawn_request(Node, {M, F, A}, Opts, Type)`.
    #[allow(clippy::too_many_arguments)]
    fn dist_spawn_request(
        &self,
        caller_pid: RawWord,
        group_leader: RawWord,
        node_atom: u32,
        mod_atom: u32,
        fun_atom: u32,
        arg_list_word: RawWord,
        opts_list_word: RawWord,
        is_spawn_opt: bool,
        seq_trace: Option<SpawnSeqTrace>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(u64, bool), u32> {
        if let Some(delegate) = self.dist_delegate() {
            return delegate.dist_spawn_request(
                caller_pid,
                group_leader,
                node_atom,
                mod_atom,
                fun_atom,
                arg_list_word,
                opts_list_word,
                is_spawn_opt,
                seq_trace,
                heap,
                atoms,
            );
        }
        let _ = (
            caller_pid,
            group_leader,
            node_atom,
            mod_atom,
            fun_atom,
            arg_list_word,
            opts_list_word,
            is_spawn_opt,
            seq_trace,
            heap,
            atoms,
        );
        Err(ATOM_BADARG)
    }

    /// Upfront non-blocking admission reservation for a same-pid reentrant
    /// `#[bif(typed)]`, invoked strictly before one-shot argument decoding.
    #[cfg(feature = "beam")]
    fn reserve_reentrant_bif(
        &self,
        caller_pid: RawWord,
        schedule: dreamvm_core_bif::ReentrantBifSchedule,
    ) -> Result<ReentrantReservationGuard, ReentrantBifReserveErr> {
        Err(ReentrantBifReserveErr::Unsupported)
    }

    /// Commits a decoded reentrant `#[bif(typed)]` invocation together with its
    /// upfront `reservation` into a ready execution-home payload.
    #[cfg(feature = "beam")]
    fn commit_reentrant_bif(
        &self,
        caller_pid: RawWord,
        activation_id: u64,
        schedule: dreamvm_core_bif::ReentrantBifSchedule,
        reservation: ReentrantReservationGuard,
        prepared: dreamvm_core_bif::PreparedReentrantBox,
        mfa: (u32, u32, u8),
    ) -> Result<crate::homes::NativeEntryPayload, ReentrantBifReserveErr> {
        Err(ReentrantBifReserveErr::Unsupported)
    }
}

/// Process-table capacity selected by `erl +P`.
///
/// OTP validates the request in `erl_init.c` (`+P` accepts
/// `ERTS_MIN_PROCESSES..=ERTS_MAX_PROCESSES`), rounds it up to a power of two in
/// `erts_ptab_init_table`, and reports it through `erts_ptab_max`, which hides the one
/// reserved entry of a maximum-size table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessLimit {
    table_size: u32,
}

impl ProcessLimit {
    /// `ERTS_MIN_PROCESSES`: `ERTS_NO_OF_PIX_LOCKS` (`1 << 10`).
    pub const MIN_REQUEST: u64 = 1 << 10;
    /// `ERTS_MAX_PROCESSES`: `ERTS_PTAB_MAX_SIZE - 1`.
    pub const MAX_REQUEST: u64 = (1 << 27) - 1;
    const MAX_TABLE_SIZE: u32 = 1 << 27;
    /// `ERTS_DEFAULT_MAX_PROCESSES` (`1 << 20`).
    pub const DEFAULT: Self = Self {
        table_size: 1 << 20,
    };

    /// Returns the limit for a `+P` request, or `None` when `erl` would reject it with
    /// `bad number of processes`.
    #[must_use]
    pub const fn from_request(requested: u64) -> Option<Self> {
        if requested < Self::MIN_REQUEST || requested > Self::MAX_REQUEST {
            return None;
        }
        let rounded = requested.next_power_of_two();
        let table_size = if rounded > Self::MAX_TABLE_SIZE as u64 {
            Self::MAX_TABLE_SIZE
        } else {
            rounded as u32
        };
        Some(Self { table_size })
    }

    /// The number of processes that may exist at once.
    #[must_use]
    pub const fn table_size(self) -> u32 {
        self.table_size
    }

    /// `erlang:system_info(process_limit)`.
    #[must_use]
    pub const fn reported(self) -> u32 {
        if self.table_size == Self::MAX_TABLE_SIZE {
            self.table_size - 1
        } else {
            self.table_size
        }
    }
}

impl Default for ProcessLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// `erlang:system_info(multi_scheduling)`: whether a process blocks multi-scheduling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MultiScheduling {
    Enabled,
    /// `system_flag(multi_scheduling, block)` holds.
    Blocked,
    /// Only `system_flag(multi_scheduling, block_normal)` holds.
    BlockedNormal,
}

/// The processes blocking multi-scheduling, once per `block` call
/// (`erts_block_multi_scheduling`, `erl_process.c`).
#[derive(Default)]
struct MultiSchedulingBlockers {
    all: Vec<RawWord>,
    normal: Vec<RawWord>,
}

impl MultiSchedulingBlockers {
    fn state(&self) -> MultiScheduling {
        if !self.all.is_empty() {
            MultiScheduling::Blocked
        } else if !self.normal.is_empty() {
            MultiScheduling::BlockedNormal
        } else {
            MultiScheduling::Enabled
        }
    }

    fn list(&mut self, normal: bool) -> &mut Vec<RawWord> {
        if normal {
            &mut self.normal
        } else {
            &mut self.all
        }
    }
}

/// OTP's default `+zdbbl` (`ERTS_DE_BUSY_LIMIT`, 1024 KB).
pub const DEFAULT_DIST_BUF_BUSY_LIMIT: usize = 1024 * 1024;

/// Number of lock-striped BIF timer shards (`erlang:start_timer` / `send_after` / `cancel_timer`).
const BIF_TIMER_SHARDS: usize = 16;

#[derive(Default)]
struct BifTimerShardInner {
    entries: HashMap<u64, ScheduledBifTimer>,
    /// Min-heap of `(deadline_ms, ref_id)`; cancelled entries are skipped lazily.
    heap: BinaryHeap<Reverse<(u64, u64)>>,
}

impl BifTimerShardInner {
    fn compact_if_needed(&mut self) {
        if self.entries.is_empty() {
            self.heap.clear();
        } else if self.heap.len() > self.entries.len().saturating_mul(4).max(64) {
            self.heap = self
                .entries
                .iter()
                .map(|(&ref_id, t)| Reverse((t.deadline_ms, ref_id)))
                .collect();
        }
    }

    fn peek_live_deadline(&mut self) -> u64 {
        while let Some(&Reverse((deadline_ms, ref_id))) = self.heap.peek() {
            if let Some(entry) = self.entries.get(&ref_id)
                && entry.deadline_ms == deadline_ms
            {
                return deadline_ms;
            }
            self.heap.pop();
        }
        u64::MAX
    }
}

struct BifTimerShard {
    next_deadline_ms: AtomicU64,
    inner: Mutex<BifTimerShardInner>,
}

impl BifTimerShard {
    fn new() -> Self {
        Self {
            next_deadline_ms: AtomicU64::new(u64::MAX),
            inner: Mutex::new(BifTimerShardInner::default()),
        }
    }
}

/// Shared multi-scheduler generational `PidSlot` directory.
pub struct PidSlotDirectory {
    pub shards: Vec<SchedulerShardDir>,
    /// `true` when each scheduler shard runs on its own OS worker thread (`MultiSchedulerPool`),
    /// so cross-shard wakeups notify only the owning shard's doorbell (never `shards[0]`).
    per_shard_threads: AtomicBool,
    /// Online dirty CPU count in the high 16 bits, online normal count in the low 16.
    scheduler_counts: AtomicU32,
    dirty_cpu_schedulers_total: AtomicUsize,
    dirty_io_schedulers: AtomicUsize,
    async_threads: AtomicUsize,
    port_limit: AtomicUsize,
    ets_limit: AtomicUsize,
    multi_scheduling: Mutex<MultiSchedulingBlockers>,
    /// Entries in `multi_scheduling`, so a process exit skips the lock.
    multi_scheduling_blocks: AtomicUsize,
    /// Native jobs running off the scheduler for this VM's processes. While
    /// one runs, an idle scheduler polls a little longer before it sleeps, so
    /// the waiting process resumes without a thread wakeup.
    pub native_jobs_running: Arc<AtomicUsize>,
    rr_cursor: AtomicUsize,
    /// Reserved local process ids, including native Rust processes.
    pub live_actors: AtomicUsize,
    process_limit: AtomicU32,
    /// Active scheduler context-reduction budget (`CONTEXT_REDS = 4_000` by default; `u32::MAX` when cooperative).
    pub context_reductions: AtomicU32,
    /// `+zdbbl` in bytes: the queued output at which a distribution connection is busy.
    dist_buf_busy_limit: AtomicUsize,
    /// Registered type atoms of native children started from BEAM, keyed by the full
    /// pid word so a reused slot never inherits a name. Only native spawns touch it.
    native_type_names: Mutex<HashMap<u64, u32>>,
    pub atom_kill: u32,
    pub atom_killed: u32,
    pub atom_noproc: u32,
    /// The atom `socket`, or 0 in a VM without sockets.
    atom_socket: AtomicU32,
    local_node_atom: AtomicU32,
    reg_names: Mutex<(HashMap<u32, RawWord>, HashMap<u64, u32>)>,
    system_seq_tracer: RwLock<Option<RawWord>>,
    /// System monitor, system profile, and trace-session settings.
    pub trace_registry: Mutex<crate::trace_registry::TraceRegistry>,
    /// Mirror of the registry's monitor flags for emit sites.
    pub monitor_flags: crate::trace_registry::MonitorFlags,
    /// `system_flag(trace_control_word, N)` (`erts_set_trace_control_word`).
    pub trace_control_word: AtomicU32,
    /// Some process has held a `seq_trace` token, so system messages mark that
    /// they leave the receiver's token as it is ([`Self::seq_tokens_used`]).
    seq_tokens_used: AtomicBool,
    /// The `erts_trace_cleaner` system process's pid word, or 0 before boot
    /// starts it (`erts_trace_cleaner`, erl_bif_trace.c).
    pub trace_cleaner: AtomicU64,
    /// Whether `system_profile/2` reports the port signals a process runs in
    /// line (`runnable_ports`, or `exclusive` with `runnable_procs`), so a port
    /// call site reads the registry's settings only then.
    pub profiles_port_calls: AtomicBool,
    seq_reset_epoch: AtomicU64,
    virtual_clock_ms: AtomicU64,
    use_real_time: AtomicBool,
    real_time_origin: OnceLock<Instant>,
    /// Global earliest BIF timer deadline (`u64::MAX` when no BIF timers are armed).
    next_bif_timer_deadline_ms: AtomicU64,
    bif_min_lock: Mutex<()>,
    /// Armed BIF timers by reference. Those addressed by pid are also linked
    /// from the destination's [`PidSlot`].
    bif_timer_shards: [BifTimerShard; BIF_TIMER_SHARDS],
    has_subsystems: AtomicBool,
    subsystems_epoch: AtomicU64,
    subsystems: RwLock<Option<Arc<dyn CoreSubsystemHooks>>>,
    /// VM-wide `erlang:statistics/1` state.
    pub statistics: VmStatistics,
    /// Per-scheduler `2 MiB` (`65,536 × 32 B`) single-writer `FlightRing`s.
    pub shard_flight_rings: Vec<Arc<crate::FlightRing>>,
    /// Bounded registry of crash-frozen [`crate::IncidentRecord`]s (`dreamvm:incident_info/1`).
    pub incidents: crate::IncidentRegistry,
    /// Single relaxed `AtomicBool` fast-path gate (`false` in healthy steady state) guarding
    /// post-crash `SHADOW_STACK` auto-arming on `spawn` / `register`.
    pub any_recent_crash: AtomicBool,
    /// Bounded set of recently crashed worker keys (`(registered_name | initial_mfa)`).
    recently_crashed: crate::observability::RecentlyCrashedSet,
    /// Active scoped debugger freezes (`process | tree | node`) and auto-thaw leases.
    pub debug_freezes: crate::DebugFreezeTable,
    /// Bounded registry of armed 64-bit `CausalToken` contexts and ingress MFA rules.
    pub causal_contexts: crate::CausalContextRegistry,
    /// Undelivered `copy_literals` collector notifications retained when signal routing
    /// refused delivery (for example, under a full collector mailbox).
    pending_literal_collector_notices: AtomicUsize,
    /// Reads the system heap settings, which the code server holds.
    spawn_heap_resolver: OnceLock<SpawnHeapResolver>,
}

impl PidSlotDirectory {
    /// Installs the VM's heap settings for [`Self::resolve_spawn_heap`].
    pub fn set_spawn_heap_resolver(&self, resolver: SpawnHeapResolver) {
        let _ = self.spawn_heap_resolver.set(resolver);
    }

    /// The heap of a process another node asked for, or `None` when its options are
    /// bad. A directory without a BEAM runtime has only the built-in defaults.
    #[must_use]
    pub fn resolve_spawn_heap(&self, request: SpawnHeapRequest) -> Option<SpawnHeap> {
        match self.spawn_heap_resolver.get() {
            Some(resolve) => resolve(request),
            None => Some(SpawnHeap {
                young_cap: 233,
                min_heap_size: 0,
                max_heap: MaxHeapSize::DEFAULT,
            }),
        }
    }

    pub fn new(
        num_schedulers: usize,
        atom_kill: u32,
        atom_killed: u32,
        atom_noproc: u32,
    ) -> Arc<Self> {
        let count = num_schedulers.clamp(1, 1024);
        let shards = (0..count)
            .map(|i| SchedulerShardDir::new(i as u16, 8))
            .collect();
        let shard_flight_rings = (0..count)
            .map(|_| {
                Arc::new(crate::FlightRing::with_capacity_pow2(
                    crate::DEFAULT_SCHED_FLIGHT_RING_SLOTS,
                ))
            })
            .collect();
        Arc::new(Self {
            shards,
            per_shard_threads: AtomicBool::new(false),
            scheduler_counts: AtomicU32::new(Self::pack_scheduler_counts(count, count)),
            dirty_cpu_schedulers_total: AtomicUsize::new(count),
            dirty_io_schedulers: AtomicUsize::new(10),
            async_threads: AtomicUsize::new(1),
            port_limit: AtomicUsize::new(0),
            ets_limit: AtomicUsize::new(65_536),
            multi_scheduling: Mutex::new(MultiSchedulingBlockers::default()),
            multi_scheduling_blocks: AtomicUsize::new(0),
            native_jobs_running: Arc::new(AtomicUsize::new(0)),
            rr_cursor: AtomicUsize::new(0),
            live_actors: AtomicUsize::new(0),
            process_limit: AtomicU32::new(ProcessLimit::DEFAULT.table_size()),
            context_reductions: AtomicU32::new(crate::CONTEXT_REDS),
            dist_buf_busy_limit: AtomicUsize::new(DEFAULT_DIST_BUF_BUSY_LIMIT),
            native_type_names: Mutex::new(HashMap::new()),
            atom_kill,
            atom_killed,
            atom_noproc,
            atom_socket: AtomicU32::new(0),
            local_node_atom: AtomicU32::new(0),
            reg_names: Mutex::new((HashMap::new(), HashMap::new())),
            system_seq_tracer: RwLock::new(None),
            trace_registry: Mutex::new(crate::trace_registry::TraceRegistry::default()),
            monitor_flags: crate::trace_registry::MonitorFlags::default(),
            trace_control_word: AtomicU32::new(0),
            seq_tokens_used: AtomicBool::new(false),
            trace_cleaner: AtomicU64::new(0),
            profiles_port_calls: AtomicBool::new(false),
            seq_reset_epoch: AtomicU64::new(1),
            virtual_clock_ms: AtomicU64::new(0),
            use_real_time: AtomicBool::new(false),
            real_time_origin: OnceLock::new(),
            next_bif_timer_deadline_ms: AtomicU64::new(u64::MAX),
            bif_min_lock: Mutex::new(()),
            bif_timer_shards: core::array::from_fn(|_| BifTimerShard::new()),
            has_subsystems: AtomicBool::new(false),
            subsystems_epoch: AtomicU64::new(0),
            subsystems: RwLock::new(None),
            statistics: VmStatistics::new(),
            shard_flight_rings,
            incidents: crate::IncidentRegistry::new(),
            any_recent_crash: AtomicBool::new(false),
            recently_crashed: crate::observability::RecentlyCrashedSet::new(),
            debug_freezes: crate::DebugFreezeTable::new(),
            causal_contexts: crate::CausalContextRegistry::new(),
            pending_literal_collector_notices: AtomicUsize::new(0),
            spawn_heap_resolver: OnceLock::new(),
        })
    }

    /// Records the atom `socket`, which a socket's `'DOWN'` message names.
    pub fn set_atom_socket(&self, atom: u32) {
        self.atom_socket.store(atom, Ordering::Release);
    }

    /// Takes any previously undelivered `copy_literals` collector notices.
    #[inline]
    pub fn take_pending_literal_collector_notices(&self) -> usize {
        if self
            .pending_literal_collector_notices
            .load(Ordering::Acquire)
            == 0
        {
            return 0;
        }
        self.pending_literal_collector_notices
            .swap(0, Ordering::AcqRel)
    }

    /// Restores `count` undelivered `copy_literals` collector notices so a later
    /// scheduler pass retries them without losing literal-area collection debt.
    #[inline]
    pub fn restore_pending_literal_collector_notices(&self, count: usize) {
        if count > 0 {
            self.pending_literal_collector_notices
                .fetch_add(count, Ordering::AcqRel);
        }
    }

    /// Current count of retained undelivered `copy_literals` collector notices.
    #[inline]
    #[must_use]
    pub fn pending_literal_collector_notices(&self) -> usize {
        self.pending_literal_collector_notices
            .load(Ordering::Acquire)
    }

    /// Records an abnormal worker crash key for automatic post-crash `SHADOW_STACK` arming
    /// on the next respawn.
    pub fn record_abnormal_crash(&self, key: crate::RecentCrashKey, now_ns: u64) -> u32 {
        self.recently_crashed
            .record_crash(key, now_ns, &self.any_recent_crash)
    }

    /// Single-instruction relaxed load fast path (`false` in healthy steady state); only
    /// consults the crash history when `any_recent_crash` is `true`.
    #[inline(always)]
    #[must_use]
    pub fn should_auto_arm_shadow(&self, key: crate::RecentCrashKey, now_ns: u64) -> bool {
        if !self.any_recent_crash.load(Ordering::Relaxed) {
            return false;
        }
        self.recently_crashed
            .matches(key, now_ns, &self.any_recent_crash)
    }

    /// Merges coherent events across all per-scheduler `FlightRing`s ordered by `(ts/seq)`.
    #[must_use]
    pub fn snapshot_all_flight_rings(&self, max_per_shard: usize) -> Vec<crate::FlightEvent> {
        let mut merged = Vec::new();
        for ring in &self.shard_flight_rings {
            merged.extend(ring.snapshot_tail(max_per_shard));
        }
        merged.sort_by_key(|ev| (ev.seq, ev.sched_id));
        merged
    }

    /// Resolves the registered native type atom for `pid`, if any.
    #[must_use]
    pub fn native_type_name_of(&self, pid: RawWord) -> Option<u32> {
        self.native_type_name(pid)
    }

    /// Computes the transitive child subtree rooted at `root` (`root` plus any live process
    /// whose `parent_pid` chain leads to `root`).
    #[must_use]
    pub fn collect_process_subtree(&self, root: RawWord) -> Vec<RawWord> {
        if !self.is_alive(root) {
            return Vec::new();
        }
        let mut live_with_parent: Vec<(RawWord, u64)> = Vec::new();
        for shard in &self.shards {
            let guard = shard.slots.read().unwrap_or_else(|e| e.into_inner());
            for (slot_idx, ps) in guard.iter().enumerate() {
                if let Some(generation) = ps.live_generation() {
                    let pid = RawWord::local_pid(shard.sched_id, generation, slot_idx as u32);
                    let parent = ps.parent_pid.load(Ordering::Acquire);
                    live_with_parent.push((pid, parent));
                }
            }
        }
        let mut subtree = vec![root];
        let mut cursor = 0;
        while cursor < subtree.len() {
            let cur = subtree[cursor].0;
            cursor += 1;
            for &(cand, parent) in &live_with_parent {
                if parent == cur && !subtree.contains(&cand) {
                    subtree.push(cand);
                }
            }
        }
        subtree
    }

    /// Marks whether every scheduler shard runs on its own dedicated OS thread
    /// (`MultiSchedulerPool`), avoiding spurious Shard-0 wakeups on remote sends.
    pub fn set_per_shard_threads(&self, enabled: bool) {
        self.per_shard_threads.store(enabled, Ordering::Release);
    }

    /// `system_flag(scheduler_wall_time, Enabled)` called by `pid`: returns the
    /// previous global boolean state. Each process maintains its own enable
    /// refcount so one process disabling it cannot turn off sampling while
    /// another process still holds it, and exiting releases all of `pid`'s
    /// holds via [`Self::release_scheduler_wall_time`]. Turning sampling on
    /// from off restarts every scheduler's measurement.
    pub fn set_scheduler_wall_time(&self, pid: RawWord, enabled: bool) -> bool {
        let mut wt = self
            .statistics
            .wall_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = !wt.holders.is_empty();
        if enabled {
            let entry = wt.holders.entry(pid).or_insert(0);
            *entry = entry.saturating_add(1);
            if !previous {
                wt.since = Instant::now();
                for shard in &self.shards {
                    shard.stats.reset_busy();
                }
                self.set_sampling(SAMPLE_WALL_TIME, true);
            }
        } else if let Some(count) = wt.holders.get_mut(&pid) {
            if *count <= 1 {
                wt.holders.remove(&pid);
            } else {
                *count -= 1;
            }
            if wt.holders.is_empty() {
                self.set_sampling(SAMPLE_WALL_TIME, false);
            }
        }
        previous
    }

    /// Releases every `scheduler_wall_time` hold owned by an exiting `pid`,
    /// disabling global sampling when no holders remain.
    pub fn release_scheduler_wall_time(&self, pid: RawWord) {
        if !self.statistics.scheduler_wall_time_enabled() {
            return;
        }
        let mut wt = self
            .statistics
            .wall_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if wt.holders.remove(&pid).is_some() && wt.holders.is_empty() {
            self.set_sampling(SAMPLE_WALL_TIME, false);
        }
    }

    fn set_sampling(&self, bit: u8, enabled: bool) -> bool {
        let previous = if enabled {
            self.statistics.sampling.fetch_or(bit, Ordering::AcqRel)
        } else {
            self.statistics.sampling.fetch_and(!bit, Ordering::AcqRel)
        };
        previous & bit != 0
    }

    /// `system_flag(microstate_accounting, Enabled)`: returns the previous
    /// value. Accounting accumulates across enabled periods until reset.
    pub fn set_microstate_accounting(&self, enabled: bool) -> bool {
        let previous = self.set_sampling(SAMPLE_MSACC, enabled);
        if enabled && !previous {
            // OTP switches the requesting thread at once, so the caller's
            // current turn counts from here, and wakes parked sibling schedulers
            // so their idle sleep interval begins accounting immediately.
            msacc_turn::begin();
            for shard in &self.shards {
                shard.doorbell.notify();
            }
        }
        previous
    }

    /// `system_flag(microstate_accounting, reset)`: zeroes every counter and
    /// returns whether accounting is on. Intervals that finish concurrently
    /// are counted if their increment follows the corresponding counter reset.
    pub fn reset_microstate_accounting(&self) -> bool {
        for shard in &self.shards {
            shard.stats.reset_msacc();
        }
        self.statistics.msacc_enabled()
    }

    /// Installs or replaces the VM-wide [`CoreSubsystemHooks`] implementation.
    pub fn set_subsystems(&self, hooks: Option<Arc<dyn CoreSubsystemHooks>>) {
        let present = hooks.is_some();
        let old = {
            let mut active = self.subsystems.write().unwrap_or_else(|e| e.into_inner());
            let old = core::mem::replace(&mut *active, hooks);
            self.has_subsystems.store(present, Ordering::Release);
            self.subsystems_epoch.fetch_add(1, Ordering::AcqRel);
            old
        };
        self.notify_subsystem_change();
        drop(old);
    }

    /// Bumps the subsystem epoch and wakes scheduler worker threads so they refresh thread-local bindings.
    pub fn bump_subsystems_epoch(&self) {
        self.subsystems_epoch.fetch_add(1, Ordering::AcqRel);
        self.notify_subsystem_change();
    }

    fn notify_subsystem_change(&self) {
        for shard in &self.shards {
            shard.doorbell.notify();
        }
    }

    #[inline(always)]
    pub fn subsystems_epoch(&self) -> u64 {
        self.subsystems_epoch.load(Ordering::Acquire)
    }

    /// Returns the active [`CoreSubsystemHooks`] if installed (`O(1)` atomic fast path when `None`).
    #[inline]
    pub fn subsystems(&self) -> Option<Arc<dyn CoreSubsystemHooks>> {
        if !self.has_subsystems.load(Ordering::Acquire) {
            return None;
        }
        self.subsystems
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Switches `current_clock_ms()` from deterministic virtual time to monotonic wall-clock time
    /// anchored on `dreamvm_core_heap::clock::core_monotonic_epoch()` (matching `erlang:monotonic_time`).
    pub fn enable_real_time_clock(&self) {
        let _ = self
            .real_time_origin
            .set(dreamvm_core_heap::clock::core_monotonic_epoch());
        self.use_real_time.store(true, Ordering::Release);
    }

    #[inline(always)]
    pub fn is_real_time_clock(&self) -> bool {
        self.use_real_time.load(Ordering::Acquire)
    }

    #[inline]
    pub fn current_clock_ms(&self) -> u64 {
        if self.use_real_time.load(Ordering::Acquire)
            && let Some(origin) = self.real_time_origin.get()
        {
            let offset = Duration::from_nanos(dreamvm_core_heap::clock::monotonic_base_offset_ns());
            return u64::try_from(origin.elapsed().saturating_add(offset).as_millis())
                .unwrap_or(u64::MAX);
        }
        self.virtual_clock_ms.load(Ordering::Acquire)
    }

    /// Seeds `virtual_clock_ms` to at least `now_ms` (e.g., when restoring a boot snapshot).
    #[inline]
    pub fn seed_virtual_clock_ms(&self, now_ms: u64) {
        self.virtual_clock_ms.fetch_max(now_ms, Ordering::AcqRel);
    }

    /// The precise time on `current_clock_ms`'s clock, for timeout rounding.
    fn clock_now(&self) -> Duration {
        if self.use_real_time.load(Ordering::Acquire)
            && let Some(origin) = self.real_time_origin.get()
        {
            let offset = Duration::from_nanos(dreamvm_core_heap::clock::monotonic_base_offset_ns());
            return origin.elapsed().saturating_add(offset);
        }
        Duration::from_millis(self.virtual_clock_ms.load(Ordering::Acquire))
    }

    /// The instant the real clock counts from, once real time is enabled.
    #[inline]
    pub fn real_time_origin(&self) -> Option<Instant> {
        self.real_time_origin.get().copied()
    }

    #[inline(always)]
    fn bif_timer_shard(&self, ref_id: u64) -> &BifTimerShard {
        &self.bif_timer_shards[(ref_id as usize) & (BIF_TIMER_SHARDS - 1)]
    }

    /// Earliest armed BIF timer deadline in milliseconds, or `u64::MAX` when idle
    /// (single relaxed/acquire atomic load; zero locks, zero syscalls).
    #[inline(always)]
    pub fn next_bif_timer_deadline_ms(&self) -> u64 {
        self.next_bif_timer_deadline_ms.load(Ordering::Acquire)
    }

    fn recompute_global_bif_min(&self) -> (u64, u64) {
        let _guard = self
            .bif_min_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut min = u64::MAX;
        for shard in &self.bif_timer_shards {
            let d = shard.next_deadline_ms.load(Ordering::Acquire);
            if d < min {
                min = d;
            }
        }
        let prev = self.next_bif_timer_deadline_ms.swap(min, Ordering::AcqRel);
        (prev, min)
    }

    /// Arms a BIF timer. One addressed to a local pid is linked to that process:
    /// it is never armed when the process is dead, starts paused while it is
    /// suspended, and is cancelled when it exits. One addressed to a name stays
    /// armed until it fires and resolves the name then.
    pub fn schedule_bif_timer(
        &self,
        ref_id: u64,
        delay_ms: u64,
        abs: bool,
        dest: RawWord,
        payload: DetachedTerm,
    ) {
        let now = self.clock_now();
        let deadline_ms = if abs {
            delay_ms
        } else {
            crate::timeout::pos(now, delay_ms)
        };
        let timer = ScheduledBifTimer {
            dest,
            deadline_ms,
            payload,
        };
        if dest.as_pid().is_none() {
            self.insert_bif_timer(ref_id, timer);
            return;
        }
        self.with_live_bif_timers(dest, |timers| {
            if let Some(paused) = timers.paused.as_mut() {
                paused.push((crate::timeout::left(now, deadline_ms), timer.payload));
            } else {
                timers.armed.insert(ref_id);
                self.insert_bif_timer(ref_id, timer);
            }
        });
    }

    /// Runs `f` on the BIF timers of `pid`'s process under their lock, unless
    /// the process is dead. Exit cancels them under the same lock before it
    /// ends liveness, so nothing links to a process once its exit took them.
    fn with_live_bif_timers<R>(
        &self,
        pid: RawWord,
        f: impl FnOnce(&mut SlotBifTimers) -> R,
    ) -> Option<R> {
        let (sched, generation, slot_idx) = pid.as_pid()?;
        let slot = self.shards.get(sched as usize)?.slot_arc(slot_idx)?;
        let mut timers = slot
            .bif_timers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.matches_live(generation).then(|| f(&mut timers))
    }

    fn insert_bif_timer(&self, ref_id: u64, timer: ScheduledBifTimer) {
        let dest = timer.dest;
        let deadline_ms = timer.deadline_ms;
        let shard = self.bif_timer_shard(ref_id);
        let (prev_shard_min, live_min) = {
            let mut guard = shard.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev_shard_min = shard.next_deadline_ms.load(Ordering::Relaxed);
            guard.entries.insert(ref_id, timer);
            guard.heap.push(Reverse((deadline_ms, ref_id)));
            let live_min = guard.peek_live_deadline();
            shard.next_deadline_ms.store(live_min, Ordering::Release);
            (prev_shard_min, live_min)
        };
        if live_min != prev_shard_min {
            let (prev_global, new_global) = self.recompute_global_bif_min();
            if live_min < prev_shard_min
                && (deadline_ms < prev_global || deadline_ms <= new_global)
                && self.use_real_time.load(Ordering::Acquire)
            {
                let wake_idx = if self.per_shard_threads.load(Ordering::Relaxed) {
                    dest.as_pid()
                        .map(|(sched, _, _)| sched as usize)
                        .filter(|&idx| {
                            idx < self.shards.len() && self.shards[idx].is_worker_started()
                        })
                        .unwrap_or(0)
                } else {
                    0
                };
                if let Some(target_shard) = self.shards.get(wake_idx) {
                    target_shard.doorbell.notify();
                }
            }
        }
    }

    /// Takes timer `ref_id` out of its stripe and republishes the stripe's
    /// deadline. The caller recomputes the global minimum.
    fn remove_bif_timer(&self, ref_id: u64) -> Option<ScheduledBifTimer> {
        let shard = self.bif_timer_shard(ref_id);
        let mut guard = shard.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entries.remove(&ref_id)?;
        guard.compact_if_needed();
        let live_min = guard.peek_live_deadline();
        shard.next_deadline_ms.store(live_min, Ordering::SeqCst);
        Some(entry)
    }

    /// Forgets the link of a timer that fired or was cancelled. A destination
    /// that already exited took its links with it.
    fn unlink_bif_timer(&self, dest: RawWord, ref_id: u64) {
        self.with_live_bif_timers(dest, |timers| timers.armed.remove(&ref_id));
    }

    /// Pauses every BIF timer addressed to `pid`. A second pause preserves
    /// the already parked timers and their remaining time.
    pub fn pause_bif_timers(&self, pid: RawWord) {
        let removed_any = self.with_live_bif_timers(pid, |timers| {
            if timers.paused.is_some() {
                return false;
            }
            let now = self.clock_now();
            // By reference, so the resume order does not depend on hashing.
            let mut refs: Vec<u64> = timers.armed.drain().collect();
            refs.sort_unstable();
            let paused: Vec<_> = refs
                .into_iter()
                .filter_map(|ref_id| self.remove_bif_timer(ref_id))
                .map(|t| (crate::timeout::left(now, t.deadline_ms), t.payload))
                .collect();
            let removed_any = !paused.is_empty();
            timers.paused = Some(paused);
            removed_any
        });
        if removed_any == Some(true) {
            self.recompute_global_bif_min();
        }
    }

    /// Re-arms the BIF timers paused for `pid` with their remaining time under
    /// fresh table keys. A `start_timer` payload still carries the reference the
    /// caller was given, but [`Self::read_bif_timer`] and [`Self::cancel_bif_timer`]
    /// look timers up by table key, so they no longer find a resumed timer by its
    /// original reference, as in OTP (`erts_resume_paused_bif_timers`).
    pub fn resume_bif_timers(&self, pid: RawWord) {
        self.with_live_bif_timers(pid, |timers| {
            let now = self.clock_now();
            for (left_ms, payload) in timers.paused.take().into_iter().flatten() {
                let ref_id = alloc_kernel_ref_id();
                timers.armed.insert(ref_id);
                self.insert_bif_timer(
                    ref_id,
                    ScheduledBifTimer {
                        dest: pid,
                        deadline_ms: crate::timeout::pos(now, left_ms),
                        payload,
                    },
                );
            }
        });
    }

    pub fn cancel_bif_timer(&self, ref_id: u64) -> Option<u64> {
        let now = self.clock_now();
        let prev_shard_min = self
            .bif_timer_shard(ref_id)
            .next_deadline_ms
            .load(Ordering::Relaxed);
        let entry = self.remove_bif_timer(ref_id)?;
        if entry.deadline_ms <= prev_shard_min
            && entry.deadline_ms <= self.next_bif_timer_deadline_ms.load(Ordering::Acquire)
        {
            self.recompute_global_bif_min();
        }
        if entry.dest.as_pid().is_some() {
            self.unlink_bif_timer(entry.dest, ref_id);
        }
        Some(crate::timeout::left(now, entry.deadline_ms))
    }

    pub fn read_bif_timer(&self, ref_id: u64) -> Option<u64> {
        let now = self.clock_now();
        let shard = self.bif_timer_shard(ref_id);
        let guard = shard.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entries.get(&ref_id)?;
        Some(crate::timeout::left(now, entry.deadline_ms))
    }

    #[inline]
    pub fn earliest_bif_timer_deadline(&self) -> Option<u64> {
        let d = self.next_bif_timer_deadline_ms.load(Ordering::Acquire);
        (d != u64::MAX).then_some(d)
    }

    /// Drops armed BIF timers (`erlang:send_after` / `start_timer`): those
    /// addressed by pid to `pid_filter`, or every one. Timers parked by
    /// [`Self::pause_bif_timers`] are not armed and are left in place; process
    /// exit discards them separately.
    pub fn clear_bif_timers(&self, pid_filter: Option<RawWord>) -> usize {
        let dropped = if let Some(pid) = pid_filter {
            self.with_live_bif_timers(pid, |timers| {
                timers
                    .armed
                    .drain()
                    .filter(|&ref_id| self.remove_bif_timer(ref_id).is_some())
                    .count()
            })
            .unwrap_or(0)
        } else {
            let mut cleared = Vec::new();
            for shard in &self.bif_timer_shards {
                let mut guard = shard.inner.lock().unwrap_or_else(|e| e.into_inner());
                cleared.extend(guard.entries.drain().map(|(ref_id, t)| (t.dest, ref_id)));
                guard.heap.clear();
                shard.next_deadline_ms.store(u64::MAX, Ordering::SeqCst);
            }
            for &(dest, ref_id) in &cleared {
                if dest.as_pid().is_some() {
                    self.unlink_bif_timer(dest, ref_id);
                }
            }
            cleared.len()
        };
        self.recompute_global_bif_min();
        dropped
    }

    /// Earliest active timer deadline across per-shard `LocalTimerWheel`s and BIF timers.
    #[inline]
    pub fn earliest_timer_deadline(&self) -> Option<u64> {
        let wheel_min = self
            .shards
            .iter()
            .filter_map(SchedulerShardDir::timer_wheel_deadline_hint)
            .min();
        match (wheel_min, self.earliest_bif_timer_deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Expires due entries and attempts delivery. Returns the number of entries
    /// removed across the timer stripes, including those with no live destination.
    pub fn advance_bif_timers_to(&self, target_ms: u64) -> usize {
        if !self.use_real_time.load(Ordering::Relaxed) {
            self.virtual_clock_ms.fetch_max(target_ms, Ordering::AcqRel);
        }
        if target_ms < self.next_bif_timer_deadline_ms.load(Ordering::Acquire) {
            return 0;
        }
        let mut expired: Vec<(u64, ScheduledBifTimer)> = Vec::new();
        for shard in &self.bif_timer_shards {
            if shard.next_deadline_ms.load(Ordering::Acquire) > target_ms {
                continue;
            }
            let mut guard = shard.inner.lock().unwrap_or_else(|e| e.into_inner());
            while let Some(&Reverse((deadline_ms, ref_id))) = guard.heap.peek() {
                if deadline_ms > target_ms {
                    break;
                }
                guard.heap.pop();
                if let Some(entry) = guard.entries.get(&ref_id)
                    && entry.deadline_ms == deadline_ms
                    && let Some(t) = guard.entries.remove(&ref_id)
                {
                    expired.push((ref_id, t));
                }
            }
            let live_min = guard.peek_live_deadline();
            shard.next_deadline_ms.store(live_min, Ordering::SeqCst);
        }
        self.recompute_global_bif_min();
        let count = expired.len();
        for (ref_id, t) in expired {
            let resolved_pid = if t.dest.as_pid().is_some() {
                self.unlink_bif_timer(t.dest, ref_id);
                Some(t.dest)
            } else if let Some(name_atom) = t.dest.as_atom() {
                self.whereis_name(name_atom)
            } else {
                None
            };
            if let Some(pid) = resolved_pid {
                let _ = self.send_signal(
                    pid,
                    SignalEnvelope::Message {
                        from: RawWord::nil(),
                        payload: t.payload,
                    },
                );
            }
        }
        count
    }

    #[inline(always)]
    pub fn local_node_atom(&self) -> u32 {
        self.local_node_atom.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_local_node_atom(&self, node_atom: u32) {
        self.local_node_atom.store(node_atom, Ordering::Release);
    }

    #[inline(always)]
    pub fn num_schedulers(&self) -> usize {
        self.shards.len()
    }

    #[inline(always)]
    pub fn online_schedulers(&self) -> usize {
        Self::normal_count(self.scheduler_counts.load(Ordering::Acquire))
    }

    pub fn set_online_schedulers(&self, online: usize) -> usize {
        let online = online.clamp(1, self.shards.len());
        // `erts_set_schedulers_online` scales the dirty CPU schedulers online by
        // the same proportion, in its integer percentages, keeping at least one.
        let previous = self
            .scheduler_counts
            .try_update(Ordering::AcqRel, Ordering::Acquire, |counts| {
                let normal = Self::normal_count(counts);
                let dirty = Self::dirty_count(counts);
                let dirty_cap = self
                    .dirty_cpu_schedulers_total
                    .load(Ordering::Acquire)
                    .min(online)
                    .max(1);
                let scaled = (dirty * (online * 100 / normal) / 100).clamp(1, dirty_cap);
                Some(Self::pack_scheduler_counts(online, scaled))
            })
            .expect("normal scheduler changes always supply a count");
        // Schedulers coming back online resume the processes bound to them.
        for shard in &self.shards {
            shard.doorbell.notify();
        }
        Self::normal_count(previous)
    }

    /// `erlang:system_info(dirty_cpu_schedulers)`.
    #[inline]
    pub fn dirty_cpu_schedulers(&self) -> usize {
        self.dirty_cpu_schedulers_total.load(Ordering::Acquire)
    }

    /// Configure startup `dirty_cpu_schedulers` and `dirty_cpu_schedulers_online`.
    pub fn set_dirty_cpu_schedulers(&self, total: usize, online: usize) {
        let clamped_total = total.clamp(1, self.num_schedulers());
        self.dirty_cpu_schedulers_total
            .store(clamped_total, Ordering::Release);
        let _ = self
            .scheduler_counts
            .try_update(Ordering::AcqRel, Ordering::Acquire, |counts| {
                let normal = Self::normal_count(counts);
                let clamped_online = online.clamp(1, clamped_total.min(normal));
                Some(Self::pack_scheduler_counts(normal, clamped_online))
            });
    }

    /// `erlang:system_info(dirty_io_schedulers)`.
    #[inline]
    pub fn dirty_io_schedulers(&self) -> usize {
        self.dirty_io_schedulers.load(Ordering::Acquire)
    }

    /// Configure `dirty_io_schedulers` (`+SDio`, `DREAMVM_DIRTY_IO_SCHEDULERS`, `[vm] dirty_io_schedulers`).
    pub fn set_dirty_io_schedulers(&self, count: usize) {
        self.dirty_io_schedulers
            .store(count.clamp(1, 1024), Ordering::Release);
    }

    /// `erlang:system_info(thread_pool_size)`.
    #[inline]
    pub fn async_threads(&self) -> usize {
        self.async_threads.load(Ordering::Acquire)
    }

    /// Configure `async_threads` (`+A`, `DREAMVM_ASYNC_THREADS`, `ERL_THREAD_POOL_SIZE`, `[vm] async_threads`).
    pub fn set_async_threads(&self, count: usize) {
        self.async_threads
            .store(count.clamp(1, 1024), Ordering::Release);
    }

    /// Explicitly configured `port_limit`, or `None` when using the OS default.
    #[inline]
    pub fn configured_port_limit(&self) -> Option<usize> {
        match self.port_limit.load(Ordering::Acquire) {
            0 => None,
            n => Some(n),
        }
    }

    /// Configure `port_limit` (`+Q`, `DREAMVM_MAX_PORTS`, `ERL_MAX_PORTS`, `[limits] max_ports`).
    pub fn set_port_limit(&self, limit: usize) {
        self.port_limit.store(
            limit.clamp(1024, crate::io_port_driver::MAX_PORTS),
            Ordering::Release,
        );
    }

    /// `erlang:system_info(ets_limit)`.
    #[inline]
    pub fn ets_limit(&self) -> usize {
        self.ets_limit.load(Ordering::Acquire)
    }

    /// Configure `ets_limit` (`+e`, `DREAMVM_MAX_ETS_TABLES`, `ERL_MAX_ETS_TABLES`, `[limits] max_ets_tables`).
    pub fn set_ets_limit(&self, limit: usize) {
        self.ets_limit.store(limit.max(1), Ordering::Release);
    }

    /// `erlang:system_info(dirty_cpu_schedulers_online)`.
    #[inline]
    pub fn dirty_cpu_schedulers_online(&self) -> usize {
        Self::dirty_count(self.scheduler_counts.load(Ordering::Acquire))
    }

    /// `erlang:system_flag(dirty_cpu_schedulers_online, N)`: `None` unless `N` is
    /// between one and `min(schedulers_online, dirty_cpu_schedulers)`, else the previous count.
    pub fn set_dirty_cpu_schedulers_online(&self, online: usize) -> Option<usize> {
        let dirty_total = self.dirty_cpu_schedulers();
        self.scheduler_counts
            .try_update(Ordering::AcqRel, Ordering::Acquire, |counts| {
                let normal = Self::normal_count(counts);
                let cap = normal.min(dirty_total);
                (1..=cap)
                    .contains(&online)
                    .then(|| Self::pack_scheduler_counts(normal, online))
            })
            .ok()
            .map(Self::dirty_count)
    }

    const fn pack_scheduler_counts(normal: usize, dirty: usize) -> u32 {
        ((dirty as u32) << 16) | normal as u32
    }

    const fn normal_count(counts: u32) -> usize {
        counts as u16 as usize
    }

    const fn dirty_count(counts: u32) -> usize {
        (counts >> 16) as usize
    }

    /// `erlang:system_info(multi_scheduling)`.
    pub fn multi_scheduling(&self) -> MultiScheduling {
        self.multi_scheduling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state()
    }

    /// `erlang:system_flag(multi_scheduling, block | block_normal)` from `pid`.
    ///
    /// The state is recorded and reported as on OTP; the other schedulers keep
    /// running.
    pub fn block_multi_scheduling(&self, pid: RawWord, normal: bool) -> MultiScheduling {
        let mut blockers = self
            .multi_scheduling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        blockers.list(normal).push(pid);
        self.multi_scheduling_blocks.fetch_add(1, Ordering::AcqRel);
        blockers.state()
    }

    /// `erlang:system_flag(multi_scheduling, unblock | unblock_normal)` from
    /// `pid`: drops one of its blocks of that kind.
    pub fn unblock_multi_scheduling(&self, pid: RawWord, normal: bool) -> MultiScheduling {
        let mut blockers = self
            .multi_scheduling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = blockers.list(normal);
        if let Some(at) = list.iter().position(|&p| p == pid) {
            list.remove(at);
            self.multi_scheduling_blocks.fetch_sub(1, Ordering::AcqRel);
        }
        blockers.state()
    }

    /// Drops every multi-scheduling block an exiting `pid` holds.
    pub fn release_multi_scheduling_blocks(&self, pid: RawWord) {
        if self.multi_scheduling_blocks.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut blockers = self
            .multi_scheduling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for normal in [false, true] {
            let list = blockers.list(normal);
            let before = list.len();
            list.retain(|&p| p != pid);
            self.multi_scheduling_blocks
                .fetch_sub(before - list.len(), Ordering::AcqRel);
        }
    }

    /// `erlang:system_info(multi_scheduling_blockers)` or, with `normal`,
    /// `normal_multi_scheduling_blockers`: each blocker once, ordered by its
    /// first outstanding block, newest first (`erts_multi_scheduling_blockers`).
    pub fn multi_scheduling_blockers(&self, normal: bool) -> Vec<RawWord> {
        let mut blockers = self
            .multi_scheduling
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut unique = Vec::new();
        for &pid in blockers.list(normal).iter() {
            if !unique.contains(&pid) {
                unique.push(pid);
            }
        }
        unique.reverse();
        unique
    }

    /// Selects the process-table capacity. Call it before the first spawn; lowering it
    /// below [`Self::process_count`] only blocks further spawns.
    pub fn set_process_limit(&self, limit: ProcessLimit) {
        self.process_limit
            .store(limit.table_size(), Ordering::Relaxed);
    }

    /// Sets `+zdbbl`, in bytes, for distribution connections set up from then on.
    pub fn set_dist_buf_busy_limit(&self, bytes: usize) {
        self.dist_buf_busy_limit.store(bytes, Ordering::Relaxed);
    }

    /// `erlang:system_info(dist_buf_busy_limit)`: the queued output, in bytes, at
    /// which a distribution connection is busy and its senders suspend.
    #[must_use]
    pub fn dist_buf_busy_limit(&self) -> usize {
        self.dist_buf_busy_limit.load(Ordering::Relaxed)
    }

    /// The configured process-table capacity.
    #[must_use]
    pub fn process_limit(&self) -> ProcessLimit {
        ProcessLimit {
            table_size: self.process_limit.load(Ordering::Relaxed),
        }
    }

    /// An estimate of the process table's bytes as `(allocated, used)`,
    /// summed from each shard's independently read counts. Like OTP's
    /// fixed-size process pool, a slot freed by an exited process stays
    /// allocated for reuse, so it counts toward `erlang:memory(processes)`
    /// but not `processes_used`. A slot reserved for a guest (a process moved
    /// in from another scheduler) counts as used on this shard while the
    /// moved process's home entry also stays used.
    #[must_use]
    pub fn process_table_bytes(&self) -> (usize, usize) {
        self.shards
            .iter()
            .map(SchedulerShardDir::process_table_bytes)
            .fold((0, 0), |(a, u), (sa, su)| (a + sa, u + su))
    }

    /// `erlang:system_info(process_count)`, clamped like `erts_ptab_count`.
    ///
    /// OTP's count includes the invalid entry a maximum-size table reserves on
    /// creation and subtracts it again here; DREAM has no placeholder occupant,
    /// so the live count is the admitted set, clamped to the reported capacity
    /// the checked reservation admits.
    #[must_use]
    pub fn process_count(&self) -> usize {
        let limit = self.process_limit();
        self.live_actors
            .load(Ordering::Acquire)
            .min(limit.reported() as usize)
    }

    /// Reserves a pid for a new BEAM-visible or native process, or returns `None` when the
    /// process table is full. As in OTP's `erts_ptab_new_element`, the count that
    /// admission compares includes the entry a maximum-size table reserves, so the
    /// checked capacity is [`ProcessLimit::reported`]: the same number
    /// `process_count` and `process_limit` report.
    #[inline]
    pub fn try_reserve_pid_round_robin(&self) -> Option<(u16, RawWord, u32)> {
        self.try_reserve_pid(None, &NewProcess::default())
    }

    /// [`Self::try_reserve_pid_round_robin`] for a process bound to scheduler
    /// `sched_id` (0-based) by `{scheduler, N}`.
    #[inline]
    pub fn try_reserve_pid_on(&self, sched_id: u16) -> Option<(u16, RawWord, u32)> {
        self.try_reserve_pid(Some(sched_id), &NewProcess::default())
    }

    /// Reserves the pid of `new`, on scheduler `sched_id` (0-based) or round robin, or
    /// returns `None` at the process limit.
    pub fn try_reserve_pid(
        &self,
        sched_id: Option<u16>,
        new: &NewProcess,
    ) -> Option<(u16, RawWord, u32)> {
        let quota = with_current_isolate_quota(Arc::clone);
        if quota
            .as_ref()
            .is_some_and(|acct| !acct.try_acquire_process())
        {
            return None;
        }
        let limit = self.process_limit().reported() as usize;
        if self.live_actors.fetch_add(1, Ordering::AcqRel) >= limit {
            self.live_actors.fetch_sub(1, Ordering::AcqRel);
            if let Some(acct) = quota {
                acct.release_process();
            }
            return None;
        }
        let sched_id = sched_id.unwrap_or_else(|| self.next_round_robin_scheduler());
        Some(self.reserve_admitted_pid_on(sched_id, quota.as_ref(), new))
    }

    /// Reserves a pid without consulting the process limit.
    ///
    /// Only VM-owned processes that OTP does not create through `erl_create_process`
    /// with a caller to fail (boot roots, `-on_load` owners, test fixtures) use this.
    pub fn reserve_pid_round_robin(&self) -> (u16, RawWord, u32) {
        self.reserve_pid_on(self.next_round_robin_scheduler())
    }

    /// Reserves a VM-owned pid on `preferred_sched` when its run queue is shallow (`<= 2`),
    /// spilling across online peer schedulers when busy.
    pub fn reserve_pid_local_or_round_robin(&self, preferred_sched: u16) -> (u16, RawWord, u32) {
        let online = self.online_schedulers();
        let target = if (preferred_sched as usize) < online
            && self.shards[preferred_sched as usize]
                .stats
                .run_queue_length()
                <= 2
        {
            preferred_sched
        } else {
            let mut pick = self.next_round_robin_scheduler();
            if online > 1 && pick == preferred_sched {
                pick = ((pick as usize + 1) % online) as u16;
            }
            pick
        };
        self.reserve_pid_on(target)
    }

    /// Reserves a pid on `sched_id` without consulting the process limit.
    pub fn reserve_pid_on(&self, sched_id: u16) -> (u16, RawWord, u32) {
        self.live_actors.fetch_add(1, Ordering::AcqRel);
        self.reserve_admitted_pid_on(sched_id, None, &NewProcess::default())
    }

    /// Advances with every pid reservation, queued spawn, control item or
    /// migration, finished drain and finished exit. Each scheduler's part only
    /// grows, so two equal sums mean none of them moved in between.
    #[must_use]
    pub fn idle_epoch(&self) -> u64 {
        self.shards.iter().fold(0, |sum, shard| {
            sum.wrapping_add(shard.idle_epoch.load(Ordering::Acquire))
        })
    }

    /// Whether at one moment no process was live or exiting, nothing was queued
    /// for or half-handled by a scheduler, and `also_idle` held.
    ///
    /// An exit hook may start processes after `live_actors` was read as zero;
    /// the epoch they advance makes the check fail.
    #[must_use]
    pub fn is_idle(&self, also_idle: impl Fn() -> bool) -> bool {
        let epoch = self.idle_epoch();
        let settled = || {
            self.live_actors.load(Ordering::Acquire) == 0
                && self.shards.iter().all(SchedulerShardDir::is_settled)
        };
        settled() && also_idle() && settled() && self.idle_epoch() == epoch
    }

    #[inline]
    fn next_round_robin_scheduler(&self) -> u16 {
        let online = self.online_schedulers();
        (self.rr_cursor.fetch_add(1, Ordering::Relaxed) % online) as u16
    }

    fn reserve_admitted_pid_on(
        &self,
        sched_id: u16,
        quota: Option<&Arc<IsolateQuotaAccount>>,
        new: &NewProcess,
    ) -> (u16, RawWord, u32) {
        let shard = &self.shards[(sched_id as usize) % self.shards.len()];
        shard.note_idle_change();
        let (pid, slot_idx, _) = shard.reserve_slot(quota, new);
        (shard.sched_id, pid, slot_idx)
    }

    /// Ends `pid`'s liveness while its slot stays reserved, before its exit and
    /// `DOWN` signals go out. A receiver of those signals then finds the process not
    /// alive, as OTP's `ERTS_PSFLG_EXITING` makes `is_process_alive_1`
    /// (erl_bif_info.c) wait for the termination, and a signal sent from here on
    /// gets the answer an exited process gives. [`Self::release_pid`] frees the slot.
    ///
    /// Returns the signals still queued for the process. The caller answers them
    /// with [`Self::answer_signals_after_exit`] after it has sent the exit and
    /// `DOWN` signals of the links and monitors the process had installed, which
    /// OTP notifies first.
    #[must_use = "answer the queued signals with `answer_signals_after_exit`"]
    pub fn begin_exit(&self, pid: RawWord) -> Option<Vec<SignalEnvelope, OriginAlloc<Processes>>> {
        let (sched, generation, slot_idx) = pid.as_pid()?;
        let slot = self
            .shards
            .get(sched as usize)
            .and_then(|shard| shard.slot_arc(slot_idx))?;
        let timers = self.cancel_bif_timers_of(&slot, generation);
        let residual = slot.close_inbox(generation, false);
        drop(timers);
        self.release_scheduler_wall_time(pid);
        residual
    }

    /// Releases a current reservation, including one already closed by
    /// [`Self::begin_exit`].
    pub fn release_pid(&self, pid: RawWord) {
        let Some((sched, generation, slot_idx)) = pid.as_pid() else {
            return;
        };
        let Some(shard) = self.shards.get(sched as usize) else {
            return;
        };
        // A native process may end without `begin_exit`.
        let slot = shard.slot_arc(slot_idx);
        let timers = slot
            .as_deref()
            .map(|slot| self.cancel_bif_timers_of(slot, generation));
        let residual = shard.release_slot(pid);
        drop(timers);
        // Nothing more is published for a pid whose liveness has ended.
        if let Some(slot) = &slot {
            slot.clear_monitors(pid);
        }
        self.release_scheduler_wall_time(pid);
        if let Some(residual) = residual {
            self.unregister_pid(pid);
            self.live_actors.fetch_sub(1, Ordering::AcqRel);
            self.answer_signals_after_exit(pid, residual);
        }
    }

    /// Cancels the BIF timers addressed to the live process `generation` of
    /// `slot` (`erts_cancel_bif_timers`) and returns their lock. The caller ends
    /// the process's liveness before releasing it, so a timer created meanwhile
    /// finds the process dead, and whoever sees it dead finds none of its timers.
    fn cancel_bif_timers_of<'a>(
        &self,
        slot: &'a PidSlot,
        generation: u16,
    ) -> std::sync::MutexGuard<'a, SlotBifTimers> {
        let mut timers = slot
            .bif_timers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.matches_live(generation) {
            let SlotBifTimers { armed, paused } = core::mem::take(&mut *timers);
            drop(paused);
            let mut removed_any = false;
            for ref_id in armed {
                removed_any |= self.remove_bif_timer(ref_id).is_some();
            }
            if removed_any {
                self.recompute_global_bif_min();
            }
        }
        timers
    }

    /// Exports `(name_atom, pid)` pairs for boot-snapshot capture, sorted deterministically by atom ID.
    #[must_use]
    pub fn export_registered_names(&self) -> Vec<(u32, RawWord)> {
        let reg = self
            .reg_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<(u32, RawWord)> = reg.0.iter().map(|(&a, &p)| (a, p)).collect();
        out.sort_unstable_by_key(|&(a, _)| a);
        out
    }

    /// Restores boot-snapshot slots and names before workers have access to the
    /// fresh directory. Expects unique slot coordinates within the configured
    /// shards and one-to-one name bindings for restored identities.
    #[allow(clippy::type_complexity)]
    pub fn restore_snapshot_directory(
        &self,
        live_slots: &[(u16, u32, u16, Option<(u32, u32, u8)>)],
        reg_names: &[(u32, RawWord)],
    ) {
        let quota = with_current_isolate_quota(Arc::clone);
        let mut restored = 0;
        for &(sched_id, slot_idx, generation, initial_call) in live_slots {
            if let Some(shard) = self.shards.get(sched_id as usize) {
                let charged = quota.as_ref().filter(|acct| acct.try_acquire_process());
                shard.restore_slot_exact(slot_idx, generation, initial_call, charged);
                restored += 1;
            }
        }
        self.live_actors.store(restored, Ordering::Release);
        let mut reg = self
            .reg_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        reg.0.clear();
        reg.1.clear();
        for &(name_atom, pid) in reg_names {
            reg.0.insert(name_atom, pid);
            reg.1.insert(pid.0, name_atom);
        }
    }

    /// Frees `pid`'s registered name, if it has one. An exiting process frees it
    /// before its exit signals go out, as OTP's `erts_do_exit_process` unregisters
    /// before handling links, so a supervisor restarting on `EXIT` can reuse it.
    pub fn unregister_pid(&self, pid: RawWord) {
        let mut reg = self
            .reg_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(name_atom) = reg.1.remove(&pid.0) {
            reg.0.remove(&name_atom);
        }
    }

    /// Answers signals that reached `pid` after it stopped folding them, like OTP's
    /// `erts_proc_sig_handle_exit` (`erl_proc_sig_queue.c`): a monitor request gets
    /// `DOWN` and a link request an exit signal, both with reason `noproc`; messages
    /// and everything else are discarded.
    pub fn answer_signals_after_exit(
        &self,
        pid: RawWord,
        residual: Vec<SignalEnvelope, OriginAlloc<Processes>>,
    ) {
        // Linkers already answered `noproc`, until they unlink: a link between two
        // processes is one, so a repeated stale link request adds no second exit.
        let mut answered_links: Vec<RawWord> = Vec::new();
        for sig in residual {
            match sig {
                SignalEnvelope::Monitor {
                    observer,
                    monitor_ref,
                    named_target_atom,
                } => {
                    let _ = self.send_signal(
                        observer,
                        SignalEnvelope::Down {
                            monitor_ref,
                            dead_pid: pid,
                            named_target_atom,
                            reason: DetachedTerm::immediate(RawWord::atom(self.atom_noproc)),
                        },
                    );
                }
                SignalEnvelope::Link { from } => {
                    if !answered_links.contains(&from) {
                        answered_links.push(from);
                        let _ = self.send_signal(
                            from,
                            SignalEnvelope::Exit {
                                from: pid,
                                reason: DetachedTerm::immediate(RawWord::atom(self.atom_noproc)),
                                linked: true,
                                direct_kill: false,
                                seq_token: None,
                            },
                        );
                    }
                }
                SignalEnvelope::Unlink { from, .. } => answered_links.retain(|&p| p != from),
                // A suspend request becomes the suspender's monitor-down: it forgets the
                // hold silently (`erts_proc_exit_handle_monitor`, `ERTS_MON_TYPE_SUSPEND`).
                SignalEnvelope::Suspend(SuspendSignal::Monitor { suspender }) => {
                    let _ = self.send_signal(
                        suspender,
                        SignalEnvelope::Suspend(SuspendSignal::SuspendeeGone { suspendee: pid }),
                    );
                }
                // `sync_suspend_reply` on an exiting target.
                SignalEnvelope::Suspend(SuspendSignal::Sync {
                    requester,
                    tag,
                    exiting_reply,
                    ..
                }) => self.send_detached_tagged_reply(pid, requester, tag, exiting_reply),
                // `process_display` on an exiting process answers `badarg` (`handle_rpc`).
                SignalEnvelope::DisplayBacktrace { requester, tag }
                | SignalEnvelope::GroupLeaderRequest { requester, tag, .. } => {
                    self.send_detached_tagged_reply(pid, requester, tag, ATOM_BADARG);
                }
                // An exiting process still answers the cleaner, which counts the
                // acks of its round; it has no trace entries left to drop.
                SignalEnvelope::TraceClean { cleaner, .. } => {
                    send_trace_clean_ack(self, cleaner, pid)
                }
                // A tracer waiting for this process to apply its change is not left
                // waiting by its exit.
                SignalEnvelope::SetTrace {
                    caller,
                    acknowledge: true,
                    ..
                } => {
                    let _ = self.send_signal(caller, SignalEnvelope::TraceChanged);
                }
                // `process_info` on a process that is gone answers `undefined`.
                SignalEnvelope::ProcessInfoRequest { requester, .. } => {
                    let _ = self.send_signal(
                        requester,
                        SignalEnvelope::ProcessInfoReply {
                            result: DetachedTerm::immediate(RawWord::atom(
                                dreamvm_core_word::ATOM_UNDEFINED,
                            )),
                        },
                    );
                }
                // OTP discards messages and data signals sent to an exiting process;
                // exit, down, unlink and the remaining control signals have no
                // receiver left to act on. New signal kinds must choose an answer here.
                SignalEnvelope::Message { .. }
                | SignalEnvelope::TracedMessage { .. }
                | SignalEnvelope::CausalMessage { .. }
                | SignalEnvelope::InitCausalToken { .. }
                | SignalEnvelope::AliasReply { .. }
                | SignalEnvelope::CausalAliasReply { .. }
                | SignalEnvelope::SetTrace { .. }
                | SignalEnvelope::TraceChanged
                | SignalEnvelope::InitSeqToken { .. }
                | SignalEnvelope::Demonitor { .. }
                | SignalEnvelope::Down { .. }
                | SignalEnvelope::SocketDown { .. }
                | SignalEnvelope::RemoteDown { .. }
                | SignalEnvelope::Exit { .. }
                | SignalEnvelope::RemoteExit { .. }
                | SignalEnvelope::RemoteLinked { .. }
                | SignalEnvelope::RemoteUnlinked { .. }
                | SignalEnvelope::SetGroupLeader { .. }
                | SignalEnvelope::ProcTrace { .. }
                | SignalEnvelope::AliasExit { .. }
                | SignalEnvelope::ProcessInfoReply { .. }
                | SignalEnvelope::DirtyNifDone
                | SignalEnvelope::PortControlComplete { .. }
                | SignalEnvelope::DebugControl(_)
                | SignalEnvelope::Suspend(
                    SuspendSignal::Demonitor { .. }
                    | SuspendSignal::SuspendeeGone { .. }
                    | SuspendSignal::Active { .. },
                )
                | SignalEnvelope::WakeActivation { .. }
                | SignalEnvelope::PollHome => {}
                // An exiting process copies nothing; ERTS answers `ok` (`handle_cla`).
                SignalEnvelope::CopyLiterals {
                    requester, request, ..
                } => {
                    let _ = self.send_signal(
                        requester,
                        SignalEnvelope::Message {
                            from: pid,
                            payload: request.replies.ok,
                        },
                    );
                }
                // An exited process holds no code and runs no collection; ERTS
                // answers `false` for either request.
                SignalEnvelope::CheckProcessCode {
                    requester,
                    reply_false,
                    ..
                }
                | SignalEnvelope::GarbageCollect {
                    requester,
                    reply_false,
                    ..
                } => {
                    let _ = self.send_signal(
                        requester,
                        SignalEnvelope::Message {
                            from: pid,
                            payload: reply_false,
                        },
                    );
                }
            }
        }
    }

    /// Sends `{Tag, Value}` to `to` when no process heap is at hand.
    fn send_detached_tagged_reply(
        &self,
        from: RawWord,
        to: RawWord,
        tag: DetachedTerm,
        value: u32,
    ) {
        let mut scratch = RegionOwner::with_capacity(16, 0);
        let tag_w = tag.materialize_into(&mut scratch);
        scratch.reserve_young(3);
        let idx = scratch.young_top;
        scratch.young[idx] = RawWord::tuple_header(2);
        scratch.young[idx + 1] = tag_w;
        scratch.young[idx + 2] = RawWord::atom(value);
        scratch.young_top = idx + 3;
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        let payload = DetachedTerm::from_owner(&mut scratch, tuple);
        let _ = self.send_signal(to, SignalEnvelope::Message { from, payload });
    }

    /// OTP `erlang:register/2`: atomically associates `name_atom` with live `Pid` or open `Port`.
    /// Fails (`false`) if `pid` is dead/closed, `name_atom` is already bound, or `pid` already has a name.
    pub fn register_name(&self, name_atom: u32, pid: RawWord) -> bool {
        if !self.is_alive_or_open(pid) {
            return false;
        }
        loop {
            let mut names = self
                .reg_names
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if names.1.contains_key(&pid.0) {
                return false;
            }
            if let Some(&existing) = names.0.get(&name_atom) {
                drop(names);
                if self.is_alive_or_open(existing) {
                    return false;
                }
                names = self
                    .reg_names
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if names.0.get(&name_atom) != Some(&existing) {
                    continue;
                }
                if names.1.contains_key(&pid.0) {
                    return false;
                }
                names.1.remove(&existing.0);
            }
            names.0.insert(name_atom, pid);
            names.1.insert(pid.0, name_atom);
            break;
        }
        if self.is_alive_or_open(pid) {
            return true;
        }
        // Closure may have raced the insertion and already run its name cleanup.
        let mut names = self
            .reg_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if names.0.get(&name_atom) == Some(&pid) {
            names.0.remove(&name_atom);
            names.1.remove(&pid.0);
        }
        false
    }

    /// Removes any registered name bound to `port` upon port termination.
    pub fn release_port_name(&self, port: RawWord) {
        let mut guard = self
            .reg_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(name_atom) = guard.1.remove(&port.0) {
            guard.0.remove(&name_atom);
        }
    }

    /// OTP `erlang:unregister/1`: removes `name_atom`, returning `true` iff it was registered
    /// to a currently live `Pid` or open `Port`.
    pub fn unregister_name(&self, name_atom: u32) -> bool {
        let mut guard = self
            .reg_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(pid) = guard.0.remove(&name_atom) else {
            return false;
        };
        guard.1.remove(&pid.0);
        drop(guard);
        self.is_alive_or_open(pid)
    }

    /// Computes a deterministic 64-bit world-state fingerprint covering all live PIDs
    /// (detecting spawns, exits, and generational slot reuse), registered `(name_atom, pid)`
    /// bindings, `subsystems_epoch`, and the earliest active BIF timer deadline.
    #[must_use]
    pub fn world_state_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        };
        let live = self.all_live_pids();
        mix(live.len() as u64);
        for p in live {
            mix(p.0);
        }
        {
            let guard = self.reg_names.lock().unwrap_or_else(|e| e.into_inner());
            let mut pairs: Vec<(u32, u64)> = guard.0.iter().map(|(&k, &v)| (k, v.0)).collect();
            pairs.sort_unstable_by_key(|&(k, _)| k);
            mix(pairs.len() as u64);
            for (k, v) in pairs {
                mix((u64::from(k) << 32) ^ v);
            }
        }
        mix(self.subsystems_epoch());
        mix(self.earliest_bif_timer_deadline().unwrap_or(u64::MAX));
        h
    }

    /// OTP `erlang:whereis/1`: resolves `name_atom` to a live PID or open port.
    pub fn whereis_name(&self, name_atom: u32) -> Option<RawWord> {
        let pid = {
            let guard = self
                .reg_names
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard.0.get(&name_atom)?
        };
        self.is_alive_or_open(pid).then_some(pid)
    }

    pub fn registered_names(&self) -> Vec<u32> {
        let pairs: Vec<_> = {
            let names = self
                .reg_names
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            names.0.iter().map(|(&name, &pid)| (name, pid)).collect()
        };
        pairs
            .into_iter()
            .filter_map(|(name, pid)| self.is_alive_or_open(pid).then_some(name))
            .collect()
    }

    pub fn registered_name_of(&self, pid: RawWord) -> Option<u32> {
        let name = {
            let guard = self
                .reg_names
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.1.get(&pid.0).copied()?
        };
        self.is_alive_or_open(pid).then_some(name)
    }

    #[inline]
    pub fn is_alive_or_open(&self, id: RawWord) -> bool {
        if id.as_pid().is_some() {
            self.is_alive(id)
        } else if id.as_port().is_some() {
            self.subsystems().is_some_and(|s| s.is_port_alive(id))
        } else {
            false
        }
    }

    #[inline]
    pub fn get_system_seq_tracer(&self) -> Option<RawWord> {
        *self
            .system_seq_tracer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_system_seq_tracer(&self, next: Option<RawWord>) -> Option<RawWord> {
        let mut guard = self
            .system_seq_tracer
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        core::mem::replace(&mut *guard, next)
    }

    #[inline(always)]
    pub fn seq_reset_epoch(&self) -> u64 {
        self.seq_reset_epoch.load(Ordering::Acquire)
    }

    pub fn reset_seq_trace(&self) -> u64 {
        self.seq_reset_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// The scheduler `pid`'s process runs on, from 0: the one its pid names
    /// unless `process_flag(scheduler, N)` moved it.
    #[must_use]
    pub fn running_scheduler(&self, pid: RawWord) -> Option<u16> {
        self.slot_for_pid(pid).map(|slot| slot.route().0)
    }

    #[inline]
    pub fn is_alive(&self, pid: RawWord) -> bool {
        let Some((sched, generation, slot_idx)) = pid.as_pid() else {
            return false;
        };
        let Some(shard) = self.shards.get(sched as usize) else {
            return false;
        };
        let Some(slot) = shard.slot_arc(slot_idx) else {
            return false;
        };
        slot.matches_live(generation)
    }

    /// Returns a snapshot of all currently live local PIDs across all scheduler shards.
    pub fn all_live_pids(&self) -> Vec<RawWord> {
        let mut out = Vec::new();
        for shard in &self.shards {
            let guard = shard.slots.read().unwrap_or_else(|e| e.into_inner());
            for (slot_idx, slot) in guard.iter().enumerate() {
                if let Some(generation) = slot.live_generation() {
                    out.push(RawWord::local_pid(
                        shard.sched_id,
                        generation,
                        slot_idx as u32,
                    ));
                }
            }
        }
        out
    }

    /// Wakes the scheduler `slot`'s process runs on, after a signal reached its
    /// inbox; the route is read after the signal was queued (see
    /// [`PidSlot::set_route`]).
    fn notify_owner(&self, slot: &PidSlot) {
        let (owner, index) = slot.route();
        let Some(shard) = self.shards.get(owner as usize) else {
            return;
        };
        shard.notify_slot_dirty(slot, index);
        shard.doorbell.notify();
        if owner != 0
            && !self.per_shard_threads.load(Ordering::Relaxed)
            && self.use_real_time.load(Ordering::Relaxed)
            && let Some(first) = self.shards.first()
        {
            first.doorbell.notify();
        }
    }

    /// Returns whether the addressed generation accepted the queued signal or
    /// its direct-kill mark. A marked actor can stop before inbox admission.
    /// The owner determines the final disposition in signal order.
    pub fn send_signal(&self, target_pid: RawWord, sig: SignalEnvelope) -> bool {
        let Some((sched, generation, slot_idx)) = target_pid.as_pid() else {
            return false;
        };
        let Some(shard) = self.shards.get(sched as usize) else {
            return false;
        };
        let Some(slot) = shard.slot_arc(slot_idx) else {
            return false;
        };
        let mut killed = false;
        if let SignalEnvelope::Exit {
            direct_kill: true, ..
        } = &sig
        {
            killed = slot.mark_direct_kill(generation);
        }
        if slot.push_signal(generation, sig) || killed {
            self.notify_owner(&slot);
            true
        } else {
            false
        }
    }

    /// Whether some process has held a `seq_trace` token.
    #[inline]
    pub fn seq_tokens_used(&self) -> bool {
        self.seq_tokens_used.load(Ordering::Relaxed)
    }

    /// Notes that a process now holds a `seq_trace` token.
    #[inline]
    pub fn note_seq_token(&self) {
        if !self.seq_tokens_used() {
            self.seq_tokens_used.store(true, Ordering::Relaxed);
        }
    }

    /// Routes a reply addressed to an alias `HDR_LOCAL_REF` (`ALIAS_REF_FLAG`) directly to
    /// `(home_sched, slot_idx)` in `O(1)`.
    pub fn send_alias_reply(&self, from: RawWord, alias_ref: u64, payload: DetachedTerm) -> bool {
        self.send_alias_reply_ext(from, alias_ref, payload, false)
    }

    /// Whether the process `alias_ref` was created by is alive, the lookup a send to
    /// an alias makes before copying the message (`erts_proc_sig_send_altact_msg`).
    ///
    /// This answers whether a live routing candidate exists: the slot's current
    /// occupant whose generation tag matches the alias's. The tag is narrower than
    /// the generation, so a later occupant can match, and the candidate may no
    /// longer hold the alias. The receiving process checks exact alias membership
    /// on delivery and drops a message for an alias it does not hold.
    #[must_use]
    pub fn alias_owner_alive(&self, alias_ref: u64) -> bool {
        unpack_alias_ref_id(alias_ref)
            .and_then(|(sched, slot_idx, _)| self.shards.get(sched as usize)?.slot_arc(slot_idx))
            .is_some_and(|slot| {
                slot.live_generation()
                    .is_some_and(|generation| alias_matches_generation(alias_ref, generation))
            })
    }

    /// The PID of the live routing candidate for `alias_ref`, as
    /// [`Self::alias_owner_alive`] finds it. It need not be the alias's creator
    /// or still hold the alias; exact membership is checked at delivery.
    #[must_use]
    pub fn alias_owner_pid(&self, alias_ref: u64) -> Option<RawWord> {
        let (sched, slot_idx, _) = unpack_alias_ref_id(alias_ref)?;
        let slot = self.shards.get(sched as usize)?.slot_arc(slot_idx)?;
        let generation = slot.live_generation()?;
        if !alias_matches_generation(alias_ref, generation) {
            return None;
        }
        Some(RawWord::local_pid(sched, generation, slot_idx))
    }

    pub fn send_alias_reply_ext(
        &self,
        from: RawWord,
        alias_ref: u64,
        payload: DetachedTerm,
        priority_send: bool,
    ) -> bool {
        self.send_alias_reply_with_seq(from, alias_ref, payload, priority_send, None)
    }

    pub fn send_alias_reply_with_seq(
        &self,
        from: RawWord,
        alias_ref: u64,
        payload: DetachedTerm,
        priority_send: bool,
        seq_token: Option<DetachedSeqTraceToken>,
    ) -> bool {
        let Some((sched, slot_idx, _)) = unpack_alias_ref_id(alias_ref) else {
            return false;
        };
        let Some(shard) = self.shards.get(sched as usize) else {
            return false;
        };
        let Some(slot) = shard.slot_arc(slot_idx) else {
            return false;
        };
        if slot.push_alias_signal(SignalEnvelope::AliasReply {
            from,
            alias_ref,
            payload,
            priority_send,
            seq_token,
        }) {
            self.notify_owner(&slot);
            true
        } else {
            false
        }
    }

    pub fn send_alias_reply_with_seq_and_causal(
        &self,
        from: RawWord,
        alias_ref: u64,
        payload: DetachedTerm,
        priority_send: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        causal_token: Box<crate::CausalToken>,
    ) -> bool {
        let Some((sched, slot_idx, _)) = unpack_alias_ref_id(alias_ref) else {
            return false;
        };
        let Some(shard) = self.shards.get(sched as usize) else {
            return false;
        };
        let Some(slot) = shard.slot_arc(slot_idx) else {
            return false;
        };
        if slot.push_alias_signal(SignalEnvelope::CausalAliasReply {
            from,
            alias_ref,
            payload,
            priority_send,
            seq_token,
            causal_token,
        }) {
            self.notify_owner(&slot);
            true
        } else {
            false
        }
    }

    /// Routes an exit signal addressed to the alias `alias_ref` to its owner's slot.
    /// Returns `false` when the owner slot is dead (OTP drops the signal silently).
    pub fn send_alias_exit(
        &self,
        from: RawWord,
        sender: Option<DetachedTerm>,
        alias_ref: u64,
        reason: DetachedTerm,
        priority: bool,
    ) -> bool {
        let Some((sched, slot_idx, _)) = unpack_alias_ref_id(alias_ref) else {
            return false;
        };
        let Some(shard) = self.shards.get(sched as usize) else {
            return false;
        };
        let Some(slot) = shard.slot_arc(slot_idx) else {
            return false;
        };
        if slot.push_alias_signal(SignalEnvelope::AliasExit {
            from,
            sender,
            alias_ref,
            reason,
            priority,
        }) {
            self.notify_owner(&slot);
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn slot_for_pid(&self, pid: RawWord) -> Option<Arc<PidSlot>> {
        let (sched, generation, slot_idx) = pid.as_pid()?;
        let slot = self.shards.get(sched as usize)?.slot_arc(slot_idx)?;
        slot.matches_live(generation).then_some(slot)
    }

    /// Tells the target of a monitor that `observer` has dropped it: a local process or
    /// port, or a process on another node for `NIL`.
    pub fn demonitor(&self, observer: RawWord, target: RawWord, monitor_ref: u64) {
        if target.as_pid().is_some() {
            let _ = self.send_signal(
                target,
                SignalEnvelope::Demonitor {
                    observer,
                    monitor_ref,
                },
            );
        } else if let Some(subs) = self.subsystems() {
            if target.as_port().is_some() {
                let _ = subs.demonitor_port(target, observer, monitor_ref);
            } else if target == RawWord::NIL {
                subs.dist_demonitor_remote(observer, monitor_ref);
            }
        }
    }

    /// Packs a local reply-alias id for `pid`, drawing its sequence from the
    /// owning slot's monotonic counter.
    ///
    /// The 16-bit sequence field cannot carry the process-wide reference
    /// counter: `pack_alias_ref_id_ext` masks `alloc_ref_id()` every mint, so
    /// two same-slot calls whose raw ids are a multiple of 2^16 apart mint the
    /// same alias id and a reply to the first (already deactivated) alias
    /// completes the second call's waiter. A per-slot counter keeps ids
    /// distinct across 2^16 consecutive mints; every `$gen_call` mint yields
    /// the caller's turn, and each turn folds queued signals, so a stale reply
    /// is folded and dropped long before any wrap can reissue the id.
    ///
    /// Falls back to the process-wide counter (as `pack_alias_ref_id_for_pid`)
    /// when `pid` names no live slot, which callers minting for their own body
    /// never hit.
    #[must_use]
    pub fn pack_local_alias_ref(&self, pid: RawWord, reply_only: bool, priority: bool) -> u64 {
        let (sched_id, generation, slot_idx) = pid.as_pid().unwrap_or((0, 1, 0));
        let seq = self
            .shards
            .get(sched_id as usize)
            .and_then(|shard| shard.slot_arc(slot_idx))
            .map_or_else(
                || dreamvm_core_word::alloc_ref_id() & ALIAS_SEQ_MASK,
                |slot| slot.alias_seq.fetch_add(1, Ordering::Relaxed),
            );
        pack_alias_ref_id_seq(sched_id, generation, slot_idx, seq, reply_only, priority)
    }

    /// Records the registered type atom of a native child started from BEAM. Call it
    /// after reserving the pid and before the child can exit.
    pub fn set_native_type_name(&self, pid: RawWord, type_atom: u32) {
        let mut names = self
            .native_type_names
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Prune exited children at power-of-two sizes to amortize the liveness scan.
        if names.len() >= 64 && names.len().is_power_of_two() {
            names.retain(|&raw, _| self.is_alive(RawWord(raw)));
        }
        names.insert(pid.0, type_atom);
    }

    /// Samples native telemetry for this PID generation. Fields may reflect
    /// different turns of the same process. A BEAM or dead PID has no record.
    #[must_use]
    pub fn native_process(&self, pid: RawWord) -> Option<NativeProcess> {
        let (sched, generation, index) = pid.as_pid()?;
        let slot = self.shards.get(sched as usize)?.slot_arc(index)?;
        let mut sample = slot.sample_native(pid, generation)?;
        sample.type_name = self.native_type_name(pid);
        Some(sample)
    }

    /// Samples live native processes in scheduler and slot order. The scan is
    /// O(reserved slots) and can overlap spawns, exits and published turn data.
    #[must_use]
    pub fn native_processes(&self) -> Vec<NativeProcess> {
        let mut out = Vec::new();
        for shard in &self.shards {
            let slots = shard.slots.read().unwrap_or_else(|e| e.into_inner());
            for (slot_idx, slot) in slots.iter().enumerate() {
                let Some(generation) = slot.live_generation() else {
                    continue;
                };
                let pid = RawWord::local_pid(shard.sched_id, generation, slot_idx as u32);
                if let Some(sample) = slot.sample_native(pid, generation) {
                    out.push(sample);
                }
            }
        }
        if !out.is_empty() {
            let names = self
                .native_type_names
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for process in &mut out {
                process.type_name = names.get(&process.pid.0).copied();
            }
        }
        out
    }

    pub fn native_type_name(&self, pid: RawWord) -> Option<u32> {
        self.native_type_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid.0)
            .copied()
    }

    /// Scans published [`PidSlot`] telemetry in `O(reserved slots)` (`< 200 µs`, zero `sys:get_state/2`,
    /// zero scheduler locks) to identify live processes holding `target_mod_id` either as their active
    /// module or on their parked call/catch stack.
    #[must_use]
    pub fn lingering_processes_for_mod_id(&self, target_mod_id: u32) -> Vec<LingeringCodeProcess> {
        let mut out = Vec::new();
        for shard in &self.shards {
            let slots = shard.slots.read().unwrap_or_else(|e| e.into_inner());
            for (slot_idx, slot) in slots.iter().enumerate() {
                let Some(generation) = slot.live_generation() else {
                    continue;
                };
                let (mod_pc, cur_mfa_packed, frames) = slot.read_code_position(|slot| {
                    (
                        slot.cur_mod_pc.load(Ordering::Relaxed),
                        slot.cur_mfa_packed.load(Ordering::Relaxed),
                        slot.load_parked_frames(),
                    )
                });
                // Another process may have taken the slot meanwhile.
                if slot.live_generation() != Some(generation) {
                    continue;
                }
                let is_at = |mod_pc: u64| (mod_pc >> 32) as u32 == target_mod_id;
                let (pc, direct_active) = if mod_pc < u64::MAX - 2 && is_at(mod_pc) {
                    (mod_pc as u32, true)
                } else if frames.caller_mod_pc != u64::MAX && is_at(frames.caller_mod_pc) {
                    (frames.caller_mod_pc as u32, false)
                } else if frames.holds(target_mod_id) {
                    (0, false)
                } else {
                    continue;
                };
                out.push(LingeringCodeProcess {
                    pid: RawWord::local_pid(shard.sched_id, generation, slot_idx as u32),
                    pc,
                    cur_mfa_packed,
                    direct_active,
                });
            }
        }
        out
    }
}

// ============================================================================
// OTP 29 Signal Folding (`trap_exit`, `DOWN`, `EXIT`, `AliasReply`)
// ============================================================================

#[derive(Debug)]
pub enum SignalFoldResult {
    KeepRunning { woke: bool },
    Terminate { reason: DetachedTerm },
}

/// Allocates `{'EXIT', from_pid, reason_word}` on `actor.exec.heap` and pushes it into `mailbox`.
pub fn enqueue_exit_tuple(
    actor: &mut Actor,
    from_pid: RawWord,
    reason_word: RawWord,
    wheel: &mut LocalTimerWheel,
) -> bool {
    enqueue_exit_tuple_ext(actor, from_pid, reason_word, false, None, wheel)
}

/// [`enqueue_exit_tuple`] that inserts the `{'EXIT', From, Reason}` message into the
/// priority section of the mailbox when `priority` is set (`insert_prepared_prio_msg`).
///
/// An exit is a system notice and does not consult the isolate mailbox-depth quota
/// (`check_mailbox_enqueue`): a trapping receiver must see every exit signal sent
/// to it, linked or from `exit/2`. Ordinary sends admit there.
pub fn enqueue_exit_tuple_ext(
    actor: &mut Actor,
    from_pid: RawWord,
    reason_word: RawWord,
    priority: bool,
    seq_token: Option<crate::DetachedSeqTraceToken>,
    wheel: &mut LocalTimerWheel,
) -> bool {
    let elems = [RawWord::atom(ATOM_EXIT_UPPER), from_pid, reason_word];
    actor.exec.heap.reserve_young(4);
    let idx = actor.exec.heap.young_top;
    actor.exec.heap.young[idx] = RawWord::tuple_header(3);
    actor.exec.heap.young[idx + 1..idx + 4].copy_from_slice(&elems);
    actor.exec.heap.young_top = idx + 4;
    actor.hot.young_top = actor.exec.heap.young_top as u32;
    actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
    let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
    if priority {
        actor.exec.mailbox.push_priority_with_seq(
            actor.hot.msg_head,
            &mut actor.hot.save_cursor,
            tup,
            seq_token,
        );
    } else {
        actor.exec.mailbox.push_back_with_seq(tup, seq_token);
    }
    actor.wake_on_message(wheel)
}

/// Allocates a real `HDR_LOCAL_REF` + `{'DOWN', Ref, :process, dead_object_word, reason_word}`
/// 5-tuple on `observer.exec.heap` and pushes it into `mailbox`.
pub fn enqueue_down_object_tuple(
    observer: &mut Actor,
    mon_ref_id: u64,
    dead_object_word: RawWord,
    reason_word: RawWord,
    wheel: &mut LocalTimerWheel,
) -> bool {
    enqueue_down_object_tuple_ext(
        observer,
        mon_ref_id,
        dead_object_word,
        reason_word,
        false,
        wheel,
    )
}

/// [`enqueue_down_object_tuple`] that inserts the `'DOWN'` message into the priority section
/// of the mailbox when `priority` is set (a `monitor/3` with the `priority` option).
pub fn enqueue_down_object_tuple_ext(
    observer: &mut Actor,
    mon_ref_id: u64,
    dead_object_word: RawWord,
    reason_word: RawWord,
    priority: bool,
    wheel: &mut LocalTimerWheel,
) -> bool {
    enqueue_down_typed_tuple(
        observer,
        mon_ref_id,
        ATOM_PROCESS,
        dead_object_word,
        reason_word,
        priority,
        false,
        wheel,
    )
}

/// [`enqueue_down_object_tuple_ext`] with the monitored object's type atom (`process` or
/// `port`) as the third element.
///
/// A `'DOWN'` is a system notice and does not consult the isolate mailbox-depth
/// quota (`check_mailbox_enqueue`): a monitor the observer still holds must
/// deliver exactly one `'DOWN'`, so `'DOWN'`s always deliver and are bounded
/// by the receiver's number of monitors. Ordinary sends admit there.
#[allow(clippy::too_many_arguments)]
pub fn enqueue_down_typed_tuple(
    observer: &mut Actor,
    mon_ref_id: u64,
    kind_atom: u32,
    dead_object_word: RawWord,
    reason_word: RawWord,
    priority: bool,
    preserve_token: bool,
    wheel: &mut LocalTimerWheel,
) -> bool {
    let tag = observer.exec.cold_suspended.as_mut().and_then(|cold| {
        let at = cold
            .monitor_tags
            .iter()
            .position(|(r, _)| *r == mon_ref_id)?;
        Some(cold.monitor_tags.swap_remove(at).1)
    });
    let tag_word = tag.map_or(RawWord::atom(ATOM_DOWN), |t| {
        t.materialize_into(&mut observer.exec.heap)
    });
    observer.exec.heap.reserve_young(8);
    let ref_word = alloc_local_ref_on_owner(&mut observer.exec.heap, mon_ref_id);
    let elems = [
        tag_word,
        ref_word,
        RawWord::atom(kind_atom),
        dead_object_word,
        reason_word,
    ];
    let idx = observer.exec.heap.young_top;
    observer.exec.heap.young[idx] = RawWord::tuple_header(5);
    observer.exec.heap.young[idx + 1..idx + 6].copy_from_slice(&elems);
    observer.exec.heap.young_top = idx + 6;
    observer.hot.young_top = observer.exec.heap.young_top as u32;
    observer.hot.young_limit = observer.exec.heap.young_alloc_limit() as u32;
    let down_tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
    // A `DOWN` leaves the receiver's `seq_trace` and `CausalToken` as they are (`am_undefined`).
    let preserve_causal = observer.should_preserve_causal();
    if priority {
        observer.exec.mailbox.push_priority_token_with_causal(
            observer.hot.msg_head,
            &mut observer.hot.save_cursor,
            down_tuple,
            preserve_token.then_some(crate::MessageSeqToken::Preserve),
            preserve_causal.then_some(crate::MessageCausalToken::Preserve),
        );
    } else {
        observer
            .exec
            .mailbox
            .push_back_preserving_ext(down_tuple, preserve_token, preserve_causal);
    }
    observer.wake_on_message(wheel)
}

/// Allocates a real `HDR_LOCAL_REF` + `{'DOWN', Ref, :process, dead_pid, reason_word}` 5-tuple
/// on `observer.exec.heap` and pushes it into `mailbox`.
#[inline]
pub fn enqueue_down_ref_tuple(
    observer: &mut Actor,
    mon_ref_id: u64,
    dead_pid: RawWord,
    reason_word: RawWord,
    wheel: &mut LocalTimerWheel,
) -> bool {
    enqueue_down_object_tuple(observer, mon_ref_id, dead_pid, reason_word, wheel)
}

/// Removes the first unread mailbox entry that is a five-tuple whose second element is
/// the local reference `mon_ref_id` (`demonitor(Ref, [flush])`). Any first element
/// matches, so a custom-tag monitor's message is flushed too, as
/// `erts_internal:flush_monitor_messages/3` matches. Only messages already in the
/// mailbox are searched; signals not yet folded are the caller's concern. Returns
/// `true` if a message was removed.
pub fn flush_monitor_down_from_mailbox(actor: &mut Actor, mon_ref_id: u64) -> bool {
    if !actor.exec.mailbox.has_unread(actor.hot.msg_head) {
        return false;
    }
    let mut flushed = false;
    let start = actor.hot.msg_head as usize;
    for abs_idx in start..actor.exec.mailbox.entries.len() {
        let msg = actor.exec.mailbox.entries[abs_idx];
        if msg.tag() != TAG_TUPLE {
            continue;
        }
        let is_matching_down = actor
            .exec
            .heap
            .with_turn_read(msg, |read, _| {
                let s = read.space_slice(msg.0);
                let idx = msg.ptr_index();
                let hdr = s.get(idx)?.0;
                // `{_, Ref, _, _, _}`, as `erts_internal:flush_monitor_messages/3`
                // matches, so a `{tag, UserTag}` monitor's message goes too.
                if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 5 {
                    return Some(false);
                }
                let ref_w = *s.get(idx + 2)?;
                if ref_w.tag() != TAG_BOXED {
                    return Some(false);
                }
                let rs = read.space_slice(ref_w.0);
                let r_idx = ref_w.ptr_index();
                Some(
                    dreamvm_core_word::decode_vm_local_ref_id(
                        rs.get(r_idx)?.0,
                        rs.get(r_idx + 1)?.0,
                    ) == Some(mon_ref_id),
                )
            })
            .flatten()
            .unwrap_or(false);
        if is_matching_down {
            let mut cur = (abs_idx - start) as u32;
            actor
                .exec
                .mailbox
                .remove_at_cursor(&mut actor.hot.msg_head, &mut cur);
            flushed = true;
            break;
        }
    }
    flushed
}

/// Applies a trappable, non-linked exit signal: a trapping receiver gets
/// `{'EXIT', From, Reason}`, `normal` is ignored, and any other reason terminates
/// (`handle_exit_signal`, `erl_proc_sig_queue.c`).
fn fold_explicit_exit(
    actor: &mut Actor,
    from: RawWord,
    sender: Option<DetachedTerm>,
    reason: DetachedTerm,
    priority: bool,
    seq_token: Option<crate::DetachedSeqTraceToken>,
    wheel: &mut LocalTimerWheel,
) -> SignalFoldResult {
    if actor.hot.trap_exit {
        let from = exit_sender(actor, from, sender);
        let reason_word = reason.materialize_into(&mut actor.exec.heap);
        let woke = enqueue_exit_tuple_ext(actor, from, reason_word, priority, seq_token, wheel);
        SignalFoldResult::KeepRunning { woke }
    } else if reason.as_atom() == Some(ATOM_NORMAL) {
        SignalFoldResult::KeepRunning { woke: false }
    } else {
        SignalFoldResult::Terminate { reason }
    }
}

/// The pid an `{'EXIT', From, Reason}` message names: the remote `sender` on the
/// receiver's heap, or the local `from`.
fn exit_sender(actor: &mut Actor, from: RawWord, sender: Option<DetachedTerm>) -> RawWord {
    match sender {
        Some(sender) => sender.materialize_into(&mut actor.exec.heap),
        None => from,
    }
}

/// The cleaner's ack from `pid`: its own pid as a message (`send_trace_clean_ack`).
fn send_trace_clean_ack(dir: &PidSlotDirectory, cleaner: RawWord, pid: RawWord) {
    let _ = dir.send_signal(
        cleaner,
        SignalEnvelope::Message {
            from: pid,
            payload: DetachedTerm::immediate(pid),
        },
    );
}

/// Tests quota only for a live alias, before reply admission consumes it.
#[cold]
fn admit_queued_alias_reply(actor: &Actor, alias_ref: u64) -> bool {
    actor
        .exec
        .cold_suspended
        .as_ref()
        .is_some_and(|cold| cold.active_aliases.contains(&alias_ref))
        && dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
            let unread = actor.exec.mailbox.unread_len(actor.hot.msg_head);
            acct.check_mailbox_enqueue(actor.hot.pid.0, unread)
        })
        .unwrap_or(true)
}

/// Registers a shard-owned `CallWaitEntry` (`[alias | Ref]` + `mon_ref` + optional deadline wheel
/// timer) on `actor` and returns the detached `{'$gen_call', {Pid, [alias | Ref]}, Req}` envelope
/// so the caller's turn loop can emit ordered `Monitor` + `Send` turn events (`trace_home_sends`,
/// `SEQ_CAUSAL`, and distributed routing).
///
/// # Errors
///
/// [`CallWaitErr::Timeout`](crate::homes::CallWaitErr::Timeout) when `deadline` has passed.
/// Nothing is registered, the caller must emit no events, and `sink` has received the
/// timeout, which wakes the activation running this turn.
#[allow(clippy::too_many_arguments)]
pub fn prepare_call_wait_submission(
    actor: &mut Actor,
    wheel: &mut LocalTimerWheel,
    atom_gen_call: u32,
    atom_alias: u32,
    activation_id: u64,
    alias_ref: u64,
    mon_ref: u64,
    target_pid: RawWord,
    req_payload: DetachedTerm,
    deadline: crate::homes::CallDeadline,
    sink: crate::homes::CallWaitSink,
) -> Result<DetachedTerm, crate::homes::CallWaitErr> {
    let Some(remaining) = deadline.remaining_or_expired() else {
        sink.deliver(crate::homes::CallWaitOutcome::Timeout, actor);
        actor.cold_mut().active_wake_pending = true;
        return Err(crate::homes::CallWaitErr::Timeout);
    };
    actor.register_alias(alias_ref);
    actor.register_outbound_monitor(mon_ref, target_pid);
    let call_det = {
        let heap = &mut actor.exec.heap;
        let mark = heap.young_mark();
        let req_w = req_payload.materialize_into(heap);
        heap.reserve_young(10);
        let ref_w = alloc_local_ref_on_owner(heap, alias_ref);
        let cons_idx = heap.alloc_young(2);
        heap.young[cons_idx] = RawWord::atom(atom_alias);
        heap.young[cons_idx + 1] = ref_w;
        let tag_w = RawWord::direct(TAG_CONS, SPACE_YOUNG, cons_idx);

        let from_idx = heap.alloc_young(3);
        heap.young[from_idx] = RawWord::tuple_header(2);
        heap.young[from_idx + 1] = actor.hot.pid;
        heap.young[from_idx + 2] = tag_w;
        let from_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, from_idx);

        let call_idx = heap.alloc_young(4);
        heap.young[call_idx] = RawWord::tuple_header(3);
        heap.young[call_idx + 1] = RawWord::atom(atom_gen_call);
        heap.young[call_idx + 2] = from_w;
        heap.young[call_idx + 3] = req_w;
        let call_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, call_idx);
        let det = DetachedTerm::from_owner(heap, call_w);
        heap.rewind_young(mark);
        det
    };
    actor.hot.young_top = actor.exec.heap.young_used() as u32;
    actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;

    let cold = actor.cold_mut();
    let seq = cold.next_call_wait_seq;
    cold.next_call_wait_seq = cold.next_call_wait_seq.wrapping_add(1);
    let timer_token = remaining.map_or(crate::TimerToken::NONE, |remaining| {
        let ms = crate::duration_to_ms_ceil(remaining).max(1);
        wheel.schedule_tagged(ms, actor.hot.pid.0, crate::TIMER_KIND_CALL_DEADLINE, seq)
    });
    actor
        .cold_mut()
        .call_waits
        .push(crate::homes::CallWaitEntry {
            seq,
            atom_alias,
            alias_ref,
            mon_ref,
            target_pid,
            activation_id,
            timer_token,
            sink,
        });
    Ok(call_det)
}

/// Retires all `CallWaitEntry`s belonging to `activation_id` (used when a native activation
/// finishes or unwinds while a background `PendingRequest` is still registered), returning
/// `(target_pid, mon_ref)` pairs that must be emitted as ordered `Demonitor` turn events.
pub fn cancel_call_waits_for_activation_in_turn(
    actor: &mut Actor,
    activation_id: u64,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> Vec<(RawWord, u64)> {
    let mut removed = Vec::new();
    if let Some(cold) = actor.exec.cold_suspended.as_mut() {
        let mut i = 0;
        while i < cold.call_waits.len() {
            if cold.call_waits[i].activation_id == activation_id {
                removed.push(cold.call_waits.remove(i));
            } else {
                i += 1;
            }
        }
    }
    let mut demonitors = Vec::new();
    for entry in removed {
        if entry.timer_token.is_some() {
            let _ = wheel.cancel(entry.timer_token);
        }
        actor.deactivate_alias(entry.alias_ref);
        if let Some(pair) =
            take_call_wait_monitor_for_turn(actor, dir, entry.mon_ref, entry.target_pid)
        {
            demonitors.push(pair);
        }
    }
    demonitors
}

fn take_call_wait_monitor_for_turn(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    entry_mon_ref: u64,
    target_pid: RawWord,
) -> Option<(RawWord, u64)> {
    if actor.remove_outbound_monitor(entry_mon_ref).is_some() {
        actor.mark_monitor_flushed(entry_mon_ref);
        let _ = actor.take_prio_monitor(entry_mon_ref);
        if target_pid.is_nil() {
            if let Some(subs) = dir.subsystems() {
                subs.dist_demonitor_remote(actor.hot.pid, entry_mon_ref);
            }
            None
        } else {
            Some((target_pid, entry_mon_ref))
        }
    } else {
        None
    }
}

fn cleanup_call_wait_monitor(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    entry_mon_ref: u64,
    target_pid: RawWord,
) {
    if let Some((target, mon_ref)) =
        take_call_wait_monitor_for_turn(actor, dir, entry_mon_ref, target_pid)
    {
        let _ = dir.send_signal(
            target,
            SignalEnvelope::Demonitor {
                observer: actor.hot.pid,
                monitor_ref: mon_ref,
            },
        );
    }
}

/// Retires a `CallWaitEntry` whose `TIMER_KIND_CALL_DEADLINE` expired (`aux == seq`).
///
/// Callers MUST drain and fold `actor`'s `PidSlot` signals first so any reply or `'DOWN'`
/// already queued at deadline expiry wins the OTP post-timeout tie-break!
pub fn retire_call_wait_timeout(
    actor: &mut Actor,
    seq: u32,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> bool {
    let entry = {
        let Some(cold) = actor.exec.cold_suspended.as_mut() else {
            return false;
        };
        let Some(pos) = cold.call_waits.iter().position(|e| e.seq == seq) else {
            return false;
        };
        cold.call_waits.remove(pos)
    };
    actor.deactivate_alias(entry.alias_ref);
    cleanup_call_wait_monitor(actor, dir, entry.mon_ref, entry.target_pid);
    let act_id = entry.activation_id;
    entry.deliver(crate::homes::CallWaitOutcome::Timeout, actor);
    actor.wake_activation(act_id, wheel)
}

/// Retires a cancelled `PendingRequest` (`RetiredRequest`) on `actor` during a turn, cancelling
/// its timer, deactivating its alias, flushing any racing `'DOWN'`, and returning
/// `Some((target_pid, mon_ref))` so the caller queues an ordered `Demonitor` turn event behind
/// any `Monitor` / `Send` emitted earlier in the same turn.
pub fn retire_cancelled_call_wait_in_turn(
    actor: &mut Actor,
    req: crate::homes::RetiredRequest,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> Option<(RawWord, u64)> {
    if let Some(cold) = actor.exec.cold_suspended.as_mut()
        && let Some(pos) = cold
            .call_waits
            .iter()
            .position(|e| e.alias_ref == req.alias_ref)
    {
        let entry = cold.call_waits.remove(pos);
        if entry.timer_token.is_some() {
            let _ = wheel.cancel(entry.timer_token);
        }
    }
    actor.deactivate_alias(req.alias_ref);
    let demonitor = take_call_wait_monitor_for_turn(actor, dir, req.mon_ref, req.target_pid);
    flush_monitor_down_from_mailbox(actor, req.mon_ref);
    demonitor
}

/// Cancels all in-flight `CallWaitEntry`s on `actor` (used by `terminate_actor` and `hibernate/3`).
pub fn cancel_all_call_waits(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) {
    let entries = match actor.exec.cold_suspended.as_mut() {
        Some(cold) if !cold.call_waits.is_empty() => {
            core::mem::replace(&mut cold.call_waits, Vec::new_in(OriginAlloc::new()))
        }
        _ => return,
    };
    for entry in entries {
        if entry.timer_token.is_some() {
            let _ = wheel.cancel(entry.timer_token);
        }
        actor.deactivate_alias(entry.alias_ref);
        cleanup_call_wait_monitor(actor, dir, entry.mon_ref, entry.target_pid);
    }
}

fn match_call_wait_reply_tag(
    payload: &DetachedTerm,
    expected_alias_ref: Option<u64>,
    call_waits: &[crate::homes::CallWaitEntry],
) -> Option<usize> {
    payload.with_read(|read, bw| {
        let root = bw.raw();
        if root.tag() != TAG_TUPLE {
            return None;
        }
        let s = read.space_slice(root.0);
        let idx = root.ptr_index();
        let hdr = s.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
            return None;
        }
        let tag_bw = read.tuple_element_1based(bw, 1)?;
        let decode_ref = |w: RawWord| -> Option<u64> {
            if w.tag() != TAG_BOXED {
                return None;
            }
            let rs = read.space_slice(w.0);
            let ri = w.ptr_index();
            dreamvm_core_word::decode_vm_local_ref_id(rs.get(ri)?.0, rs.get(ri + 1)?.0)
        };
        let (ref_id, cons_head_atom) = if let Some(id) = decode_ref(tag_bw.raw()) {
            (id, None)
        } else {
            let (head, tail) = read.as_cons(tag_bw)?;
            let atom_id = head.as_atom()?;
            (decode_ref(tail.raw())?, Some(atom_id))
        };
        if let Some(exp) = expected_alias_ref
            && exp != ref_id
        {
            return None;
        }
        call_waits
            .iter()
            .position(|e| e.alias_ref == ref_id && cons_head_atom.is_none_or(|a| a == e.atom_alias))
    })
}

fn detach_second_tuple_elem_owned(
    actor: &mut Actor,
    payload: DetachedTerm,
) -> Option<DetachedTerm> {
    if let Some(imm) = payload.with_read(|read, bw| {
        let elem = read.tuple_element_1based(bw, 2)?.raw();
        (!elem.is_direct_ptr() && elem.tag() != TAG_OVERFLOW).then_some(elem)
    }) {
        drop(payload);
        return Some(DetachedTerm::immediate(imm));
    }
    let budget = with_current_isolate_quota(|acct| acct.remaining_total_bytes() / 8);
    let heap = &mut actor.exec.heap;
    let mark = heap.young_mark();
    let tup_w = payload.materialize_into(heap);
    let reply_w = heap
        .with_turn_read(tup_w, |read, bw| {
            read.tuple_element_1based(bw, 2).map(|e| e.raw())
        })
        .flatten()?;
    let det_res = match budget {
        Some(max_words) => DetachedTerm::from_owner_within(heap, reply_w, max_words).ok(),
        None => Some(DetachedTerm::from_owner(heap, reply_w)),
    };
    heap.rewind_young(mark);
    actor.hot.young_top = actor.exec.heap.young_used() as u32;
    actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
    if det_res.is_none() {
        let _ = with_current_isolate_quota(|acct| {
            acct.record_total_bytes_refusal(8, acct.total_live_bytes());
        });
        actor.cold_mut().isolate_quota_refused = true;
    }
    det_res
}

fn apply_intercepted_reply_tokens(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    from_is_proc: bool,
    seq_token: Option<DetachedSeqTraceToken>,
    causal_token: Option<Box<crate::observability::CausalToken>>,
) {
    if let Some(tok) = seq_token {
        let cur_clock = actor
            .exec
            .cold_suspended
            .as_ref()
            .map_or(0, |c| c.seq_trace_clock);
        install_seq_token(actor, dir, tok.serial.max(cur_clock), tok.serial, &tok);
    } else if from_is_proc && let Some(c) = actor.exec.cold_suspended.as_mut() {
        c.seq_token = None;
        if c.causal_token.is_none() {
            actor.hot.gates &= !crate::gate_bits::SEQ_CAUSAL;
        }
    }
    if let Some(ctok) = causal_token {
        actor.hot.gates |= crate::gate_bits::SEQ_CAUSAL;
        actor.cold_mut().causal_token = Some(ctok);
    } else if from_is_proc && let Some(c) = actor.exec.cold_suspended.as_mut() {
        c.causal_token = None;
        if c.seq_token.is_none() {
            actor.hot.gates &= !crate::gate_bits::SEQ_CAUSAL;
        }
    }
}

/// What a fired monitor watched.
enum DownTarget {
    /// The process or port `id`, monitored by the registered `name` unless
    /// that is 0.
    Local { id: RawWord, name: u32 },
    /// A socket, as its `{'$socket', Handle}` term.
    Socket(DetachedTerm),
    /// A process on another node, as its external pid or `{Name, Node}`, with
    /// the monitor's `{tag, Tag}`.
    Remote {
        object: DetachedTerm,
        tag: Option<DetachedTerm>,
    },
}

/// Forgets which fiber activation made monitor `monitor_ref`, returning it.
fn take_fiber_monitor_owner(actor: &mut Actor, monitor_ref: u64) -> Option<u64> {
    let owners = &mut actor.exec.cold_suspended.as_mut()?.fiber_monitor_owners;
    let pos = owners.iter().position(|&(id, _)| id == monitor_ref)?;
    Some(owners.swap_remove(pos).1)
}

/// Tells fiber activation `activation_id`, running or parked under a nested
/// call, that the process accepted the `DOWN` of its monitor `monitor_ref`.
#[cfg_attr(not(feature = "beam"), allow(clippy::unnecessary_filter_map))]
fn note_accepted_fiber_down(actor: &mut Actor, activation_id: u64, monitor_ref: u64) {
    let parked = actor
        .exec
        .cold_suspended
        .iter_mut()
        .flat_map(|cold| cold.caller_frames.iter_mut())
        // Without the `beam` feature every parked activation is native.
        .filter_map(|frame| match frame {
            crate::ParkedActivation::Native(native) => Some(&mut native.native),
            #[cfg(feature = "beam")]
            crate::ParkedActivation::Beam(_) => None,
        });
    for home in core::iter::once(&mut actor.exec.home).chain(parked) {
        if let crate::ExecutionHome::RustFiber(fiber) = home
            && fiber.activation_id == activation_id
        {
            fiber.accepted_down_refs.push(monitor_ref);
            return;
        }
    }
}

/// Turns a fired monitor into its `{'DOWN', Ref, Kind, Object, Reason}`
/// message, unless the monitor is already gone.
fn fold_down(
    actor: &mut Actor,
    monitor_ref: u64,
    target: DownTarget,
    reason: DetachedTerm,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> SignalFoldResult {
    actor.deactivate_alias(monitor_ref);
    let owned = actor.remove_outbound_monitor(monitor_ref).is_some();
    let fiber_owner = take_fiber_monitor_owner(actor, monitor_ref);
    // OTP converts an incoming `MONITOR_DOWN` signal into a mailbox message only
    // while its origin monitor is still registered on the observer
    // (`erts_proc_sig_handle_incoming`, erl_proc_sig_queue.c). BEAM, fiber and
    // thread processes register every outbound monitor in `outbound_monitors`, so
    // an unowned DOWN there is a late or duplicate one even if `flushed_monitors`
    // evicted older keys. Every home registers a monitor whose ref is an alias.
    // An async or service home, or a thread's remote monitor, can fail before
    // anything registers it: its first DOWN is accepted and marks the monitor
    // consumed, so a duplicate, or the registration that follows, is dropped.
    // That mark stays for every later duplicate, so it is only read here; a
    // registering home's mark is a one-shot flush and is taken.
    let registers_monitors = match actor.hot.home_tag {
        crate::HomeTag::Beam | crate::HomeTag::RustFiber => true,
        crate::HomeTag::RustThread => !matches!(target, DownTarget::Remote { .. }),
        _ => false,
    };
    let flushed = if registers_monitors {
        actor.take_flushed_monitor(monitor_ref)
    } else {
        actor.has_flushed_monitor(monitor_ref)
    };
    if flushed {
        return SignalFoldResult::KeepRunning { woke: false };
    }
    if !owned && (registers_monitors || (monitor_ref & ALIAS_REF_FLAG) != 0) {
        return SignalFoldResult::KeepRunning { woke: false };
    }
    if !registers_monitors {
        actor.mark_monitor_flushed(monitor_ref);
    }
    if let Some(activation_id) = fiber_owner {
        note_accepted_fiber_down(actor, activation_id, monitor_ref);
    }
    let heap = &mut actor.exec.heap;
    let reason_word = reason.materialize_into(heap);
    let (kind, object) = match target {
        DownTarget::Socket(socket) => (
            dir.atom_socket.load(Ordering::Acquire),
            socket.materialize_into(heap),
        ),
        DownTarget::Remote { object, tag } => {
            let object = object.materialize_into(heap);
            if let Some(tag) = tag {
                actor.cold_mut().monitor_tags.push((monitor_ref, tag));
            }
            (ATOM_PROCESS, object)
        }
        DownTarget::Local { id, name } => {
            // A port's DOWN carries `port` (`erts_proc_sig_send_monitor_down`).
            let kind = if id.as_port().is_some() {
                ATOM_PORT
            } else {
                ATOM_PROCESS
            };
            let object = if name == 0 {
                id
            } else {
                heap.reserve_young(3);
                let idx = heap.young_top;
                heap.young[idx] = RawWord::tuple_header(2);
                heap.young[idx + 1] = RawWord::atom(name);
                heap.young[idx + 2] = RawWord::atom(dir.local_node_atom());
                heap.young_top = idx + 3;
                RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
            };
            (kind, object)
        }
    };
    let priority = actor.take_prio_monitor(monitor_ref);
    let woke = enqueue_down_typed_tuple(
        actor,
        monitor_ref,
        kind,
        object,
        reason_word,
        priority,
        dir.seq_tokens_used(),
        wheel,
    );
    SignalFoldResult::KeepRunning { woke }
}

#[cold]
fn try_intercept_call_wait_signal(
    actor: &mut Actor,
    sig_slot: &mut Option<SignalEnvelope>,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> Option<SignalFoldResult> {
    let sig = sig_slot.as_ref()?;
    match sig {
        SignalEnvelope::Down { monitor_ref, .. }
        | SignalEnvelope::RemoteDown { monitor_ref, .. } => {
            let pos = actor
                .exec
                .cold_suspended
                .as_ref()
                .and_then(|c| c.call_waits.iter().position(|e| e.mon_ref == *monitor_ref))?;
            let Some(
                SignalEnvelope::Down { reason, .. } | SignalEnvelope::RemoteDown { reason, .. },
            ) = sig_slot.take()
            else {
                unreachable!();
            };
            let entry = actor.cold_mut().call_waits.remove(pos);
            actor.deactivate_alias(entry.alias_ref);
            let _ = actor.remove_outbound_monitor(entry.mon_ref);
            let _ = actor.take_prio_monitor(entry.mon_ref);
            if entry.timer_token.is_some() {
                let _ = wheel.cancel(entry.timer_token);
            }
            let act_id = entry.activation_id;
            entry.deliver(crate::homes::CallWaitOutcome::Down(reason), actor);
            let woke = actor.wake_activation(act_id, wheel);
            Some(SignalFoldResult::KeepRunning { woke })
        }
        SignalEnvelope::AliasReply {
            alias_ref, payload, ..
        }
        | SignalEnvelope::CausalAliasReply {
            alias_ref, payload, ..
        } => {
            let pos = actor.exec.cold_suspended.as_ref().and_then(|c| {
                match_call_wait_reply_tag(payload, Some(*alias_ref), &c.call_waits)
            })?;
            let (payload, seq_token, causal_token) = match sig_slot.take() {
                Some(SignalEnvelope::AliasReply {
                    payload, seq_token, ..
                }) => (payload, seq_token, None),
                Some(SignalEnvelope::CausalAliasReply {
                    payload,
                    seq_token,
                    causal_token,
                    ..
                }) => (payload, seq_token, Some(causal_token)),
                _ => unreachable!(),
            };
            apply_intercepted_reply_tokens(actor, dir, true, seq_token, causal_token);
            let entry = actor.cold_mut().call_waits.remove(pos);
            actor.deactivate_alias(entry.alias_ref);
            cleanup_call_wait_monitor(actor, dir, entry.mon_ref, entry.target_pid);
            if entry.timer_token.is_some() {
                let _ = wheel.cancel(entry.timer_token);
            }
            let act_id = entry.activation_id;
            match detach_second_tuple_elem_owned(actor, payload) {
                Some(reply_det) => {
                    entry.deliver(crate::homes::CallWaitOutcome::Reply(reply_det), actor);
                }
                None => {
                    entry.deliver(
                        crate::homes::CallWaitOutcome::Down(DetachedTerm::immediate(
                            RawWord::atom(dir.atom_killed),
                        )),
                        actor,
                    );
                }
            }
            let woke = actor.wake_activation(act_id, wheel);
            Some(SignalFoldResult::KeepRunning { woke })
        }
        SignalEnvelope::Message { payload, .. }
        | SignalEnvelope::TracedMessage { payload, .. }
        | SignalEnvelope::CausalMessage { payload, .. } => {
            let pos = actor
                .exec
                .cold_suspended
                .as_ref()
                .and_then(|c| match_call_wait_reply_tag(payload, None, &c.call_waits))?;
            let (from, payload, seq_token, causal_token) = match sig_slot.take() {
                Some(SignalEnvelope::Message { from, payload }) => (from, payload, None, None),
                Some(SignalEnvelope::TracedMessage {
                    from,
                    payload,
                    seq_token,
                }) => (from, payload, Some(seq_token), None),
                Some(SignalEnvelope::CausalMessage {
                    from,
                    payload,
                    seq_token,
                    causal_token,
                }) => (from, payload, seq_token, Some(causal_token)),
                _ => unreachable!(),
            };
            let from_is_proc = !from.is_nil() && from.as_port().is_none();
            apply_intercepted_reply_tokens(actor, dir, from_is_proc, seq_token, causal_token);
            let entry = actor.cold_mut().call_waits.remove(pos);
            actor.deactivate_alias(entry.alias_ref);
            cleanup_call_wait_monitor(actor, dir, entry.mon_ref, entry.target_pid);
            if entry.timer_token.is_some() {
                let _ = wheel.cancel(entry.timer_token);
            }
            let act_id = entry.activation_id;
            match detach_second_tuple_elem_owned(actor, payload) {
                Some(reply_det) => {
                    entry.deliver(crate::homes::CallWaitOutcome::Reply(reply_det), actor);
                }
                None => {
                    entry.deliver(
                        crate::homes::CallWaitOutcome::Down(DetachedTerm::immediate(
                            RawWord::atom(dir.atom_killed),
                        )),
                        actor,
                    );
                }
            }
            let woke = actor.wake_activation(act_id, wheel);
            Some(SignalFoldResult::KeepRunning { woke })
        }
        _ => None,
    }
}

/// Folds one inbound `SignalEnvelope` into `actor` in exact OTP arrival order.
pub fn fold_signal_into_actor(
    actor: &mut Actor,
    sig: SignalEnvelope,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> SignalFoldResult {
    if matches!(
        actor.hot.status,
        ActorStatus::Completed | ActorStatus::Faulted
    ) {
        return SignalFoldResult::KeepRunning { woke: false };
    }

    let sig = if actor.has_active_call_waits() {
        let mut sig_slot = Some(sig);
        if let Some(res) = try_intercept_call_wait_signal(actor, &mut sig_slot, dir, wheel) {
            return res;
        }
        sig_slot.expect("unintercepted signal remains in slot")
    } else {
        sig
    };

    match sig {
        SignalEnvelope::Message { from, payload } => {
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let unread = actor.exec.mailbox.unread_len(actor.hot.msg_head);
                let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.check_mailbox_enqueue(actor.hot.pid.0, unread)
                })
                .unwrap_or(true);
                if !ok {
                    return SignalFoldResult::KeepRunning { woke: false };
                }
            }
            let msg_word = actor.materialize_message(payload);
            actor.hot.young_top = actor.exec.heap.young_used() as u32;
            actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
            // A process's send without a token resets the receiver's token; a
            // timer's or a port's message leaves it as it is (`erts_queue_message`
            // queues with `am_undefined`).
            if from.is_nil() || from.as_port().is_some() {
                let preserve_causal = actor.should_preserve_causal();
                actor.exec.mailbox.push_back_preserving_ext(
                    msg_word,
                    dir.seq_tokens_used(),
                    preserve_causal,
                );
            } else {
                actor.exec.mailbox.push_back(msg_word);
            }
            let woke = actor.wake_on_message(wheel);
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::TracedMessage {
            payload, seq_token, ..
        } => {
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let unread = actor.exec.mailbox.unread_len(actor.hot.msg_head);
                let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.check_mailbox_enqueue(actor.hot.pid.0, unread)
                })
                .unwrap_or(true);
                if !ok {
                    return SignalFoldResult::KeepRunning { woke: false };
                }
            }
            let msg_word = actor.materialize_message(payload);
            actor.hot.young_top = actor.exec.heap.young_used() as u32;
            actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
            actor
                .exec
                .mailbox
                .push_back_with_seq(msg_word, Some(seq_token));
            let woke = actor.wake_on_message(wheel);
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::CausalMessage {
            payload,
            seq_token,
            causal_token,
            ..
        } => {
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let unread = actor.exec.mailbox.unread_len(actor.hot.msg_head);
                let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.check_mailbox_enqueue(actor.hot.pid.0, unread)
                })
                .unwrap_or(true);
                if !ok {
                    return SignalFoldResult::KeepRunning { woke: false };
                }
            }
            let msg_word = actor.materialize_message(payload);
            actor.hot.young_top = actor.exec.heap.young_used() as u32;
            actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
            actor.exec.mailbox.push_back_with_seq_and_causal(
                msg_word,
                seq_token,
                Some(causal_token),
            );
            let woke = actor.wake_on_message(wheel);
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::InitCausalToken { token } => {
            actor.hot.gates |= crate::gate_bits::SEQ_CAUSAL;
            actor
                .exec
                .cold_suspended
                .get_or_insert_with(crate::ColdSuspendedState::new_empty)
                .causal_token = Some(token);
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::AliasReply {
            alias_ref,
            payload,
            priority_send,
            seq_token,
            ..
        } => {
            if dreamvm_core_heap::quota::has_active_isolate_quota()
                && !admit_queued_alias_reply(actor, alias_ref)
            {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            let (accepted, auto_demon_target) = actor.consume_or_check_alias(alias_ref);
            if !accepted {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            if let Some(target) = auto_demon_target {
                dir.demonitor(actor.hot.pid, target, alias_ref);
            }
            let msg_word = actor.materialize_message(payload);
            actor.hot.young_top = actor.exec.heap.young_used() as u32;
            actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
            if priority_send && (alias_ref & ALIAS_PRIORITY_FLAG) != 0 {
                actor.exec.mailbox.push_priority_with_seq(
                    actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    msg_word,
                    seq_token,
                );
            } else {
                actor.exec.mailbox.push_back_with_seq(msg_word, seq_token);
            }
            let woke = actor.wake_on_message(wheel);
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::CausalAliasReply {
            alias_ref,
            payload,
            priority_send,
            seq_token,
            causal_token,
            ..
        } => {
            if dreamvm_core_heap::quota::has_active_isolate_quota()
                && !admit_queued_alias_reply(actor, alias_ref)
            {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            let (accepted, auto_demon_target) = actor.consume_or_check_alias(alias_ref);
            if !accepted {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            if let Some(target) = auto_demon_target {
                dir.demonitor(actor.hot.pid, target, alias_ref);
            }
            let msg_word = actor.materialize_message(payload);
            actor.hot.young_top = actor.exec.heap.young_used() as u32;
            actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
            if priority_send && (alias_ref & ALIAS_PRIORITY_FLAG) != 0 {
                actor.exec.mailbox.push_priority_with_seq_and_causal(
                    actor.hot.msg_head,
                    &mut actor.hot.save_cursor,
                    msg_word,
                    seq_token,
                    Some(causal_token),
                );
            } else {
                actor.exec.mailbox.push_back_with_seq_and_causal(
                    msg_word,
                    seq_token,
                    Some(causal_token),
                );
            }
            let woke = actor.wake_on_message(wheel);
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::SetTrace {
            caller,
            session,
            how,
            mask,
            explicit_tracer,
            acknowledge,
        } => {
            let cold = actor
                .exec
                .cold_suspended
                .get_or_insert_with(crate::ColdSuspendedState::new_empty);
            apply_trace_flags(
                &mut actor.hot.gates,
                cold,
                session,
                how,
                mask,
                explicit_tracer,
                caller,
            );
            if acknowledge {
                let _ = dir.send_signal(caller, SignalEnvelope::TraceChanged);
            }
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::TraceChanged => {
            let Some(cold) = actor.exec.cold_suspended.as_mut() else {
                return SignalFoldResult::KeepRunning { woke: false };
            };
            let Some(wait) = cold.trace_change_wait.as_mut() else {
                return SignalFoldResult::KeepRunning { woke: false };
            };
            // Single-parked-caller invariant: at most one `trace/3` wait can be
            // active on a process at a time, and each targeted tracee emits one ack.
            debug_assert!(wait.pending > 0);
            wait.pending -= 1;
            if wait.pending > 0 {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            // The parked `trace/3` re-runs and answers its count.
            let matches = wait.matches;
            cold.trace_change_wait = None;
            cold.process_info_reply = Some(DetachedTerm::immediate(RawWord::small(matches)));
            let woke = if matches!(
                actor.hot.status,
                ActorStatus::WaitingRecv | ActorStatus::WaitingTimer | ActorStatus::Suspended
            ) {
                actor.wake_from_park()
            } else {
                cold.parked_on_internal_wait = false;
                false
            };
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::TraceClean { cleaner, round } => {
            let sessions = dir
                .trace_registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cleaner_sessions(round)
                .to_vec();
            let pid = actor.hot.pid;
            if let Some(cold) = actor.exec.cold_suspended.as_mut() {
                for session in sessions {
                    apply_trace_flags(
                        &mut actor.hot.gates,
                        cold,
                        Some(session),
                        false,
                        crate::actor_trace_flags::TF_SESSION_MASK,
                        None,
                        pid,
                    );
                }
            }
            send_trace_clean_ack(dir, cleaner, pid);
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::InitSeqToken {
            clock,
            lastcnt,
            token,
        } => {
            install_seq_token(actor, dir, clock, lastcnt, &token);
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::Link { from } => {
            if !actor.exec.links.contains(&from) {
                actor.exec.links.push(from);
            }
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::Unlink { from, .. } => {
            actor.exec.links.retain(|&p| p != from);
            actor.take_prio_link(from);
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::Monitor {
            observer,
            monitor_ref,
            named_target_atom,
        } => {
            actor.exec.monitors.push(MonitorEntry {
                monitor_ref,
                observer_pid: observer,
                named_target_atom,
            });
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::Demonitor {
            observer,
            monitor_ref,
        } => {
            actor
                .exec
                .monitors
                .retain(|m| !(m.monitor_ref == monitor_ref && m.observer_pid == observer));
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::Down {
            monitor_ref,
            dead_pid,
            named_target_atom,
            reason,
        } => {
            let target = DownTarget::Local {
                id: dead_pid,
                name: named_target_atom,
            };
            fold_down(actor, monitor_ref, target, reason, dir, wheel)
        }
        SignalEnvelope::SocketDown {
            monitor_ref,
            socket,
            reason,
        } => {
            let target = DownTarget::Socket(socket);
            fold_down(actor, monitor_ref, target, reason, dir, wheel)
        }
        SignalEnvelope::RemoteDown {
            monitor_ref,
            object,
            reason,
            tag,
        } => {
            let target = DownTarget::Remote { object, tag };
            fold_down(actor, monitor_ref, target, reason, dir, wheel)
        }
        SignalEnvelope::Exit {
            from,
            reason,
            linked,
            direct_kill,
            seq_token,
        } => {
            if direct_kill {
                return SignalFoldResult::Terminate {
                    reason: DetachedTerm::immediate(RawWord::atom(dir.atom_killed)),
                };
            }
            if linked {
                let Some(pos) = actor.exec.links.iter().position(|&p| p == from) else {
                    // Already unlinked before this linked exit arrived.
                    return SignalFoldResult::KeepRunning { woke: false };
                };
                actor.exec.links.swap_remove(pos);
                let priority = actor.take_prio_link(from);
                let token = seq_token.map(|t| *t);
                return fold_explicit_exit(actor, from, None, reason, priority, token, wheel);
            }

            // Explicit `exit_signal(Pid, Reason)` (`linked == false`, `direct_kill == false`).
            // `normal` never kills here: `exit/2`'s self-suicide quirk
            // (`ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS`) is applied synchronously by the BIF.
            fold_explicit_exit(actor, from, None, reason, false, None, wheel)
        }
        SignalEnvelope::RemoteExit {
            link,
            sender,
            reason,
            linked,
        } => {
            let priority = if linked {
                let Some(cold) = actor.exec.cold_suspended.as_mut() else {
                    return SignalFoldResult::KeepRunning { woke: false };
                };
                let Some(pos) = cold.remote_links.iter().position(|&l| l == link) else {
                    // Already unlinked before this linked exit arrived.
                    return SignalFoldResult::KeepRunning { woke: false };
                };
                cold.remote_links.swap_remove(pos);
                if let Some(ppos) = cold.prio_remote_links.iter().position(|&l| l == link) {
                    cold.prio_remote_links.swap_remove(ppos);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            fold_explicit_exit(
                actor,
                RawWord::nil(),
                Some(sender),
                reason,
                priority,
                None,
                wheel,
            )
        }
        SignalEnvelope::RemoteLinked { link } => {
            let links = &mut actor
                .exec
                .cold_suspended
                .get_or_insert_with(crate::ColdSuspendedState::new_empty)
                .remote_links;
            if !links.contains(&link) {
                links.push(link);
            }
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::RemoteUnlinked { link } => {
            if let Some(cold) = actor.exec.cold_suspended.as_mut() {
                cold.remote_links.retain(|&l| l != link);
                cold.prio_remote_links.retain(|&l| l != link);
            }
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::AliasExit {
            from,
            sender,
            alias_ref,
            reason,
            priority,
        } => {
            if let Some((_, live_gen, _)) = actor.hot.pid.as_pid()
                && !alias_matches_generation(alias_ref, live_gen)
            {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            let active = actor
                .exec
                .cold_suspended
                .as_ref()
                .is_some_and(|c| c.active_aliases.contains(&alias_ref));
            if !active {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            if reason.as_atom() == Some(dir.atom_kill) {
                return SignalFoldResult::Terminate {
                    reason: DetachedTerm::immediate(RawWord::atom(dir.atom_killed)),
                };
            }
            let priority = priority && (alias_ref & ALIAS_PRIORITY_FLAG) != 0;
            fold_explicit_exit(actor, from, sender, reason, priority, None, wheel)
        }
        SignalEnvelope::SetGroupLeader { leader } => {
            actor.set_group_leader(&leader);
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::GroupLeaderRequest {
            leader,
            requester,
            tag,
        } => {
            actor.set_group_leader(&leader);
            send_tagged_reply(
                actor,
                dir,
                requester,
                tag,
                RawWord::atom(dreamvm_core_word::ATOM_TRUE),
            );
            SignalFoldResult::KeepRunning { woke: false }
        }
        // The trace event was sent as the signal arrived.
        // The recipient's BEAM scheduler emits the trace event from the
        // recipient's trace state before folding; nothing is left to do here.
        SignalEnvelope::ProcTrace { .. } => SignalFoldResult::KeepRunning { woke: false },
        SignalEnvelope::Suspend(step) => fold_suspend_signal(actor, step, dir, wheel),
        SignalEnvelope::ProcessInfoRequest { requester, .. } => {
            // The generic fallback. The BEAM scheduler answers the request forms it
            // knows before folding, including some addressed to native homes (see
            // `ProcessInfoRequest`); whatever reaches here gets `[]`, and the
            // requester reads the target's published telemetry instead.
            let _ = dir.send_signal(
                requester,
                SignalEnvelope::ProcessInfoReply {
                    result: DetachedTerm::immediate(RawWord::nil()),
                },
            );
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::ProcessInfoReply { result } => {
            // Single-parked-caller invariant: only one `ProcessInfoRequest` can be
            // in flight while the requester is parked on `process_info_wait`.
            let Some(cold) = actor.exec.cold_suspended.as_mut() else {
                return SignalFoldResult::KeepRunning { woke: false };
            };
            if cold.process_info_wait.is_none() {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            cold.process_info_wait = None;
            cold.process_info_reply = Some(result);
            let woke = if matches!(
                actor.hot.status,
                ActorStatus::WaitingRecv | ActorStatus::WaitingTimer | ActorStatus::Suspended
            ) {
                actor.wake_from_park()
            } else {
                cold.parked_on_internal_wait = false;
                false
            };
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::DirtyNifDone => {
            // A parked caller re-runs now (or becomes runnable upon resume if suspended).
            // One still finishing the turn that started the job keeps the completion for
            // its park to observe.
            let parked = actor
                .exec
                .cold_suspended
                .as_ref()
                .is_some_and(|c| c.parked_on_internal_wait);
            let woke = if parked
                && matches!(
                    actor.hot.status,
                    ActorStatus::WaitingRecv | ActorStatus::WaitingTimer | ActorStatus::Suspended
                ) {
                if let Some(cold) = actor.exec.cold_suspended.as_mut() {
                    cold.parked_on_dirty_nif = false;
                }
                actor.wake_from_park()
            } else {
                actor
                    .exec
                    .cold_suspended
                    .get_or_insert_with(crate::ColdSuspendedState::new_empty)
                    .dirty_nif_done = true;
                false
            };
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::PortControlComplete { request_id, reply } => {
            let Some(cold) = actor.exec.cold_suspended.as_mut() else {
                return SignalFoldResult::KeepRunning { woke: false };
            };
            let Some(wait) = cold
                .port_control_wait
                .as_mut()
                .filter(|w| w.ticket.request_id == request_id && w.reply.is_none())
            else {
                return SignalFoldResult::KeepRunning { woke: false };
            };
            wait.reply = Some(reply);
            let woke = if matches!(
                actor.hot.status,
                ActorStatus::WaitingRecv | ActorStatus::WaitingTimer | ActorStatus::Suspended
            ) {
                actor.wake_from_park()
            } else {
                cold.parked_on_internal_wait = false;
                false
            };
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::DebugControl(op) => {
            let cold_slot = &mut actor.exec.cold_suspended;
            let gates = &mut actor.hot.gates;
            // Clearing `bit` also lifts JIT exclusion unless another
            // interpreter-only gate or `save_calls` still needs it.
            let save_calls = cold_slot.as_ref().map_or(0, |cold| cold.save_calls);
            let clear_gate = |gates: &mut u32, bit: u32| {
                *gates &= !bit;
                if (*gates & crate::gate_bits::INTERP_REQUIRED_MASK) == 0 && save_calls == 0 {
                    *gates &= !crate::gate_bits::JIT_EXCLUDE;
                }
            };
            match op {
                DebugControlOp::ArmShadow {
                    head_cap,
                    tail_cap,
                    backtrace_depth,
                    include_in_beam_stacktrace,
                } => {
                    *gates |= crate::gate_bits::SHADOW_STACK | crate::gate_bits::JIT_EXCLUDE;
                    let cold = cold_slot.get_or_insert_with(crate::ColdSuspendedState::new_empty);
                    cold.shadow_ring =
                        Some(Box::new(crate::ShadowRing::with_capacities_and_beam_trace(
                            head_cap,
                            tail_cap,
                            include_in_beam_stacktrace,
                        )));
                    cold.shadow_backtrace_depth = backtrace_depth;
                }
                DebugControlOp::DisarmShadow => {
                    clear_gate(gates, crate::gate_bits::SHADOW_STACK);
                    if let Some(cold) = cold_slot {
                        cold.shadow_ring = None;
                        cold.shadow_backtrace_depth = None;
                    }
                }
                DebugControlOp::ArmBreak { on: true } => {
                    *gates |= crate::gate_bits::DEBUG_BREAK | crate::gate_bits::JIT_EXCLUDE;
                    cold_slot.get_or_insert_with(crate::ColdSuspendedState::new_empty);
                }
                DebugControlOp::ArmBreak { on: false } => {
                    clear_gate(gates, crate::gate_bits::DEBUG_BREAK);
                    if let Some(cold) = cold_slot {
                        cold.cow_step_skip = None;
                    }
                }
                DebugControlOp::ArmStateLineage { on: true } => {
                    *gates |= crate::gate_bits::STATE_LINEAGE | crate::gate_bits::JIT_EXCLUDE;
                    let cold = cold_slot.get_or_insert_with(crate::ColdSuspendedState::new_empty);
                    if cold.state_lineage.is_none() {
                        cold.state_lineage = Some(Box::new(crate::StateLineageRing::new()));
                    }
                }
                DebugControlOp::ArmStateLineage { on: false } => {
                    clear_gate(gates, crate::gate_bits::STATE_LINEAGE);
                    if let Some(cold) = cold_slot {
                        cold.state_lineage = None;
                    }
                }
                DebugControlOp::ArmCausal { token: Some(tok) } => {
                    *gates |= crate::gate_bits::SEQ_CAUSAL;
                    let cold = cold_slot.get_or_insert_with(crate::ColdSuspendedState::new_empty);
                    cold.causal_token = Some(Box::new(tok));
                }
                DebugControlOp::ArmCausal { token: None } => {
                    let seq_token = cold_slot.as_mut().and_then(|cold| {
                        cold.causal_token = None;
                        cold.seq_token.as_ref()
                    });
                    if seq_token.is_none() {
                        *gates &= !crate::gate_bits::SEQ_CAUSAL;
                    }
                }
            }
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::DisplayBacktrace { requester, tag } => {
            // A scheduler that runs BEAM code renders the dump before folding; a
            // home with no BEAM stack has nothing to print.
            send_tagged_reply(
                actor,
                dir,
                requester,
                tag,
                RawWord::atom(dreamvm_core_word::ATOM_TRUE),
            );
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::WakeActivation { activation_id } => {
            let woke = actor.wake_activation(activation_id, wheel);
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::PollHome => {
            // The resume of a sender parked on a busy port arrives as `PollHome`:
            // clearing the busy-port park here is this fold's job. The native-only
            // worker handles `PollHome` itself before folding.
            if let Some(cold) = actor.exec.cold_suspended.as_mut() {
                cold.parked_on_busy_port = false;
            }
            let woke = actor.wake_on_message(wheel);
            SignalFoldResult::KeepRunning { woke }
        }
        SignalEnvelope::GarbageCollect {
            requester,
            major,
            reply_true,
            ..
        } => {
            let _ = collect_for_request(actor, major, requester, reply_true, dir);
            SignalFoldResult::KeepRunning { woke: false }
        }
        SignalEnvelope::CheckProcessCode {
            requester,
            old_mod_id,
            reply_true,
            reply_false,
        } => {
            let payload = if actor.holds_mod_id(old_mod_id) {
                reply_true
            } else {
                reply_false
            };
            let _ = dir.send_signal(
                requester,
                SignalEnvelope::Message {
                    from: actor.hot.pid,
                    payload,
                },
            );
            SignalFoldResult::KeepRunning { woke: false }
        }
        // A BEAM process answers between its turns, where its scheduler follows OTP's
        // request phases; any other home copies what it holds at once and answers `ok`.
        SignalEnvelope::CopyLiterals {
            requester, request, ..
        } => {
            let CopyLiteralsRequest {
                replies,
                area,
                old_block_words,
            } = *request;
            if let Some(area) = area {
                actor.copy_literal_area_all(&area, old_block_words);
                // The area's snapshot leaves its carriers to the pool, so a process
                // that stays parked holds none of them once the area is freed.
                actor.exec.heap.adopt_literals(&area.snapshot);
            }
            let _ = dir.send_signal(
                requester,
                SignalEnvelope::Message {
                    from: actor.hot.pid,
                    payload: replies.ok,
                },
            );
            SignalFoldResult::KeepRunning { woke: false }
        }
    }
}

/// Runs the collection another process requested on `actor`, between its turns,
/// and returns the words it reclaimed (young plus old heap tops before minus after).
///
/// Separately, it charges `actor` an estimated GC cost in reductions from the live
/// words the collection left: all of young and old after a major collection, or the
/// surviving young plus the words newly promoted to old after a minor one. It then
/// attempts to enqueue `reply` to `requester`; a dead requester's reply is dropped.
pub fn collect_for_request(
    actor: &mut Actor,
    major: bool,
    requester: RawWord,
    reply: DetachedTerm,
    dir: &PidSlotDirectory,
) -> usize {
    let heap = &actor.exec.heap;
    let before = heap.young_top + heap.old_top;
    let old_before = heap.old_top;
    if major {
        let _ = actor.collect_full_all(None, false);
    } else {
        let _ = actor.collect_minor_all(None);
    }
    let heap = &mut actor.exec.heap;
    let reclaimed = before.saturating_sub(heap.young_top + heap.old_top);
    // The live words it left, the mature ones a minor collection moved to the
    // old heap included (`gc_cost`, erl_gc.c); neither resizes the block.
    let live = if major {
        heap.young_top + heap.old_top
    } else {
        heap.young_top + (heap.old_top - old_before)
    };
    actor.exec.gc_reductions = actor
        .exec
        .gc_reductions
        .saturating_add(dreamvm_core_heap::gc_cost(live, 0));
    let _ = dir.send_signal(
        requester,
        SignalEnvelope::Message {
            from: actor.hot.pid,
            payload: reply,
        },
    );
    reclaimed
}

/// Which step of a copy-literals request a process runs (`How` of
/// `erts_literal_area_collector:send_copy_request/3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyLiteralsPhase {
    /// `init`: copy the references in unread messages, then answer whether the
    /// process's own data needs a copy-literals collection.
    Init,
    /// `check_gc`: collect if the process still needs it.
    CheckGc,
    /// `need_gc`: run the copy-literals collection.
    NeedGc,
}

/// A copy-literals request: the area being released, the old heap OTP reserves for a
/// copy of it, and the replies the target can send.
#[derive(Clone, Debug)]
pub struct CopyLiteralsRequest {
    pub replies: CopyLiteralsReplies,
    /// `None` when no area was active as the request was made.
    pub area: Option<ActiveLiteralArea>,
    /// OTP's next heap size for the whole area (`erts_next_heap_size(lit_size, 0)`).
    pub old_block_words: usize,
}

/// The `{copy_literals, ReqId, Result}` replies a copy-literals request can send.
#[derive(Clone, Debug)]
pub struct CopyLiteralsReplies {
    pub ok: DetachedTerm,
    pub need_gc: DetachedTerm,
    pub check_gc: DetachedTerm,
}

fn fold_suspend_signal(
    actor: &mut Actor,
    step: SuspendSignal,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> SignalFoldResult {
    let pid = actor.hot.pid;
    match step {
        SuspendSignal::Monitor { suspender } => {
            let cold = actor
                .exec
                .cold_suspended
                .get_or_insert_with(crate::ColdSuspendedState::new_empty);
            if cold.suspended_by.contains(&suspender) {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            cold.suspended_by.push(suspender);
            let _ = dir.send_signal(
                suspender,
                SignalEnvelope::Suspend(SuspendSignal::Active { suspendee: pid }),
            );
            if cold.suspended_by.len() == 1 {
                // `suspend_process` + `erts_pause_proc_timer` + `erts_pause_bif_timers`.
                cold.suspend_prior_status = actor.hot.status;
                cold.suspend_timer_left = None;
                if actor.hot.status == ActorStatus::WaitingTimer && actor.hot.active_timer.is_some()
                {
                    cold.suspend_timer_left = wheel.cancel(actor.hot.active_timer);
                    actor.hot.active_timer = crate::TimerToken::NONE;
                }
                actor.hot.status = ActorStatus::Suspended;
                dir.pause_bif_timers(pid);
                if let Some(slot) = dir.slot_for_pid(pid) {
                    slot.proc_flags_bits
                        .fetch_or(PROC_FLAG_SUSPENDED, Ordering::AcqRel);
                }
            }
            SignalFoldResult::KeepRunning { woke: false }
        }
        SuspendSignal::Demonitor { suspender } => {
            let Some(cold) = actor.exec.cold_suspended.as_mut() else {
                return SignalFoldResult::KeepRunning { woke: false };
            };
            let Some(pos) = cold.suspended_by.iter().position(|&p| p == suspender) else {
                return SignalFoldResult::KeepRunning { woke: false };
            };
            cold.suspended_by.swap_remove(pos);
            if !cold.suspended_by.is_empty() {
                return SignalFoldResult::KeepRunning { woke: false };
            }
            // `erts_resume` + `erts_resume_paused_proc_timer` + `erts_resume_paused_bif_timers`.
            let prior = cold.suspend_prior_status;
            let timer_left = cold.suspend_timer_left.take();
            actor.hot.status = prior;
            if prior == ActorStatus::WaitingTimer
                && let Some(left_ms) = timer_left
            {
                actor.hot.active_timer = wheel.schedule(left_ms, pid.0);
            }
            dir.resume_bif_timers(pid);
            if let Some(slot) = dir.slot_for_pid(pid) {
                slot.proc_flags_bits
                    .fetch_and(!PROC_FLAG_SUSPENDED, Ordering::AcqRel);
            }
            SignalFoldResult::KeepRunning {
                woke: prior == ActorStatus::Runnable,
            }
        }
        SuspendSignal::SuspendeeGone { suspendee } => {
            if let Some(cold) = actor.exec.cold_suspended.as_mut() {
                cold.suspendees.retain(|&(p, _)| p != suspendee);
            }
            SignalFoldResult::KeepRunning { woke: false }
        }
        SuspendSignal::Active { suspendee } => {
            if let Some(cold) = actor.exec.cold_suspended.as_mut()
                && let Some(hold) = cold.suspendees.iter_mut().find(|(p, _)| *p == suspendee)
            {
                hold.1 |= SUSPEND_HOLD_ACTIVE;
            }
            SignalFoldResult::KeepRunning { woke: false }
        }
        SuspendSignal::Sync {
            requester,
            tag,
            suspended_reply,
            other_reply,
            ..
        } => {
            let reply = if actor.hot.status == ActorStatus::Suspended {
                suspended_reply
            } else {
                other_reply
            };
            send_tagged_reply(actor, dir, requester, tag, RawWord::atom(reply));
            SignalFoldResult::KeepRunning { woke: false }
        }
    }
}

/// Sends `{Tag, Value}` from `actor` to `to` as an ordinary message.
pub fn send_tagged_reply(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    to: RawWord,
    tag: DetachedTerm,
    value: RawWord,
) {
    // The reply is built off the sender's heap in OTP, so its words here are scratch.
    let heap = &mut actor.exec.heap;
    let mark = heap.young_mark();
    let tag_w = tag.materialize_into(heap);
    let idx = heap.alloc_young(3);
    heap.young[idx] = RawWord::tuple_header(2);
    heap.young[idx + 1] = tag_w;
    heap.young[idx + 2] = value;
    let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
    let payload = DetachedTerm::from_owner(heap, tup);
    heap.rewind_young(mark);
    let _ = dir.send_signal(
        to,
        SignalEnvelope::Message {
            from: actor.hot.pid,
            payload,
        },
    );
}

/// Releases the suspend relationships of an exiting process: every process it suspends
/// loses this hold and every suspender forgets it. Its paused BIF timers end with
/// the rest of its BIF timers when its liveness ends.
pub fn release_suspend_on_exit(actor: &mut Actor, dir: &PidSlotDirectory) {
    let Some(cold) = actor.exec.cold_suspended.as_mut() else {
        return;
    };
    if cold.suspendees.is_empty() && cold.suspended_by.is_empty() {
        return;
    }
    let pid = actor.hot.pid;
    for (suspendee, _) in core::mem::replace(&mut cold.suspendees, Vec::new_in(OriginAlloc::new()))
    {
        let _ = dir.send_signal(
            suspendee,
            SignalEnvelope::Suspend(SuspendSignal::Demonitor { suspender: pid }),
        );
    }
    let suspenders = core::mem::replace(&mut cold.suspended_by, Vec::new_in(OriginAlloc::new()));
    for suspender in suspenders {
        let _ = dir.send_signal(
            suspender,
            SignalEnvelope::Suspend(SuspendSignal::SuspendeeGone { suspendee: pid }),
        );
    }
}

/// Gives `actor` the `seq_trace` token `token`, as a spawn hands a token to its child.
///
/// `clock` and `lastcnt` set the actor's own trace counters (the process's
/// `serial` and `lastcnt` in OTP's terms); the token keeps its carried `serial` and
/// `lastcnt` unchanged. The token's `reset_epoch` counts `reset_trace` calls on the
/// directory that stamped it: a token older than this directory's current epoch
/// is void and leaves `actor` untouched; otherwise the actor records the current
/// epoch with the token.
pub fn install_seq_token(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    clock: u64,
    lastcnt: u64,
    token: &DetachedSeqTraceToken,
) {
    let cur_ep = dir.seq_reset_epoch();
    if token.reset_epoch >= cur_ep {
        let label_w = token.label.materialize_into(&mut actor.exec.heap);
        let sender_w = token.sender.materialize_into(&mut actor.exec.heap);
        actor.hot.young_top = actor.exec.heap.young_used() as u32;
        actor.hot.young_limit = actor.exec.heap.young_alloc_limit() as u32;
        actor.hot.gates |= gate_bits::SEQ_CAUSAL;
        let cold = actor
            .exec
            .cold_suspended
            .get_or_insert_with(crate::ColdSuspendedState::new_empty);
        cold.seq_reset_epoch = cur_ep;
        cold.seq_trace_clock = clock;
        cold.seq_trace_lastcnt = lastcnt;
        dir.note_seq_token();
        cold.seq_token = Some(ActorSeqToken {
            flags: token.flags,
            label: label_w,
            serial: token.serial,
            sender: sender_w,
            lastcnt: token.lastcnt,
        });
    }
}

#[cfg(test)]
mod kernel_tests {
    use super::*;

    #[test]
    fn pid_reuse_restores_its_home_route() {
        let dir = PidSlotDirectory::new(2, 1, 2, 3);
        let (_, first, index) = dir.reserve_pid_on(1);
        let slot = dir.slot_for_pid(first).unwrap();
        slot.set_route(0, index + 1);
        dir.release_pid(first);
        let (_, next, reused) = dir.reserve_pid_on(1);
        assert_eq!(index, reused);
        assert_eq!(dir.running_scheduler(next), Some(1));
        assert_eq!(slot.route(), (1, index));
    }

    #[test]
    fn published_monitors_belong_to_one_live_process() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let other_vm = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let (_, same_pid, _) = other_vm.reserve_pid_on(0);
        assert_eq!(pid, same_pid);
        let slot = dir.slot_for_pid(pid).unwrap();
        let target = RawWord::local_pid(0, 1, 9);
        slot.publish_monitors(
            pid,
            [OriginMonitor::by_id(5, target)].into_iter(),
            [target].into_iter(),
        );
        assert_eq!(slot.held_monitors(pid).len(), 1);
        assert_eq!(slot.monitor_observers(pid), [target]);
        let other_slot = other_vm.slot_for_pid(same_pid).unwrap();
        assert!(other_slot.monitor_observers(same_pid).is_empty());

        // The slot's next process starts with none, and the old one shows none.
        dir.release_pid(pid);
        assert!(slot.monitor_observers(pid).is_empty());
        let (_, next, _) = dir.reserve_pid_on(0);
        assert!(slot.matches_live_pid(next));
        assert!(slot.held_monitors(next).is_empty());
        slot.publish_monitors(
            pid,
            core::iter::empty(),
            [RawWord::local_pid(0, 1, 8)].into_iter(),
        );
        assert!(slot.monitor_observers(next).is_empty());
        slot.publish_monitors(next, core::iter::empty(), [target].into_iter());
        slot.clear_monitors(pid);
        assert_eq!(slot.monitor_observers(next), [target]);
    }

    #[test]
    fn idle_needs_every_exit_drain_and_admission_to_finish() {
        let dir = PidSlotDirectory::new(2, 1, 2, 3);
        assert!(dir.is_idle(|| true));
        assert!(!dir.is_idle(|| false));

        dir.shards[1].note_exit_started();
        assert!(!dir.is_idle(|| true));
        dir.shards[1].note_exit_finished();
        assert!(dir.is_idle(|| true));

        dir.shards[0].post_control(crate::trace_registry::ShardControl::Profile(None));
        let mut spawns = Vec::new_in(OriginAlloc::new());
        dir.shards[0].drain_spawns(&mut spawns);
        assert_eq!(dir.shards[0].take_control().len(), 1);
        dir.shards[0].control_handled();
        assert!(!dir.is_idle(|| true), "the drain has not finished");
        dir.shards[0].finish_drain();
        assert!(dir.is_idle(|| true));

        // A process that came and went while the check ran.
        assert!(!dir.is_idle(|| {
            let (_, pid, _) = dir.reserve_pid_on(0);
            dir.release_pid(pid);
            true
        }));
    }

    struct IdleFiber;

    impl crate::homes::FiberCoroutine for IdleFiber {
        fn resume(&mut self, _ctx: &mut crate::homes::FiberCtx<'_>) -> crate::homes::FiberStep {
            unreachable!("the test never resumes it")
        }
    }

    fn fiber_home(activation_id: u64) -> crate::ExecutionHome {
        crate::ExecutionHome::RustFiber(Box::new(crate::homes::FiberHome::new_with_id(
            activation_id,
            Box::new(IdleFiber),
            None,
        )))
    }

    fn down(monitor_ref: u64, dead_pid: RawWord) -> SignalEnvelope {
        SignalEnvelope::Down {
            monitor_ref,
            dead_pid,
            named_target_atom: 0,
            reason: DetachedTerm::immediate(RawWord::atom(3)),
        }
    }

    #[test]
    fn an_accepted_down_reaches_the_fiber_that_made_the_monitor() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let (_, dead, _) = dir.reserve_pid_on(0);
        let mut actor = Actor::new_with_home(pid, crate::HomeTag::RustFiber, fiber_home(7), 64, 0);
        let mut wheel = LocalTimerWheel::new(0);
        let cold = actor.cold_mut();
        cold.caller_frames.push(crate::ParkedActivation::Native(
            crate::homes::ParkedNativeActivation {
                activation_id: 6,
                home_tag: crate::HomeTag::RustFiber,
                native: fiber_home(6),
                mfa: (0, 0, 0),
                boundary_kind: crate::BoundaryKind::Bif,
                suppress_in_beam_trace: false,
                wake_pending: false,
                catch_beam_exceptions: false,
                pending_resume: None,
            },
        ));
        cold.fiber_monitor_owners
            .extend([(70, 7), (60, 6), (71, 7), (72, 7)]);
        for monitor_ref in [70, 60, 71] {
            actor.register_outbound_monitor(monitor_ref, dead);
        }
        crate::flush_monitors(&mut actor.exec.cold_suspended, [71]);
        // 71 was flushed and 72 is no longer held.
        for monitor_ref in [70, 60, 71, 72] {
            fold_signal_into_actor(&mut actor, down(monitor_ref, dead), &dir, &mut wheel);
        }

        let accepted = |home: &crate::ExecutionHome| match home {
            crate::ExecutionHome::RustFiber(fiber) => fiber.accepted_down_refs.clone(),
            _ => panic!("a fiber home"),
        };
        assert_eq!(accepted(&actor.exec.home), [70]);
        let cold = actor.exec.cold_suspended.as_ref().unwrap();
        assert!(cold.fiber_monitor_owners.is_empty());
        // Without `beam`, `Native` is the only kind of parked activation.
        #[cfg_attr(not(feature = "beam"), allow(irrefutable_let_patterns))]
        let crate::ParkedActivation::Native(parked) = &cold.caller_frames[0] else {
            panic!("the parked fiber");
        };
        assert_eq!(accepted(&parked.native), [60]);
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 2);
    }

    /// Panics while holding `lock`, as a faulting scheduler thread would.
    fn poison_mutex<T: Send>(lock: &Mutex<T>) {
        let _ = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _held = lock.lock();
                    panic!("poisoning the lock on purpose");
                })
                .join()
        });
        assert!(lock.is_poisoned());
    }

    fn poison_rwlock<T: Send + Sync>(lock: &RwLock<T>) {
        let _ = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _held = lock.write();
                    panic!("poisoning the lock on purpose");
                })
                .join()
        });
        assert!(lock.is_poisoned());
    }

    #[test]
    fn poisoned_directory_locks_do_not_stop_names_tracer_or_process_table() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        poison_mutex(&dir.reg_names);
        poison_rwlock(&dir.system_seq_tracer);
        let shard = &dir.shards[0];
        poison_mutex(&shard.free_slots);
        poison_rwlock(&shard.slots);
        poison_mutex(&shard.dirty_slots);
        poison_mutex(&shard.doorbell.mtx);

        assert!(dir.register_name(40, pid));
        assert_eq!(dir.whereis_name(40), Some(pid));
        assert_eq!(dir.registered_name_of(pid), Some(40));
        assert_eq!(dir.export_registered_names(), [(40, pid)]);
        assert!(dir.unregister_name(40));
        dir.release_port_name(pid);
        assert_eq!(dir.set_system_seq_tracer(Some(pid)), None);
        assert_eq!(dir.get_system_seq_tracer(), Some(pid));
        shard.notify_slot_dirty(&dir.slot_for_pid(pid).unwrap(), 0);
        let mut drained = Vec::new_in(OriginAlloc::new());
        shard.drain_dirty_slots(&mut drained);
        assert_eq!(drained.as_slice(), [0]);
        shard.doorbell.park_timeout(Duration::from_millis(1));
        shard.doorbell.parked.store(true, Ordering::SeqCst);
        shard.doorbell.notify();
        let (_, second, _) = dir.reserve_pid_on(0);
        dir.release_pid(second);
        assert!(shard.process_table_bytes().1 > 0);
    }

    #[test]
    fn a_remote_down_needs_its_monitor_and_carries_its_tag() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let mut actor = Actor::new_with_home(pid, crate::HomeTag::RustFiber, fiber_home(1), 64, 0);
        let mut wheel = LocalTimerWheel::new(0);
        let alias = pack_alias_ref_id_for_pid(pid, true, false);
        let remote_down = |monitor_ref| SignalEnvelope::RemoteDown {
            monitor_ref,
            object: DetachedTerm::immediate(RawWord::small(8)),
            reason: DetachedTerm::immediate(RawWord::atom(3)),
            tag: Some(DetachedTerm::immediate(RawWord::small(9))),
        };
        // The reply that consumed an alias also ended its monitor, and 75 was removed.
        for monitor_ref in [alias, 75] {
            fold_signal_into_actor(&mut actor, remote_down(monitor_ref), &dir, &mut wheel);
        }
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 0);

        actor.register_outbound_monitor(alias, RawWord::NIL);
        fold_signal_into_actor(&mut actor, remote_down(alias), &dir, &mut wheel);
        let message = actor.exec.mailbox.entries[actor.hot.msg_head as usize];
        let heap = &actor.exec.heap;
        heap.with_turn_read(message, |read, word| {
            let element = |at| read.tuple_element_1based(word, at).unwrap().raw();
            assert_eq!(element(1), RawWord::small(9));
            assert_eq!(element(3), RawWord::atom(ATOM_PROCESS));
            assert_eq!(element(4), RawWord::small(8));
            assert_eq!(element(5), RawWord::atom(3));
        })
        .expect("the DOWN tuple");
        let cold = actor.exec.cold_suspended.as_ref().unwrap();
        assert!(cold.outbound_monitors.is_empty() && cold.monitor_tags.is_empty());
    }

    /// Folds `signal` into `actor` and returns how many messages its mailbox holds.
    fn fold_and_count(
        actor: &mut Actor,
        signal: SignalEnvelope,
        dir: &PidSlotDirectory,
        wheel: &mut LocalTimerWheel,
    ) -> usize {
        fold_signal_into_actor(actor, signal, dir, wheel);
        actor.exec.mailbox.unread_len(actor.hot.msg_head)
    }

    /// A home that registers its monitors drops the `DOWN` of one it does not
    /// hold, and every home delivers a monitor's `DOWN` once. (The homes differ
    /// only in their tag here: `fold_down` decides on the tag and the registered
    /// monitors.)
    #[test]
    fn a_duplicate_down_is_dropped_on_every_native_home() {
        for (tag, registers) in [
            (crate::HomeTag::RustFiber, true),
            (crate::HomeTag::RustThread, true),
            (crate::HomeTag::RustAsync, false),
            (crate::HomeTag::RustService, false),
        ] {
            let dir = PidSlotDirectory::new(1, 1, 2, 3);
            let (_, pid, _) = dir.reserve_pid_on(0);
            let (_, dead, _) = dir.reserve_pid_on(0);
            let mut actor = Actor::new_with_home(pid, tag, fiber_home(1), 64, 0);
            let mut wheel = LocalTimerWheel::new(0);

            // An unowned `DOWN` is a late one where monitors are registered.
            let unowned = fold_and_count(&mut actor, down(70, dead), &dir, &mut wheel);
            assert_eq!(unowned, usize::from(!registers), "{tag:?}");
            actor.register_outbound_monitor(71, dead);
            assert_eq!(
                fold_and_count(&mut actor, down(71, dead), &dir, &mut wheel),
                unowned + 1,
                "{tag:?}"
            );
            // The second and every later duplicate is dropped too.
            for _ in 0..3 {
                for monitor_ref in [70, 71] {
                    assert_eq!(
                        fold_and_count(&mut actor, down(monitor_ref, dead), &dir, &mut wheel),
                        unowned + 1,
                        "{tag:?} accepted a duplicate DOWN of {monitor_ref}"
                    );
                }
            }
        }
    }

    /// A thread's remote monitor can fail before the scheduler registers it: that
    /// `DOWN` is a message once, and neither a duplicate nor the registration that
    /// follows brings another.
    #[test]
    fn a_thread_remote_down_ahead_of_its_registration_is_accepted_once() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let mut actor = Actor::new_with_home(pid, crate::HomeTag::RustThread, fiber_home(1), 64, 0);
        let mut wheel = LocalTimerWheel::new(0);
        let remote_down = || SignalEnvelope::RemoteDown {
            monitor_ref: 70,
            object: DetachedTerm::immediate(RawWord::small(8)),
            reason: DetachedTerm::immediate(RawWord::atom(3)),
            tag: None,
        };
        // A duplicate ahead of the registration must keep the mark in place.
        assert_eq!(
            fold_and_count(&mut actor, remote_down(), &dir, &mut wheel),
            1
        );
        assert_eq!(
            fold_and_count(&mut actor, remote_down(), &dir, &mut wheel),
            1
        );
        crate::ProcessEffect::Monitor {
            target: RawWord::NIL,
            monitor_ref: 70,
        }
        .record(&mut actor.exec.links, &mut actor.exec.cold_suspended);
        assert!(actor.cold_mut().outbound_monitors.is_empty());
        assert_eq!(
            fold_and_count(&mut actor, remote_down(), &dir, &mut wheel),
            1
        );
    }

    /// A `TraceClean` that outlived its round only acknowledges; one of the
    /// current round also drops the round's sessions from the process.
    #[test]
    fn a_trace_clean_of_a_finished_round_still_acknowledges() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let (_, cleaner, _) = dir.reserve_pid_on(0);
        let mut actor = Actor::new_with_home(pid, crate::HomeTag::RustFiber, fiber_home(1), 64, 0);
        let mut wheel = LocalTimerWheel::new(0);
        let acks = |dir: &PidSlotDirectory| {
            let mut inbox = Vec::new_in(OriginAlloc::new());
            dir.slot_for_pid(cleaner).unwrap().drain_into(&mut inbox);
            inbox.len()
        };
        let stale = {
            let mut registry = dir.trace_registry.lock().unwrap();
            registry.cleaner_wait = vec![7];
            registry.next_cleaner_round();
            let stale = registry.cleaner_round;
            registry.next_cleaner_round();
            stale
        };
        for round in [stale, stale + 1] {
            fold_signal_into_actor(
                &mut actor,
                SignalEnvelope::TraceClean { cleaner, round },
                &dir,
                &mut wheel,
            );
            assert_eq!(acks(&dir), 1);
        }
    }

    /// A message shaped like a `'DOWN'` neither ends the fiber's monitor nor counts as its
    /// notice.
    #[test]
    fn a_forged_down_message_leaves_the_fiber_monitor_in_place() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let (_, dead, _) = dir.reserve_pid_on(0);
        let mut actor = Actor::new_with_home(pid, crate::HomeTag::RustFiber, fiber_home(7), 64, 0);
        let mut wheel = LocalTimerWheel::new(0);
        actor.cold_mut().fiber_monitor_owners.push((70, 7));
        actor.register_outbound_monitor(70, dead);
        let accepted = |actor: &Actor| match &actor.exec.home {
            crate::ExecutionHome::RustFiber(fiber) => fiber.accepted_down_refs.clone(),
            _ => panic!("a fiber home"),
        };

        let mut heap = RegionOwner::with_capacity(32, 0);
        let monitor_ref = alloc_local_ref_on_owner(&mut heap, 70);
        let down = heap
            .try_alloc_tuple(&[
                RawWord::atom(dreamvm_core_word::ATOM_DOWN),
                monitor_ref,
                RawWord::atom(ATOM_PROCESS),
                dead,
                RawWord::atom(3),
            ])
            .expect("room");
        let forged = SignalEnvelope::Message {
            from: dead,
            payload: DetachedTerm::from_owner(&mut heap, down),
        };
        fold_signal_into_actor(&mut actor, forged, &dir, &mut wheel);
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 1);
        assert!(accepted(&actor).is_empty());

        fold_signal_into_actor(&mut actor, self::down(70, dead), &dir, &mut wheel);
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 2);
        assert_eq!(accepted(&actor), [70]);
    }

    #[test]
    fn a_remote_down_ends_the_call_waiting_on_its_monitor() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let mut actor = Actor::new_with_home(pid, crate::HomeTag::RustFiber, fiber_home(7), 64, 0);
        let mut wheel = LocalTimerWheel::new(0);
        actor.register_outbound_monitor(70, RawWord::NIL);
        actor
            .cold_mut()
            .call_waits
            .push(crate::homes::CallWaitEntry {
                seq: 0,
                atom_alias: 0,
                alias_ref: 69,
                mon_ref: 70,
                target_pid: RawWord::NIL,
                activation_id: 7,
                timer_token: crate::TimerToken::NONE,
                sink: crate::homes::CallWaitSink::Fiber { activation_id: 7 },
            });
        let down = SignalEnvelope::RemoteDown {
            monitor_ref: 70,
            object: DetachedTerm::immediate(RawWord::small(8)),
            reason: DetachedTerm::immediate(RawWord::atom(3)),
            tag: None,
        };
        fold_signal_into_actor(&mut actor, down, &dir, &mut wheel);
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 0);
        let cold = actor.exec.cold_suspended.as_ref().unwrap();
        assert!(cold.call_waits.is_empty() && cold.outbound_monitors.is_empty());
    }

    #[test]
    fn an_exited_process_leaves_no_monitor_snapshot_in_its_slot() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let slot = dir.slot_for_pid(pid).unwrap();
        let held = [crate::OriginMonitor::by_id(70, RawWord::NIL)];
        slot.publish_monitors(pid, held.into_iter(), [pid].into_iter());
        assert!(slot.monitor_snapshot.lock().unwrap().is_some());
        dir.release_pid(pid);
        assert!(slot.monitor_snapshot.lock().unwrap().is_none());
        // A publication that comes after the exit stores nothing either.
        slot.publish_monitors(pid, held.into_iter(), [pid].into_iter());
        assert!(slot.monitor_snapshot.lock().unwrap().is_none());
    }

    #[test]
    fn native_sample_rejects_a_reused_slot_handle() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let slot = dir.slot_for_pid(pid).unwrap();
        let (_, generation, _) = pid.as_pid().unwrap();
        dir.release_pid(pid);
        let (_, replacement, _) = dir.reserve_pid_on(0);
        slot.proc_flags_bits.store(
            pack_proc_flags(
                false,
                false,
                Some((NativeKind::RustFiber, NativePending::None)),
            ),
            Ordering::Release,
        );

        assert!(slot.sample_native(pid, generation).is_none());
        assert_eq!(
            dir.native_process(replacement).unwrap().kind,
            NativeKind::RustFiber
        );
    }

    #[test]
    fn crash_gate_tracks_pruning_and_recording() {
        use crate::observability::RecentlyCrashedSet;

        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let old = crate::RecentCrashKey::RegisteredName(10);
        let new = crate::RecentCrashKey::RegisteredName(20);
        dir.record_abnormal_crash(old, 1);
        assert!(dir.should_auto_arm_shadow(old, 1));
        let now = 2 + RecentlyCrashedSet::DEFAULT_WINDOW_NS;
        assert!(!dir.should_auto_arm_shadow(old, now));
        assert!(!dir.any_recent_crash.load(Ordering::Relaxed));
        dir.record_abnormal_crash(new, now);
        assert!(!dir.should_auto_arm_shadow(old, now));
        assert!(dir.should_auto_arm_shadow(new, now));
    }

    #[test]
    fn scheduler_changes_scale_and_validate_dirty_capacity() {
        let dir = PidSlotDirectory::new(4, 1, 2, 3);
        assert_eq!(dir.set_dirty_cpu_schedulers_online(3), Some(4));
        assert_eq!(dir.set_online_schedulers(2), 4);
        assert_eq!(dir.dirty_cpu_schedulers_online(), 1);
        assert_eq!(dir.set_dirty_cpu_schedulers_online(3), None);
        assert_eq!(dir.set_dirty_cpu_schedulers_online(2), Some(1));
        assert_eq!(dir.set_online_schedulers(4), 2);
        assert_eq!(dir.dirty_cpu_schedulers_online(), 4);
    }

    #[test]
    fn accounting_reset_clears_completed_intervals() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let stats = &dir.shards[0].stats;
        let interval = Duration::from_nanos(9);
        let pid = RawWord::local_pid(0, 1, 0);
        assert!(!dir.set_scheduler_wall_time(pid, true));
        stats.end_turn(1, 0, Some(interval));
        assert!(dir.set_scheduler_wall_time(pid, false));
        assert!(!dir.set_scheduler_wall_time(pid, true));
        assert_eq!(stats.busy_ns(), 0);
        stats.end_turn(1, 0, Some(interval));
        assert_eq!(stats.busy_ns(), 9);

        stats.record_sleep(interval);
        assert!(!dir.reset_microstate_accounting());
        stats.record_sleep(interval);
        assert_eq!(stats.msacc_ns(), (0, 0, 9));
    }

    #[test]
    fn concurrent_accounting_increments_preserve_both_publications() {
        let ns = AtomicU64::new(0);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    for _ in 0..50_000 {
                        add_ns(&ns, 1);
                    }
                });
            }
        });
        assert_eq!(ns.load(Ordering::Relaxed), 100_000);
    }

    #[test]
    fn detach_rejects_fields_past_the_owner_extent() {
        let mut owner = RegionOwner::with_capacity(16, 16);
        let idx = owner.alloc_young(1);
        owner.young[idx] = RawWord::tuple_header(1);
        owner.young[idx + 1] = RawWord::small(7);
        let truncated = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        let unallocated = RawWord::direct(TAG_CONS, SPACE_OLD, 0);
        for word in [truncated, unallocated] {
            assert!(matches!(
                DetachedTerm::try_from_owner(&mut owner, word),
                Err(MalformedTerm)
            ));
        }
    }

    #[test]
    fn failed_detach_skips_queued_binary_copy() {
        let mut owner = RegionOwner::with_capacity(16, 0);
        let bytes = b"writable binary";
        let bin_id = owner
            .bins
            .alloc_writable(dreamvm_core_heap::region::alloc_tracked_bin_vec(bytes, 8));
        let idx = owner.alloc_young(5);
        let binary = RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
        owner.young[idx] = RawWord::refc_bin_header(bytes.len());
        owner.young[idx + 1] = RawWord(u64::from(bin_id));
        owner.young[idx + 2] = RawWord::tuple_header(2);
        owner.young[idx + 3] = binary;
        owner.young[idx + 4] = RawWord::overflow_ref(TAG_CONS, 0);
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx + 2);

        assert!(matches!(
            DetachedTerm::try_from_owner(&mut owner, tuple),
            Err(MalformedTerm)
        ));
        assert!(owner.bins.is_writable(bin_id));
        assert_eq!(
            owner.bins.get_slice(bin_id, bytes.len()),
            Some(bytes.as_slice())
        );
    }

    /// `{T, T}` nested `depth` times around `[]`: `3 * depth` words on the heap,
    /// `3 * (2^depth - 1)` once every reference gets its own copy.
    fn shared_pairs(owner: &mut RegionOwner, depth: usize) -> RawWord {
        let mut term = RawWord::nil();
        for _ in 0..depth {
            let idx = owner.alloc_young(3);
            owner.young[idx] = RawWord::tuple_header(2);
            owner.young[idx + 1] = term;
            owner.young[idx + 2] = term;
            term = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        }
        term
    }

    #[test]
    fn budgeted_detach_stops_at_its_word_budget() {
        let mut owner = RegionOwner::with_capacity(256, 0);
        let five = shared_pairs(&mut owner, 5);
        let expanded = 3 * 31;
        let fits = DetachedTerm::from_owner_within(&mut owner, five, expanded).expect("fits");
        assert_eq!(fits.heap_words(), expanded);
        assert_eq!(
            DetachedTerm::from_owner_within(&mut owner, five, expanded - 1).map(|_| ()),
            Err(TermTooLarge)
        );

        // Refusing a term of 2^60 references copies only about the budget.
        let sixty = shared_pairs(&mut owner, 60);
        assert_eq!(
            DetachedTerm::from_owner_within(&mut owner, sixty, 4096).map(|_| ()),
            Err(TermTooLarge)
        );
    }

    #[test]
    fn budgeted_detach_counts_reserved_slab_words_with_binary_prefixes() {
        // A 16-element tuple (17 words) grows the slab to 32 reserved words; its
        // last element is a 168-byte prefix of a writable binary (2 header words
        // and a 21-word copy). All 40 words fit only if the slab gives back the
        // 13 words it reserved but did not use.
        let mut owner = RegionOwner::with_capacity(32, 0);
        let bytes = [7u8; 256];
        let bin_id = owner
            .bins
            .alloc_writable(dreamvm_core_heap::region::alloc_tracked_bin_vec(&bytes, 0));
        let idx = owner.alloc_young(19);
        let binary = RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
        owner.young[idx] = RawWord::refc_bin_header(168);
        owner.young[idx + 1] = RawWord(u64::from(bin_id));
        owner.young[idx + 2] = RawWord::tuple_header(16);
        owner.young[idx + 3..idx + 18].fill(RawWord::small(1));
        owner.young[idx + 18] = binary;
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx + 2);

        let DetachedTerm::Slab(slab) =
            DetachedTerm::from_owner_within(&mut owner, tuple, 40).expect("fits")
        else {
            panic!("a binary detaches into a slab");
        };
        assert_eq!(slab.words.len(), 19);
        assert!(
            slab.words.capacity() + 21 <= 40,
            "{} reserved slab words and a 21-word prefix pass the 40-word budget",
            slab.words.capacity()
        );
    }

    #[test]
    fn budgeted_detach_counts_the_binary_prefixes_it_copies() {
        // Ten references to a 100-byte prefix of a 256-byte writable binary: each
        // copies the prefix, 13 words, on top of the 11-word tuple and the ten
        // 2-word binary headers.
        let mut owner = RegionOwner::with_capacity(32, 0);
        let bytes = [7u8; 256];
        let bin_id = owner
            .bins
            .alloc_writable(dreamvm_core_heap::region::alloc_tracked_bin_vec(&bytes, 0));
        let idx = owner.alloc_young(13);
        let binary = RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
        owner.young[idx] = RawWord::refc_bin_header(100);
        owner.young[idx + 1] = RawWord(u64::from(bin_id));
        owner.young[idx + 2] = RawWord::tuple_header(10);
        owner.young[idx + 3..idx + 13].fill(binary);
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx + 2);
        let needed = 11 + 10 * 2 + 10 * 13;
        assert_eq!(
            DetachedTerm::from_owner_within(&mut owner, tuple, needed - 1).map(|_| ()),
            Err(TermTooLarge)
        );
        let fits = DetachedTerm::from_owner_within(&mut owner, tuple, needed).expect("fits");
        assert_eq!(fits.heap_words(), 31);
    }

    #[test]
    fn exported_binaries_copy_each_buffer_once() {
        let mut owner = RegionOwner::with_capacity(16, 0);
        let bytes = [7u8; 256];
        let bin_id = owner
            .bins
            .alloc_writable(dreamvm_core_heap::region::alloc_tracked_bin_vec(&bytes, 0));
        let idx = owner.alloc_young(5);
        let binary = RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx);
        owner.young[idx] = RawWord::refc_bin_header(bytes.len());
        owner.young[idx + 1] = RawWord(u64::from(bin_id));
        owner.young[idx + 2] = RawWord::tuple_header(2);
        owner.young[idx + 3] = binary;
        owner.young[idx + 4] = binary;
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx + 2);

        let DetachedTerm::Slab(slab) = DetachedTerm::from_owner(&mut owner, tuple) else {
            panic!("a binary detaches into a slab");
        };
        let DetachedTerm::Slab(own) = DetachedTerm::Slab(slab.clone()).with_own_binaries() else {
            panic!("an export keeps its slab");
        };
        assert_eq!(own.shared_bins.len(), 2);
        assert!(Arc::ptr_eq(&own.shared_bins[0], &own.shared_bins[1]));
        assert!(!Arc::ptr_eq(&own.shared_bins[0], &slab.shared_bins[0]));
        let own_bytes: &[u8] = (*own.shared_bins[0]).as_ref();
        assert_eq!(own_bytes, bytes.as_slice());
    }

    #[test]
    fn old_statistics_samples_do_not_rewind_deltas() {
        let stats = VmStatistics::new();
        for read in [VmStatistics::runtime_ms, VmStatistics::reductions] {
            assert_eq!(read(&stats, 10), (10, 10));
            assert_eq!(read(&stats, 7), (7, 0));
            assert_eq!(read(&stats, 11), (11, 1));
        }
    }

    #[test]
    fn pid_release_requires_the_current_reservation() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, first, index) = dir.reserve_pid_on(0);
        let _ = dir.begin_exit(first);
        dir.release_pid(first);
        dir.release_pid(first);
        assert_eq!(dir.live_actors.load(Ordering::Relaxed), 0);
        let (_, next, reused) = dir.reserve_pid_on(0);
        assert_eq!(index, reused);
        assert_ne!(first, next);
        dir.release_pid(first);
        dir.release_pid(RawWord::local_pid(0, 1, 100));
        assert!(dir.is_alive(next));
        assert_eq!(dir.live_actors.load(Ordering::Relaxed), 1);
        let (_, _, other) = dir.reserve_pid_on(0);
        assert_ne!(other, reused);
    }

    #[test]
    fn stale_link_requests_to_an_exited_process_get_one_noproc_exit_until_unlinked() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, exiting, _) = dir.reserve_pid_on(0);
        let (_, linker, _) = dir.reserve_pid_on(0);
        let (_, other, _) = dir.reserve_pid_on(0);
        let mut residual = Vec::new_in(OriginAlloc::new());
        // `linker` links twice back to back, then unlinks and links again; `other` links once.
        residual.push(SignalEnvelope::Link { from: linker });
        residual.push(SignalEnvelope::Link { from: linker });
        residual.push(SignalEnvelope::Link { from: other });
        residual.push(SignalEnvelope::Unlink {
            from: linker,
            unlink_id: 0,
        });
        residual.push(SignalEnvelope::Link { from: linker });
        dir.answer_signals_after_exit(exiting, residual);

        let noproc_exits = |pid: RawWord| {
            let mut inbox = Vec::new_in(OriginAlloc::new());
            dir.slot_for_pid(pid).unwrap().drain_into(&mut inbox);
            assert!(inbox.iter().all(|sig| matches!(
                sig,
                SignalEnvelope::Exit {
                    from,
                    linked: true,
                    ..
                } if *from == exiting
            )));
            inbox.len()
        };
        assert_eq!(noproc_exits(linker), 2);
        assert_eq!(noproc_exits(other), 1);
    }

    /// The `{Tag, Result}` message a signal left in `pid`'s inbox, with its tag word.
    #[cfg(feature = "beam")]
    fn tagged_reply(dir: &PidSlotDirectory, pid: RawWord) -> Option<(RawWord, RawWord)> {
        let mut inbox = Vec::new_in(OriginAlloc::new());
        dir.slot_for_pid(pid).unwrap().drain_into(&mut inbox);
        inbox.into_iter().find_map(|sig| match sig {
            SignalEnvelope::Message { payload, .. } => {
                let mut scratch = RegionOwner::with_capacity(16, 0);
                let tuple = payload.materialize_into(&mut scratch);
                let at = tuple.ptr_index();
                Some((scratch.young[at + 1], scratch.young[at + 2]))
            }
            _ => None,
        })
    }

    #[test]
    #[cfg(feature = "beam")]
    fn a_group_leader_request_answers_once_the_target_applied_it() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, target, _) = dir.reserve_pid_on(0);
        let (_, requester, _) = dir.reserve_pid_on(0);
        let (_, leader, _) = dir.reserve_pid_on(0);
        let mut wheel = crate::LocalTimerWheel::new(0);
        let code = Arc::new(dreamvm_core_code::CodeModule::new(1, &[], [], &[], 0));
        let mut actor = Actor::new_beam(target, code, 16, 0);
        let tag = DetachedTerm::immediate(RawWord::small(7));
        let request = || SignalEnvelope::GroupLeaderRequest {
            leader: DetachedTerm::immediate(leader),
            requester,
            tag: tag.clone(),
        };

        assert!(
            tagged_reply(&dir, requester).is_none(),
            "nothing answered yet"
        );
        fold_signal_into_actor(&mut actor, request(), &dir, &mut wheel);
        assert_eq!(actor.exec.heap.group_leader_opt(), Some(leader));
        assert_eq!(
            tagged_reply(&dir, requester),
            Some((
                RawWord::small(7),
                RawWord::atom(dreamvm_core_word::ATOM_TRUE)
            )),
            "the acknowledgement follows the update"
        );

        // A target that exits first answers `badarg`, as `erts_set_group_leader` refuses
        // an exiting process.
        dir.answer_signals_after_exit(target, {
            let mut residual = Vec::new_in(OriginAlloc::new());
            residual.push(request());
            residual
        });
        assert_eq!(
            tagged_reply(&dir, requester),
            Some((RawWord::small(7), RawWord::atom(ATOM_BADARG)))
        );
    }

    #[test]
    #[cfg(feature = "beam")]
    fn a_suspend_hold_turns_active_once_the_suspendee_applied_it() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, suspender, _) = dir.reserve_pid_on(0);
        let (_, suspendee, _) = dir.reserve_pid_on(0);
        let mut wheel = crate::LocalTimerWheel::new(0);
        let code = Arc::new(dreamvm_core_code::CodeModule::new(1, &[], [], &[], 0));
        let mut holder = Actor::new_beam(suspender, Arc::clone(&code), 16, 0);
        let mut held = Actor::new_beam(suspendee, code, 16, 0);
        // The suspender's own bookkeeping counts the hold as pending.
        holder
            .exec
            .cold_suspended
            .get_or_insert_with(crate::ColdSuspendedState::new_empty)
            .suspendees
            .push((suspendee, 2));

        fold_signal_into_actor(
            &mut held,
            SignalEnvelope::Suspend(SuspendSignal::Monitor { suspender }),
            &dir,
            &mut wheel,
        );
        let mut inbox = Vec::new_in(OriginAlloc::new());
        dir.slot_for_pid(suspender).unwrap().drain_into(&mut inbox);
        let reports = inbox
            .into_iter()
            .filter_map(|sig| match sig {
                SignalEnvelope::Suspend(report @ SuspendSignal::Active { .. }) => Some(report),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(reports.len(), 1, "the applied hold is reported back");

        let holds = |actor: &Actor| actor.exec.cold_suspended.as_ref().unwrap().suspendees[0].1;
        assert_eq!(
            holds(&holder),
            2,
            "the hold is pending until it is reported"
        );
        for report in reports {
            fold_signal_into_actor(
                &mut holder,
                SignalEnvelope::Suspend(report),
                &dir,
                &mut wheel,
            );
        }
        assert_eq!(
            holds(&holder),
            2 | SUSPEND_HOLD_ACTIVE,
            "the count survives and the hold is active"
        );
    }

    #[test]
    fn pid_release_returns_only_its_own_quota_charge() {
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };

        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_processes: 1,
            ..IsolateMemoryQuota::default()
        });
        let (_, checked, _) =
            with_isolate_quota(Some(&quota), || dir.try_reserve_pid_on(0).unwrap());
        let (_, internal, _) = dir.reserve_pid_on(0);
        with_isolate_quota(Some(&quota), || dir.release_pid(internal));
        assert!(with_isolate_quota(Some(&quota), || dir.try_reserve_pid_on(0)).is_none());
        dir.release_pid(checked);
        assert!(with_isolate_quota(Some(&quota), || dir.try_reserve_pid_on(0)).is_some());
    }

    #[test]
    fn repeated_timer_pause_preserves_parked_timers() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        dir.schedule_bif_timer(11, 15, false, pid, DetachedTerm::immediate(RawWord::nil()));
        dir.pause_bif_timers(pid);
        dir.schedule_bif_timer(12, 20, false, pid, DetachedTerm::immediate(RawWord::nil()));
        dir.pause_bif_timers(pid);

        assert_eq!(dir.advance_bif_timers_to(30), 0);
        dir.resume_bif_timers(pid);
        assert_eq!(dir.earliest_bif_timer_deadline(), Some(45));
        assert_eq!(dir.advance_bif_timers_to(45), 1);
        assert_eq!(dir.advance_bif_timers_to(50), 1);
    }

    #[test]
    fn exit_cancels_the_bif_timers_addressed_to_the_pid() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let nil = || DetachedTerm::immediate(RawWord::nil());
        let (_, exiting, _) = dir.reserve_pid_on(0);
        let (_, native, _) = dir.reserve_pid_on(0);
        let (_, other, _) = dir.reserve_pid_on(0);
        dir.schedule_bif_timer(1, 10, false, exiting, nil());
        dir.schedule_bif_timer(2, 20, false, exiting, nil());
        dir.schedule_bif_timer(3, 15, false, native, nil());
        dir.schedule_bif_timer(4, 40, false, other, nil());
        dir.schedule_bif_timer(5, 30, false, RawWord::atom(7), nil());
        dir.pause_bif_timers(native);
        dir.schedule_bif_timer(6, 25, false, native, nil());
        assert_eq!(dir.earliest_bif_timer_deadline(), Some(10));

        // A BEAM exit ends liveness first; a native process may only release its pid.
        let _ = dir.begin_exit(exiting);
        dir.release_pid(native);
        assert_eq!(dir.read_bif_timer(1), None);
        assert_eq!(dir.read_bif_timer(2), None);
        assert_eq!(dir.read_bif_timer(4), Some(40));
        assert_eq!(dir.read_bif_timer(5), Some(30));
        assert_eq!(dir.earliest_bif_timer_deadline(), Some(30));

        // A dead pid never arms a timer, nor does a reused slot inherit one.
        dir.release_pid(exiting);
        dir.schedule_bif_timer(7, 5, false, exiting, nil());
        assert_eq!(dir.read_bif_timer(7), None);
        let (_, reused, _) = dir.reserve_pid_on(0);
        dir.schedule_bif_timer(8, 50, false, reused, nil());
        assert_eq!(dir.read_bif_timer(8), Some(50));
        assert_eq!(dir.cancel_bif_timer(4), Some(40));
        assert_eq!(dir.advance_bif_timers_to(100), 2);
        assert_eq!(dir.earliest_bif_timer_deadline(), None);
    }

    #[test]
    fn replacing_the_first_bif_timer_updates_the_deadline_hint() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let message = DetachedTerm::immediate(RawWord::nil());
        dir.schedule_bif_timer(5, 10, false, pid, message.clone());
        dir.schedule_bif_timer(5, 30, false, pid, message);
        assert_eq!(dir.earliest_bif_timer_deadline(), Some(30));
    }

    #[test]
    fn registry_port_liveness_runs_without_the_registry_lock() {
        struct Hooks(std::sync::Weak<PidSlotDirectory>);

        impl CoreSubsystemHooks for Hooks {
            fn is_port_alive(&self, _port: RawWord) -> bool {
                let dir = self.0.upgrade().unwrap();
                assert!(dir.reg_names.try_lock().is_ok());
                true
            }
        }

        let dir = Arc::new(PidSlotDirectory::new(1, 1, 2, 3));
        dir.set_subsystems(Some(Arc::new(Hooks(Arc::downgrade(&dir)))));
        let port = RawWord::port(7, 0);
        assert!(dir.register_name(10, port));
        assert!(!dir.register_name(11, port));
        let (_, pid, _) = dir.reserve_pid_on(0);
        assert!(!dir.register_name(10, pid));
        assert_eq!(dir.registered_names(), vec![10]);
        assert!(dir.unregister_name(10));
    }

    #[test]
    fn standalone_distribution_reports_noconnect_when_requested() {
        struct Standalone;
        impl CoreSubsystemHooks for Standalone {}

        let hooks = Standalone;
        let atoms = AtomTable::with_bootstrap();
        let mut heap = RegionOwner::with_capacity(8, 0);
        let caller = RawWord::local_pid(0, 1, 0);
        let message = RawWord::atom(ATOM_NORMAL);
        let node = atoms.intern("other@invalid");
        for (noconnect, nosuspend, expected) in [
            (true, false, "noconnect"),
            (true, true, "noconnect"),
            (false, true, "ok"),
        ] {
            let mut send = |hooks: &dyn CoreSubsystemHooks| {
                [
                    hooks.dist_send_remote_reg(
                        caller,
                        ATOM_NORMAL,
                        node,
                        message,
                        noconnect,
                        nosuspend,
                        None,
                        &mut heap,
                        &atoms,
                    ),
                    hooks.dist_send_remote_pid(
                        caller,
                        RawWord::nil(),
                        message,
                        noconnect,
                        nosuspend,
                        None,
                        &mut heap,
                        &atoms,
                    ),
                    hooks.dist_send_remote_alias(
                        caller,
                        RawWord::nil(),
                        message,
                        noconnect,
                        nosuspend,
                        None,
                        &mut heap,
                        &atoms,
                    ),
                ]
            };
            assert_eq!(send(&hooks), [Ok(expected); 3]);
        }
    }

    #[test]
    fn replaced_subsystem_drops_after_publication() {
        struct Hooks(std::sync::Weak<PidSlotDirectory>);
        struct Replacement;

        impl CoreSubsystemHooks for Hooks {}
        impl CoreSubsystemHooks for Replacement {}

        impl Drop for Hooks {
            fn drop(&mut self) {
                let dir = self.0.upgrade().unwrap();
                assert!(dir.subsystems.try_read().is_ok());
                assert_eq!(dir.subsystems_epoch(), 2);
                assert!(dir.subsystems().is_some());
            }
        }

        let dir = Arc::new(PidSlotDirectory::new(1, 1, 2, 3));
        dir.set_subsystems(Some(Arc::new(Hooks(Arc::downgrade(&dir)))));
        dir.set_subsystems(Some(Arc::new(Replacement)));
        assert!(dir.subsystems().is_some());
    }
}

#[cfg(test)]
mod message_copy_tests {
    use dreamvm_core_heap::literal_pool::LiteralPool;
    use dreamvm_core_word::{SPACE_LITERAL, SPACE_YOUNG, TAG_TUPLE};

    use super::*;

    /// A message `{Lit}` sharing the literal tuple `Lit = {1, 2, 3}` of a block whose
    /// area its sender's pool then starts to release, before the message is delivered.
    fn message_naming_a_released_literal() -> (LiteralPool, DetachedTerm) {
        let pool = LiteralPool::new();
        let block = pool.insert(4, Arc::from([]), |_, words| {
            words[0] = RawWord::tuple_header(3);
            for (i, word) in words[1..].iter_mut().enumerate() {
                *word = RawWord::small(i as i64 + 1);
            }
        });
        let mut sender = RegionOwner::with_literals(2, 0, pool.covering(block.version));
        sender.young[0] = RawWord::tuple_header(1);
        sender.young[1] = RawWord::direct(TAG_TUPLE, SPACE_LITERAL, block.base);
        sender.young_top = 2;
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0);
        let message = DetachedTerm::from_owner_sharing_literals(&mut sender, tuple);
        pool.retire(block.base);
        assert!(pool.switch_area());
        (pool, message)
    }

    #[test]
    fn a_rescued_literal_is_part_of_the_message() {
        let (_pool, message) = message_naming_a_released_literal();
        assert_eq!(message.heap_words(), 2);
        let mut receiver = RegionOwner::with_capacity(2, 0);
        let root = message.materialize_message(&mut receiver);
        assert_eq!(receiver.young_top, 2 + 4);
        let field = receiver.young[root.ptr_index() + 1];
        assert_eq!(field.ptr_space(), SPACE_YOUNG, "the literal was copied");

        let (_pool, message) = message_naming_a_released_literal();
        let mut receiver = RegionOwner::with_capacity(7, 0);
        let root = message.materialize_message(&mut receiver);
        assert_eq!(receiver.young_top, 2 + 4);
        assert_eq!(
            receiver.young[root.ptr_index() + 1].ptr_space(),
            SPACE_YOUNG
        );
    }

    #[test]
    fn a_rescued_literal_materializes_into_receiver() {
        let (_pool, message) = message_naming_a_released_literal();
        let mut receiver = RegionOwner::with_capacity(2, 0);
        let root = message.materialize_into(&mut receiver);
        assert_eq!(receiver.young_top, 2 + 4);
        assert_eq!(
            receiver.young[root.ptr_index() + 1].ptr_space(),
            SPACE_YOUNG
        );
    }

    #[test]
    fn a_message_sharing_the_active_area_keeps_its_carriers() {
        use dreamvm_core_heap::cold_resources::cold_handle_header;
        use dreamvm_core_word::TAG_BOXED;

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
        let mut sender = RegionOwner::with_literals(2, 0, pool.covering(block.version));
        pool.retire(block.base);
        assert!(pool.switch_area());
        // The sender has not copied out of the area yet, but has run a turn since the
        // switch, so its snapshot leaves the carriers to the pool.
        sender.refresh_literals(&pool);
        sender.young[0] = RawWord::tuple_header(1);
        sender.young[1] = RawWord::direct(TAG_BOXED, SPACE_LITERAL, block.base);
        sender.young_top = 2;
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0);
        let message = DetachedTerm::from_owner_sharing_literals(&mut sender, tuple);
        drop(sender);

        // Every process answers and the area is freed before the message arrives.
        assert!(!pool.switch_area());
        assert_eq!(resources.live_count(), 1, "the message keeps the handle");
        let mut receiver = RegionOwner::with_capacity(8, 0);
        let root = message.materialize_message(&mut receiver);
        let handle = receiver.young[root.ptr_index() + 1];
        assert_eq!(handle.ptr_space(), SPACE_YOUNG, "the literal was copied");
        assert!(receiver.cold.contains(id.slot_idx, id.generation));
        assert_eq!(resources.live_count(), 1);
        drop(receiver);
        assert_eq!(resources.live_count(), 0);
    }

    #[test]
    fn a_native_process_answering_the_collector_keeps_only_its_copies() {
        use dreamvm_core_heap::cold_resources::cold_handle_header;
        use dreamvm_core_word::{SPACE_OLD, TAG_BOXED};

        struct Idle;
        impl crate::AsyncActorBody for Idle {
            fn poll_turn(&mut self, _ctx: &mut crate::AsyncTurnCtx<'_>) -> crate::AsyncPoll {
                crate::AsyncPoll::WaitRecv
            }
        }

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
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let (_, requester, _) = dir.reserve_pid_on(0);
        let mut wheel = crate::LocalTimerWheel::new(0);
        let mut actor = crate::Actor::new_rust_async(pid, Box::new(Idle), 16, 16);
        actor.exec.heap.set_literals(pool.covering(block.version));
        let handle = RawWord::direct(TAG_BOXED, SPACE_LITERAL, block.base);
        actor
            .exec
            .heap
            .process_dict_vec_mut()
            .push((RawWord::small(1), handle));

        pool.retire(block.base);
        assert!(pool.switch_area());
        let ok = || DetachedTerm::immediate(RawWord::atom(0));
        let request = CopyLiteralsRequest {
            replies: CopyLiteralsReplies {
                ok: ok(),
                need_gc: ok(),
                check_gc: ok(),
            },
            area: pool.active_area(),
            old_block_words: 64,
        };
        let _ = fold_signal_into_actor(
            &mut actor,
            SignalEnvelope::CopyLiterals {
                requester,
                phase: CopyLiteralsPhase::Init,
                request: Box::new(request),
            },
            &dir,
            &mut wheel,
        );
        assert!(!pool.switch_area());

        let copied = actor.exec.heap.process_dict_slice()[0].1;
        assert_eq!(
            copied.ptr_space(),
            SPACE_OLD,
            "the dictionary copied the handle"
        );
        assert_eq!(resources.live_count(), 1, "its copy keeps the resource");
        let _ = actor.exec.heap.take_process_dict();
        actor.exec.heap.collect_full(&mut [], None, false);
        assert_eq!(
            resources.live_count(),
            0,
            "the process's literal snapshot keeps nothing of the freed area"
        );
    }

    #[test]
    fn nested_four_word_terms_detach_inline_and_rebase() {
        let mut sender = RegionOwner::with_capacity(32, 0);
        let ref_id = alloc_kernel_ref_id();
        let r = alloc_local_ref_on_owner(&mut sender, ref_id);
        let idx = sender.alloc_young(2);
        sender.young[idx] = RawWord::tuple_header(1);
        sender.young[idx + 1] = r;
        let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);

        let det = DetachedTerm::from_owner(&mut sender, tup);
        assert!(matches!(det, DetachedTerm::InlineWords { len: 4, .. }));

        let mut receiver = RegionOwner::with_capacity(16, 0);
        // Offset young_top so rebasing must add a non-zero base.
        let _ = receiver.alloc_young(3);
        let mat = det.materialize_message(&mut receiver);
        assert_eq!(mat.tag(), TAG_TUPLE);
        let inner = receiver.young[mat.ptr_index() + 1];
        assert_eq!(read_local_ref_id(&receiver, inner), Some(ref_id));
    }

    #[test]
    fn long_list_copies_to_a_slab_and_materializes_in_order() {
        let mut sender = RegionOwner::with_capacity(8192, 0);
        let mut list = RawWord::nil();
        for i in (0..2000i64).rev() {
            let idx = sender.alloc_young(2);
            sender.young[idx] = RawWord::small(i);
            sender.young[idx + 1] = list;
            list = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
        }
        let det = DetachedTerm::from_owner_sharing_literals(&mut sender, list);
        assert!(matches!(det, DetachedTerm::Slab(_)));
        assert_eq!(det.heap_words(), 4000);
        let mut receiver = RegionOwner::with_capacity(16, 0);
        let mut cur = det.materialize_message(&mut receiver);
        for expected in 0..2000i64 {
            assert_eq!(cur.tag(), TAG_CONS);
            let h = receiver.young[cur.ptr_index()];
            assert_eq!(h.as_small(), Some(expected));
            cur = receiver.young[cur.ptr_index() + 1];
        }
        assert_eq!(cur, RawWord::nil());
    }

    #[test]
    fn boxed_closure_with_boxed_free_vars_detaches_and_rejects_overflow() {
        let mut sender = RegionOwner::with_capacity(64, 0);
        let tup_idx = sender.alloc_young(3);
        sender.young[tup_idx] = RawWord::tuple_header(2);
        sender.young[tup_idx + 1] = RawWord::small(11);
        sender.young[tup_idx + 2] = RawWord::small(22);
        let boxed_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, tup_idx);

        // 5-word closure (`hdr`, `target`, `boxed_tup`, `77`, `88`): too large to inline.
        let closure_flags = dreamvm_core_word::CLOSURE_FLAG_HAS_MOD_ID;
        let closure_packed = (1u64 << 32) | 7u64;
        let c_idx = sender.alloc_young(5);
        sender.young[c_idx] = RawWord::closure_header(3, closure_flags);
        sender.young[c_idx + 1] = RawWord(closure_packed);
        sender.young[c_idx + 2] = boxed_tup;
        sender.young[c_idx + 3] = RawWord::small(77);
        sender.young[c_idx + 4] = RawWord::small(88);
        let slab_closure = RawWord::direct(TAG_BOXED, SPACE_YOUNG, c_idx);

        // 3-word closure capturing an immediate (`try_detach_inline_4` fast path).
        let c_small_idx = sender.alloc_young(3);
        sender.young[c_small_idx] = RawWord::closure_header(1, closure_flags);
        sender.young[c_small_idx + 1] = RawWord(closure_packed);
        sender.young[c_small_idx + 2] = RawWord::small(99);
        let inline_closure = RawWord::direct(TAG_BOXED, SPACE_YOUNG, c_small_idx);

        let det_slab = DetachedTerm::from_owner(&mut sender, slab_closure);
        let det_slab_shared = DetachedTerm::from_owner_sharing_literals(&mut sender, slab_closure);
        let det_inline = DetachedTerm::from_owner(&mut sender, inline_closure);
        assert!(matches!(det_slab, DetachedTerm::Slab(_)));
        assert!(matches!(det_slab_shared, DetachedTerm::Slab(_)));
        assert!(matches!(
            det_inline,
            DetachedTerm::InlineWords { len: 3, .. }
        ));

        for det in [det_slab, det_slab_shared] {
            let mut receiver = RegionOwner::with_capacity(32, 0);
            let _offset = receiver.alloc_young(5);
            let mat = det.materialize_message(&mut receiver);
            assert_eq!(mat.tag(), TAG_BOXED);
            assert_eq!(mat.ptr_space(), SPACE_YOUNG);
            let mc = mat.ptr_index();
            assert_eq!(
                receiver.young[mc],
                RawWord::closure_header(3, closure_flags)
            );
            assert_eq!(receiver.young[mc + 1].0, closure_packed);
            let captured = receiver.young[mc + 2];
            assert_eq!(captured.tag(), TAG_TUPLE);
            assert_eq!(captured.ptr_space(), SPACE_YOUNG);
            assert_eq!(
                receiver.young[captured.ptr_index() + 1].as_small(),
                Some(11)
            );
            assert_eq!(
                receiver.young[captured.ptr_index() + 2].as_small(),
                Some(22)
            );
            assert_eq!(receiver.young[mc + 3].as_small(), Some(77));
            assert_eq!(receiver.young[mc + 4].as_small(), Some(88));
        }

        let mut receiver2 = RegionOwner::with_capacity(32, 0);
        let _offset = receiver2.alloc_young(4);
        let mat2 = det_inline.materialize_message(&mut receiver2);
        assert_eq!(mat2.tag(), TAG_BOXED);
        assert_eq!(receiver2.young[mat2.ptr_index() + 2].as_small(), Some(99));

        // Unmaterialized `TAG_OVERFLOW` pointers on `RegionOwner` must fail cleanly as `MalformedTerm`
        // (neither copied into `InlineWords` nor aliased as `SPACE_LITERAL`).
        let ov_closure = RawWord::overflow_ref(TAG_BOXED, 0);
        assert!(matches!(
            DetachedTerm::try_from_owner(&mut sender, ov_closure),
            Err(MalformedTerm)
        ));
        let wrap_idx = sender.alloc_young(2);
        sender.young[wrap_idx] = RawWord::tuple_header(1);
        sender.young[wrap_idx + 1] = RawWord::overflow_ref(TAG_CONS, 0);
        let ov_wrap = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, wrap_idx);
        assert!(matches!(
            DetachedTerm::try_from_owner(&mut sender, ov_wrap),
            Err(MalformedTerm)
        ));
        assert!(matches!(
            DetachedTerm::detach(&mut sender, ov_wrap, true, usize::MAX),
            Err(DetachStop::Malformed)
        ));
    }

    #[test]
    fn pid_slot_activation_resets_parent_and_off_heap_queue_flag() {
        let slot = PidSlot::new_empty();
        assert_eq!(slot.parent_pid(), None);
        assert!(!slot.is_off_heap_message_queue());

        let parent = RawWord::local_pid(0, 1, 7);
        slot.set_parent_pid(parent);
        assert_eq!(slot.parent_pid(), Some(parent));
        assert!(!slot.set_off_heap_message_queue(true));
        assert!(slot.is_off_heap_message_queue());

        slot.activate(2, 0, 0, None, &NewProcess::default());
        assert_eq!(slot.parent_pid(), None);
        assert!(!slot.is_off_heap_message_queue());
    }

    #[test]
    fn scheduler_wall_time_is_per_process_refcounted_and_released_on_exit() {
        let dir = PidSlotDirectory::new(2, 1, 2, 3);
        let (_, p1, _) = dir.reserve_pid_on(0);
        let (_, p2, _) = dir.reserve_pid_on(0);
        let (_, p3, _) = dir.reserve_pid_on(0);

        assert!(!dir.statistics.scheduler_wall_time_enabled());
        // First enable returns global previous `false`.
        assert!(!dir.set_scheduler_wall_time(p1, true));
        assert!(dir.statistics.scheduler_wall_time_enabled());
        // Second process enabling returns global previous `true`.
        assert!(dir.set_scheduler_wall_time(p2, true));
        // Repeated enable by p1 increments p1's hold count.
        assert!(dir.set_scheduler_wall_time(p1, true));

        // Non-holder p3 calling false returns global previous `true` without turning off sampling.
        assert!(dir.set_scheduler_wall_time(p3, false));
        assert!(dir.statistics.scheduler_wall_time_enabled());

        // p1 disabling once still leaves p1 (count 1) and p2 (count 1) active.
        assert!(dir.set_scheduler_wall_time(p1, false));
        assert!(dir.statistics.scheduler_wall_time_enabled());
        // p1 disabling twice drops p1 to 0, then a third false does not steal p2's hold.
        assert!(dir.set_scheduler_wall_time(p1, false));
        assert!(dir.set_scheduler_wall_time(p1, false));
        assert!(dir.statistics.scheduler_wall_time_enabled());

        // Exiting p2 releases its hold and turns global sampling off.
        dir.release_scheduler_wall_time(p2);
        assert!(!dir.statistics.scheduler_wall_time_enabled());
        assert!(!dir.set_scheduler_wall_time(p1, false));

        // Multiple holds by one process are all released at once on exit.
        assert!(!dir.set_scheduler_wall_time(p3, true));
        assert!(dir.set_scheduler_wall_time(p3, true));
        dir.release_scheduler_wall_time(p3);
        assert!(!dir.statistics.scheduler_wall_time_enabled());
    }

    #[test]
    fn begin_exit_and_release_pid_release_scheduler_wall_time_holds() {
        let dir = PidSlotDirectory::new(2, 1, 2, 3);
        let (_, p_begin, _) = dir.reserve_pid_on(0);
        let (_, p_release, _) = dir.reserve_pid_on(0);

        assert!(!dir.set_scheduler_wall_time(p_begin, true));
        assert!(dir.set_scheduler_wall_time(p_begin, true));
        assert!(dir.set_scheduler_wall_time(p_release, true));
        assert!(dir.statistics.scheduler_wall_time_enabled());

        // `begin_exit` alone drops `p_begin`'s refcounted holds while `p_release` keeps sampling on.
        let residual = dir.begin_exit(p_begin).expect("begin_exit on live pid");
        dir.answer_signals_after_exit(p_begin, residual);
        assert!(dir.statistics.scheduler_wall_time_enabled());
        dir.release_pid(p_begin);
        assert!(dir.statistics.scheduler_wall_time_enabled());

        // Direct `release_pid` (native process exit / aborted spawn without `terminate_actor` or
        // `begin_exit`) drops `p_release`'s hold and disables global wall-time sampling.
        dir.release_pid(p_release);
        assert!(!dir.statistics.scheduler_wall_time_enabled());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn alias_ref_generation_prevents_cross_delivery_across_slot_reuse() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (sched, pid_a, slot_idx) = dir.reserve_pid_on(0);
        let (_, sender_pid, _) = dir.reserve_pid_on(0);
        let alias_a1 = pack_alias_ref_id_for_pid(pid_a, false, false);
        let alias_a2 = pack_alias_ref_id_for_pid(pid_a, false, false);
        assert_ne!(alias_a1, alias_a2, "distinct alias refs must differ");
        assert!(dir.alias_owner_alive(alias_a1));
        assert_eq!(dir.alias_owner_pid(alias_a1), Some(pid_a));

        // Terminate pid_a and release its slot so the next spawn reuses `slot_idx` with gen + 1.
        dir.release_pid(pid_a);
        assert!(!dir.alias_owner_alive(alias_a1));
        assert_eq!(dir.alias_owner_pid(alias_a1), None);

        let (sched_b, pid_b, slot_b) = dir.reserve_pid_on(0);
        assert_eq!((sched_b, slot_b), (sched, slot_idx));
        assert_ne!(pid_b, pid_a);

        // Stale alias from pid_a must never resolve to or deliver into pid_b.
        assert!(!dir.alias_owner_alive(alias_a1));
        assert_eq!(dir.alias_owner_pid(alias_a1), None);
        assert!(!dir.send_alias_reply(
            sender_pid,
            alias_a1,
            DetachedTerm::immediate(RawWord::small(99)),
        ));
        let slot_arc = dir.slot_for_pid(pid_b).expect("pid_b slot");
        assert_eq!(slot_arc.pending_signal_len(), 0);

        // Even if directly checked on a new actor at pid_b, generation tag rejects alias_a1.
        let code = Arc::new(dreamvm_core_code::CodeModule::new(1, &[], [], &[], 0));
        let mut actor_b = Actor::new_beam(pid_b, code, 16, 0);
        let alias_b = pack_alias_ref_id_for_pid(pid_b, true, false);
        actor_b.register_alias(alias_b);
        assert_eq!(actor_b.consume_or_check_alias(alias_a1), (false, None));

        // Even if a stale-generation `AliasExit` signal reaches `fold_signal_into_actor` with its
        // ref id present in `active_aliases`, the generation check rejects it before termination.
        actor_b.register_alias(alias_a1);
        let mut wheel = LocalTimerWheel::new(0);
        let fold_res = fold_signal_into_actor(
            &mut actor_b,
            SignalEnvelope::AliasExit {
                from: sender_pid,
                sender: None,
                alias_ref: alias_a1,
                reason: DetachedTerm::immediate(RawWord::atom(dir.atom_kill)),
                priority: false,
            },
            &dir,
            &mut wheel,
        );
        assert!(matches!(
            fold_res,
            SignalFoldResult::KeepRunning { woke: false }
        ));
        actor_b.deactivate_alias(alias_a1);

        // pid_b's own fresh alias resolves and delivers cleanly.
        assert!(dir.alias_owner_alive(alias_b));
        assert_eq!(dir.alias_owner_pid(alias_b), Some(pid_b));
        assert!(dir.send_alias_reply(
            sender_pid,
            alias_b,
            DetachedTerm::immediate(RawWord::small(123)),
        ));
        assert_eq!(slot_arc.pending_signal_len(), 1);
    }

    #[test]
    fn local_alias_mints_stay_distinct_across_a_full_sequence_window() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);

        // Every reply alias a pid mints within one full sequence window is
        // pairwise distinct, so a reply held across intervening calls can
        // never name a newer waiter: matching a stale reply would need the
        // alias id to repeat first, and the owning process folds its queued
        // signals every turn, long before 2^16 further `$gen_call` mints.
        let mut seen = std::collections::HashSet::new();
        for _ in 0..=ALIAS_SEQ_MASK {
            let alias = dir.pack_local_alias_ref(pid, true, false);
            assert!(seen.insert(alias), "alias id repeated inside one window");
        }
    }

    #[test]
    fn local_alias_mint_does_not_reuse_the_process_wide_ref_counters_low_bits() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        for _ in 0..16 {
            let first = dir.pack_local_alias_ref(pid, true, false);
            // Consume reference ids up to the one whose low 16 bits precede
            // `first`'s sequence, so a mint that truncates the process-wide
            // counter would draw exactly `first`'s sequence next and collide.
            let boundary = (first.wrapping_sub(1)) & ALIAS_SEQ_MASK;
            while dreamvm_core_word::alloc_ref_id() & ALIAS_SEQ_MASK != boundary {}
            let second = dir.pack_local_alias_ref(pid, true, false);
            assert_ne!(
                first, second,
                "consecutive same-slot mints never share an alias id"
            );
        }
    }

    #[test]
    fn pid_slot_current_mfa_preserves_full_32bit_atom_ids() {
        let slot = PidSlot::new_empty();
        assert_eq!(slot.current_mfa(), None);

        let high_mod = 0x1234_5678u32;
        let high_fun = 0x2345_6789u32;
        slot.publish_code_position(
            Some((0, Some((high_mod, high_fun, 17)))),
            ParkedFrames::NONE,
        );
        assert_eq!(slot.current_mfa(), Some((high_mod, high_fun, 17)));

        slot.publish_code_position(
            Some((0, Some((high_mod, high_fun, -1)))),
            ParkedFrames::NONE,
        );
        assert_eq!(slot.current_mfa(), Some((high_mod, high_fun, -1)));

        slot.activate(2, 0, 0, None, &NewProcess::default());
        assert_eq!(slot.current_mfa(), None);
    }

    /// A code scan never pairs one publication's position with another's function.
    #[test]
    fn a_lingering_process_row_comes_from_one_publication() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        let slot = dir.slot_for_pid(pid).unwrap();
        let publish = |slot: &PidSlot, mod_id: u32| {
            let other = 3 - mod_id;
            let mod_pc = |id: u32| (u64::from(id) << 32) | u64::from(id);
            let frames = ParkedFrames {
                bloom: mod_id_bloom_mask(other),
                caller_mod_pc: mod_pc(other),
                mods: [other; 8],
                overflow: false,
            };
            slot.publish_code_position(Some((mod_pc(mod_id), Some((7, mod_id, 0)))), frames);
        };
        publish(&slot, 1);
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                for turn in 0..50_000u32 {
                    publish(&slot, turn % 2 + 1);
                }
            });
            while !writer.is_finished() {
                let [row] = dir.lingering_processes_for_mod_id(1)[..] else {
                    panic!("the process always runs or returns into generation 1");
                };
                let running = if row.direct_active { 1 } else { 2 };
                assert_eq!((row.pc, row.cur_mfa_packed & 0xFF_FFFF), (1, running));
            }
        });
    }
}
