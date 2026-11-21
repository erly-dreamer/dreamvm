//! Sharded `SPACE_DETACHED` (`0b11`) ETS `set` table (`ShardedEtsSet`) backed by
//! Rust `1.100.0` `OriginAlloc<Ets>` (`Vec<RawWord, OriginAlloc<Ets>>` and
//! `Box<[Option<EtsEntry>], OriginAlloc<Ets>>`), storing rows in compact `RegionSlab`s
//! with the exact same `RawWord` + `HeaderWord` encoding as process heaps — enabling
//! zero-allocation `lookup_element` on immediates and direct sub-DAG copies on compound fields.

use core::hint::cold_path;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_core_word::{
    HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_DETACHED, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};

use crate::origin_alloc::{Ets, OriginAlloc};
use crate::region::{HeapErr, HeapMut, RegionOwner, TrackedBinBox, decode_header_layout};

pub const ETS_SHARDS: usize = 16;
pub const ETS_SHARD_MASK: usize = ETS_SHARDS - 1;

pub type EtsWordVec = Vec<RawWord, OriginAlloc<Ets>>;
pub type EtsBinVec = Vec<Arc<TrackedBinBox>, OriginAlloc<Ets>>;

/// Self-contained compact row slab stamped with `SPACE_DETACHED` (`0b11`) and accounted
/// under `OriginAlloc<Ets>`.
pub struct RegionSlab {
    pub words: EtsWordVec,
    pub shared_bins: EtsBinVec,
    pub root: RawWord,
}

impl RegionSlab {
    /// Extracts a 1-based element `RawWord` directly from the detached root tuple in `O(1)`.
    #[inline(always)]
    pub fn root_tuple_element_1based(&self, pos_1based: usize) -> Option<RawWord> {
        if pos_1based == 0 || (self.root.0 & TAG_MASK) != TAG_TUPLE {
            return None;
        }
        let idx = self.root.ptr_index();
        let tail = self.words.get(idx..)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        if pos_1based > arity {
            return None;
        }
        tail.get(pos_1based).copied()
    }
}

pub struct EtsEntry {
    pub key_raw: u64,
    pub slab: RegionSlab,
}

/// Power-of-two open-addressed shard table (`mask = slots.len() - 1`) backed by
/// `Box<[Option<EtsEntry>], OriginAlloc<Ets>>`, giving inline zero-call `O(1)` probe codegen
/// without monomorphizing `hashbrown`.
pub struct EtsShard {
    slots: Box<[Option<EtsEntry>], OriginAlloc<Ets>>,
    len: usize,
}

impl Default for EtsShard {
    fn default() -> Self {
        Self::with_capacity_pow2(16)
    }
}

fn alloc_empty_ets_slots(cap: usize) -> Box<[Option<EtsEntry>], OriginAlloc<Ets>> {
    let mut vec: Vec<Option<EtsEntry>, OriginAlloc<Ets>> =
        Vec::with_capacity_in(cap, OriginAlloc::new());
    vec.resize_with(cap, || None);
    vec.into_boxed_slice()
}

impl EtsShard {
    pub fn with_capacity_pow2(cap: usize) -> Self {
        let cap = cap.next_power_of_two().max(8);
        Self {
            slots: alloc_empty_ets_slots(cap),
            len: 0,
        }
    }

    #[inline(always)]
    pub fn get(&self, key: RawWord) -> Option<&RegionSlab> {
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key.phash2_mix32() >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                Some(entry) if entry.key_raw == key.0 => return Some(&entry.slab),
                Some(_) => idx = (idx + 1) & mask,
                None => return None,
            }
        }
        None
    }

    pub fn insert(&mut self, key: RawWord, slab: RegionSlab) {
        if (self.len + 1) * 2 > self.slots.len() {
            self.grow();
        }
        self.insert_no_grow(key, slab);
    }

    fn insert_no_grow(&mut self, key: RawWord, slab: RegionSlab) {
        let mask = self.slots.len() - 1;
        let mut idx = ((key.phash2_mix32() >> 4) as usize) & mask;
        loop {
            match &mut self.slots[idx] {
                Some(entry) if entry.key_raw == key.0 => {
                    entry.slab = slab;
                    return;
                }
                Some(_) => idx = (idx + 1) & mask,
                slot @ None => {
                    *slot = Some(EtsEntry {
                        key_raw: key.0,
                        slab,
                    });
                    self.len += 1;
                    return;
                }
            }
        }
    }

    fn grow(&mut self) {
        cold_path();
        let next_cap = (self.slots.len() * 2).max(16);
        let prev = core::mem::replace(&mut self.slots, alloc_empty_ets_slots(next_cap));
        self.len = 0;
        for entry in prev.into_vec().into_iter().flatten() {
            self.insert_no_grow(RawWord(entry.key_raw), entry.slab);
        }
    }

    /// Fast zero-allocation immediate lookup probe on a shard (`0` panics, `0` allocs).
    #[inline(always)]
    pub fn lookup_element_imm(&self, key: RawWord, pos_1based: usize) -> Option<RawWord> {
        let slab = self.get(key)?;
        let elem = slab.root_tuple_element_1based(pos_1based)?;
        if elem.is_direct_ptr() {
            None
        } else {
            Some(elem)
        }
    }
}

/// 16-shard lock-striped ETS `set` table (`{keypos, K}`, default `1`) backed by `OriginAlloc<Ets>`.
pub struct ShardedEtsSet {
    pub keypos_1based: usize,
    pub shards: Box<[RwLock<EtsShard>], OriginAlloc<Ets>>,
}

impl ShardedEtsSet {
    pub fn new(keypos_1based: usize) -> Self {
        let mut vec: Vec<RwLock<EtsShard>, OriginAlloc<Ets>> =
            Vec::with_capacity_in(ETS_SHARDS, OriginAlloc::new());
        for _ in 0..ETS_SHARDS {
            vec.push(RwLock::new(EtsShard::default()));
        }
        Self {
            keypos_1based: keypos_1based.max(1),
            shards: vec.into_boxed_slice(),
        }
    }

    #[inline(always)]
    fn shard_index(key: RawWord) -> usize {
        (key.phash2_mix32() as usize) & ETS_SHARD_MASK
    }

    /// Inserts `tuple_root` from `owner` into the appropriate shard as a compact
    /// `SPACE_DETACHED` `RegionSlab`, sharing `Arc<TrackedBinBox>` binaries zero-copy.
    pub fn insert(&self, owner: &mut RegionOwner, tuple_root: RawWord) -> Result<(), HeapErr> {
        let key_opt = owner
            .with_turn_read(tuple_root, |read, root| {
                read.tuple_element_1based(root, self.keypos_1based)
                    .map(|bw| bw.raw())
            })
            .flatten();
        let Some(key) = key_opt else {
            return Err(HeapErr::BadArg);
        };
        if key.is_direct_ptr() {
            return Err(HeapErr::BadArg);
        }

        let slab = build_detached_slab(owner, tuple_root);
        let shard_idx = Self::shard_index(key);
        let mut guard = self.shards[shard_idx].write().unwrap();
        guard.insert(key, slab);
        Ok(())
    }

    /// Inserts `tuple_root` directly from an active `HeapMut<'_>` (`Young`, `Old`, `Literal`,
    /// or `OverflowScratch`) into the appropriate shard as a `SPACE_DETACHED` `RegionSlab`.
    pub fn insert_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<(), HeapErr> {
        let Some(tail) = heap.object_tail(tuple_root, TAG_TUPLE) else {
            return Err(HeapErr::BadArg);
        };
        let Some(&hdr) = tail.first() else {
            return Err(HeapErr::BadArg);
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(HeapErr::BadArg);
        }
        let arity = RawWord::header_payload(hdr.0);
        if self.keypos_1based == 0 || self.keypos_1based > arity {
            return Err(HeapErr::BadArg);
        }
        let Some(&key) = tail.get(self.keypos_1based) else {
            return Err(HeapErr::BadArg);
        };
        if key.is_direct_ptr() || (key.0 & TAG_MASK) == TAG_OVERFLOW {
            return Err(HeapErr::BadArg);
        }
        let slab = build_detached_slab_from_heap_mut(heap, tuple_root);
        let shard_idx = Self::shard_index(key);
        let mut guard = self.shards[shard_idx].write().unwrap();
        guard.insert(key, slab);
        Ok(())
    }

    /// OTP `ets:lookup(Tab, Key)` — returns `[RowTuple]` or `[]` (`Nil`).
    pub fn lookup_raw(&self, heap: &mut HeapMut<'_>, key: RawWord) -> RawWord {
        if key.is_direct_ptr() {
            return RawWord::nil();
        }
        let shard_idx = Self::shard_index(key);
        let guard = self.shards[shard_idx].read().unwrap();
        let Some(slab) = guard.get(key) else {
            return RawWord::nil();
        };
        let mut memo = HashMap::new();
        let copied_tuple = copy_from_slab_to_heap(heap, slab, slab.root, &mut memo);
        heap.alloc_cons(copied_tuple, RawWord::nil())
    }

    /// OTP `ets:lookup_element(Tab, Key, Pos)`:
    /// - Immediate elements return in `rax` with **zero heap allocation and zero word copies**!
    /// - Compound elements copy **only that element's sub-DAG** straight from the `SPACE_DETACHED`
    ///   row slab into `Young` (sharing `Arc<TrackedBinBox>` binaries zero-copy)!
    pub fn lookup_element_raw(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        pos_1based: usize,
    ) -> Result<RawWord, HeapErr> {
        if key.is_direct_ptr() || pos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        let shard_idx = Self::shard_index(key);
        let guard = self.shards[shard_idx].read().unwrap();
        let Some(slab) = guard.get(key) else {
            return Err(HeapErr::BadArg);
        };
        let Some(elem) = slab.root_tuple_element_1based(pos_1based) else {
            return Err(HeapErr::BadArg);
        };
        if !elem.is_direct_ptr() {
            return Ok(elem);
        }
        let mut memo = HashMap::new();
        Ok(copy_from_slab_to_heap(heap, slab, elem, &mut memo))
    }
}

fn build_detached_slab(src: &mut RegionOwner, root: RawWord) -> RegionSlab {
    // Reserve word 0 as `NIL_RAW` so no detached object ever sits at index 0 (preserving
    // `flatmap::decode_ic(0)`'s `(SPACE_DETACHED, 0)` keys-tuple empty-IC sentinel!).
    let mut words: EtsWordVec = Vec::with_capacity_in(16, OriginAlloc::new());
    words.push(RawWord::nil());
    let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
    let mut memo = HashMap::new();
    let detached_root = copy_to_slab_rec(src, root, &mut words, &mut shared_bins, &mut memo);
    words.shrink_to_fit();
    shared_bins.shrink_to_fit();
    RegionSlab {
        words,
        shared_bins,
        root: detached_root,
    }
}

fn copy_to_slab_rec(
    src: &mut RegionOwner,
    word: RawWord,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    memo: &mut HashMap<u64, RawWord>,
) -> RawWord {
    if !word.is_direct_ptr() {
        return word;
    }
    if let Some(&cached) = memo.get(&word.0) {
        return cached;
    }
    let ptr_tag = word.tag();
    if ptr_tag == TAG_CONS {
        let h = read_owner_word(src, word, 0);
        let t = read_owner_word(src, word, 1);
        let h2 = copy_to_slab_rec(src, h, words, shared_bins, memo);
        let t2 = copy_to_slab_rec(src, t, words, shared_bins, memo);
        let dst_idx = words.len();
        words.push(h2);
        words.push(t2);
        let out = RawWord::direct(TAG_CONS, SPACE_DETACHED, dst_idx);
        memo.insert(word.0, out);
        return out;
    }

    let hdr = read_owner_word(src, word, 0);
    let layout = decode_header_layout(hdr.0).expect("valid header in build_detached_slab");
    if layout.marks_refc_bin {
        let byte_len = RawWord::header_payload(hdr.0);
        let src_bin_id = read_owner_word(src, word, 1).0 as u32;
        let arc = src
            .bins
            .freeze_to_shared(src_bin_id, byte_len)
            .expect("valid offheap binary in ETS insert");
        let slab_bin_id = shared_bins.len() as u32;
        shared_bins.push(arc);
        let dst_idx = words.len();
        words.push(hdr);
        words.push(RawWord(slab_bin_id as u64));
        let out = RawWord::direct(ptr_tag, SPACE_DETACHED, dst_idx);
        memo.insert(word.0, out);
        return out;
    }

    let mut staged = Vec::with_capacity(layout.total_words);
    for off in 0..layout.total_words {
        let w = read_owner_word(src, word, off);
        if off >= layout.traced_start && off < layout.traced_end {
            staged.push(copy_to_slab_rec(src, w, words, shared_bins, memo));
        } else {
            staged.push(w);
        }
    }
    let dst_idx = words.len();
    words.extend_from_slice(&staged);
    let out = RawWord::direct(ptr_tag, SPACE_DETACHED, dst_idx);
    memo.insert(word.0, out);
    out
}

fn copy_from_slab_to_heap(
    heap: &mut HeapMut<'_>,
    slab: &RegionSlab,
    word: RawWord,
    memo: &mut HashMap<u64, RawWord>,
) -> RawWord {
    if !word.is_direct_ptr() {
        return word;
    }
    if let Some(&cached) = memo.get(&word.0) {
        return cached;
    }
    let ptr_tag = word.tag();
    let src_idx = word.ptr_index();

    if ptr_tag == TAG_CONS {
        let h = copy_from_slab_to_heap(heap, slab, slab.words[src_idx], memo);
        let t = copy_from_slab_to_heap(heap, slab, slab.words[src_idx + 1], memo);
        let out = heap.alloc_cons(h, t);
        memo.insert(word.0, out);
        return out;
    }

    let hdr = slab.words[src_idx];
    let layout = decode_header_layout(hdr.0).expect("valid header in RegionSlab");
    if layout.marks_refc_bin {
        let byte_len = RawWord::header_payload(hdr.0);
        let slab_bin_id = slab.words[src_idx + 1].0 as usize;
        let arc = Arc::clone(&slab.shared_bins[slab_bin_id]);
        let dst_bin_id = heap.bins.alloc_shared_arc(arc);
        heap.note_refc_bin_young(byte_len);
        let top = heap.young_top;
        let out = if let Some(dst) = heap.young.get_mut(top..).and_then(|s| s.get_mut(..2)) {
            dst[0] = RawWord::refc_bin_header(byte_len);
            dst[1] = RawWord(dst_bin_id as u64);
            heap.young_top = top + 2;
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
        } else {
            heap.overflow_mut().alloc_refc_bin(byte_len, dst_bin_id)
        };
        memo.insert(word.0, out);
        return out;
    }

    let mut staged = Vec::with_capacity(layout.total_words);
    for off in 0..layout.total_words {
        let w = slab.words[src_idx + off];
        if off >= layout.traced_start && off < layout.traced_end {
            staged.push(copy_from_slab_to_heap(heap, slab, w, memo));
        } else {
            staged.push(w);
        }
    }
    let any_overflow = staged.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let top = heap.young_top;
    let out = if !any_overflow
        && let Some(dst) = heap
            .young
            .get_mut(top..)
            .and_then(|s| s.get_mut(..layout.total_words))
    {
        dst.copy_from_slice(&staged);
        heap.young_top = top + layout.total_words;
        RawWord::direct(ptr_tag, SPACE_YOUNG, top)
    } else {
        spill_staged_raw_obj(heap, ptr_tag, &staged)
    };
    memo.insert(word.0, out);
    out
}

#[inline(never)]
#[cold]
fn spill_staged_raw_obj(heap: &mut HeapMut<'_>, ptr_tag: u64, staged: &[RawWord]) -> RawWord {
    cold_path();
    let ov = heap.overflow_mut();
    let idx = ov.words.len();
    ov.words.extend_from_slice(staged);
    RawWord::overflow_ref(ptr_tag, idx)
}

fn read_owner_word(src: &RegionOwner, ptr: RawWord, off: usize) -> RawWord {
    let idx = ptr.ptr_index() + off;
    match ptr.ptr_space() {
        SPACE_YOUNG => src.young[idx],
        SPACE_OLD => src.old[idx],
        SPACE_LITERAL => src.lit[idx],
        _ => unreachable!(),
    }
}

fn build_detached_slab_from_heap_mut(src: &mut HeapMut<'_>, root: RawWord) -> RegionSlab {
    let mut words: EtsWordVec = Vec::with_capacity_in(16, OriginAlloc::new());
    words.push(RawWord::nil());
    let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
    let mut memo = HashMap::new();
    let detached_root =
        copy_heap_mut_to_slab_rec(src, root, &mut words, &mut shared_bins, &mut memo);
    words.shrink_to_fit();
    shared_bins.shrink_to_fit();
    RegionSlab {
        words,
        shared_bins,
        root: detached_root,
    }
}

fn copy_heap_mut_to_slab_rec(
    src: &mut HeapMut<'_>,
    word: RawWord,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    memo: &mut HashMap<u64, RawWord>,
) -> RawWord {
    let tag = word.0 & TAG_MASK;
    if !word.is_direct_ptr() && tag != TAG_OVERFLOW {
        return word;
    }
    if let Some(&cached) = memo.get(&word.0) {
        return cached;
    }
    let ptr_tag = if let Some((orig_tag, _)) = word.as_overflow_ref() {
        orig_tag
    } else {
        tag
    };
    if ptr_tag == TAG_CONS {
        let pair = src
            .object_tail(word, TAG_CONS)
            .and_then(|s| s.get(..2))
            .map(|p| (p[0], p[1]))
            .expect("valid cons in ETS insert");
        let h2 = copy_heap_mut_to_slab_rec(src, pair.0, words, shared_bins, memo);
        let t2 = copy_heap_mut_to_slab_rec(src, pair.1, words, shared_bins, memo);
        let dst_idx = words.len();
        words.push(h2);
        words.push(t2);
        let out = RawWord::direct(TAG_CONS, SPACE_DETACHED, dst_idx);
        memo.insert(word.0, out);
        return out;
    }
    let obj_words: Vec<RawWord> = {
        let tail = src
            .object_tail(word, ptr_tag)
            .expect("valid object tail in ETS insert");
        let hdr = tail[0];
        let layout = decode_header_layout(hdr.0).expect("valid header in ETS insert");
        tail[..layout.total_words].to_vec()
    };
    let hdr = obj_words[0];
    let layout = decode_header_layout(hdr.0).expect("valid header in ETS insert");
    if layout.marks_refc_bin {
        let byte_len = RawWord::header_payload(hdr.0);
        let src_bin_id = obj_words[1].0 as u32;
        let arc = src
            .bins
            .freeze_to_shared(src_bin_id, byte_len)
            .expect("valid offheap binary in ETS insert");
        let slab_bin_id = shared_bins.len() as u32;
        shared_bins.push(arc);
        let dst_idx = words.len();
        words.push(hdr);
        words.push(RawWord(slab_bin_id as u64));
        let out = RawWord::direct(ptr_tag, SPACE_DETACHED, dst_idx);
        memo.insert(word.0, out);
        return out;
    }
    let mut staged = Vec::with_capacity(layout.total_words);
    for (off, &w) in obj_words.iter().enumerate() {
        if off >= layout.traced_start && off < layout.traced_end {
            staged.push(copy_heap_mut_to_slab_rec(src, w, words, shared_bins, memo));
        } else {
            staged.push(w);
        }
    }
    let dst_idx = words.len();
    words.extend_from_slice(&staged);
    let out = RawWord::direct(ptr_tag, SPACE_DETACHED, dst_idx);
    memo.insert(word.0, out);
    out
}

pub const ETS_TID_REF_FLAG: u64 = 1_u64 << 62;

/// Metadata + handle for a live 4-mode `ets_full::EtsTable` inside [`EtsRegistry`].
#[derive(Clone)]
pub struct RegisteredEtsTable {
    pub id: u32,
    pub name_atom: u32,
    pub named_table: bool,
    pub owner_pid: RawWord,
    pub table_type: crate::ets_full::EtsTableType,
    pub protection_atom: u32,
    pub keypos_1based: usize,
    pub table: Arc<crate::ets_full::EtsTable>,
}

struct EtsRegistryInner {
    tables: Vec<Option<RegisteredEtsTable>, OriginAlloc<Ets>>,
    named: HashMap<u32, u32>,
}

/// VM-owned 4-mode ETS table registry (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`)
/// accounted under `OriginAlloc<Ets>`.
pub struct EtsRegistry {
    inner: RwLock<EtsRegistryInner>,
    pub nodes: dreamvm_core_word::NodeIdentityTable,
}

impl Default for EtsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl EtsRegistry {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(EtsRegistryInner {
                tables: Vec::new_in(OriginAlloc::new()),
                named: HashMap::new(),
            }),
            nodes: dreamvm_core_word::NodeIdentityTable::new(),
        }
    }

    /// Creates a new `EtsTable(Set, keypos_1based)` with default metadata.
    pub fn create_table(
        &self,
        name_atom: u32,
        named_table: bool,
        keypos_1based: usize,
    ) -> Result<Option<u32>, HeapErr> {
        self.create_table_full(
            name_atom,
            named_table,
            crate::ets_full::EtsTableType::Set,
            keypos_1based,
            RawWord::nil(),
            0,
            None,
        )
    }

    /// Creates a 4-mode `EtsTable` (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`) with optional
    /// `AtomTable` UTF-8 ordering for `ordered_set`.
    #[allow(clippy::too_many_arguments)]
    pub fn create_table_full(
        &self,
        name_atom: u32,
        named_table: bool,
        table_type: crate::ets_full::EtsTableType,
        keypos_1based: usize,
        owner_pid: RawWord,
        protection_atom: u32,
        atoms: Option<Arc<dreamvm_core_word::AtomTable>>,
    ) -> Result<Option<u32>, HeapErr> {
        if keypos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        let table = Arc::new(match atoms {
            Some(arc) => crate::ets_full::EtsTable::with_atoms(table_type, keypos_1based, arc)?,
            None => crate::ets_full::EtsTable::new(table_type, keypos_1based)?,
        });
        let mut guard = self.inner.write().unwrap();
        if named_table && guard.named.contains_key(&name_atom) {
            return Err(HeapErr::BadArg);
        }
        let idx = guard.tables.len() as u32;
        guard.tables.push(Some(RegisteredEtsTable {
            id: idx,
            name_atom,
            named_table,
            owner_pid,
            table_type,
            protection_atom,
            keypos_1based,
            table,
        }));
        if named_table {
            guard.named.insert(name_atom, idx);
            Ok(None)
        } else {
            Ok(Some(idx))
        }
    }

    fn resolve_idx(guard: &EtsRegistryInner, heap: &HeapMut<'_>, tab: RawWord) -> Option<usize> {
        if let Some(atom_id) = tab.as_atom() {
            let &idx = guard.named.get(&atom_id)?;
            return Some(idx as usize);
        }
        let tail = heap.object_tail(tab, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != dreamvm_core_word::HDR_LOCAL_REF {
            return None;
        }
        let ref_id = tail.get(1)?.0;
        if (ref_id & ETS_TID_REF_FLAG) == 0 {
            return None;
        }
        Some((ref_id & !ETS_TID_REF_FLAG) as usize)
    }

    pub fn lookup_entry(&self, heap: &HeapMut<'_>, tab: RawWord) -> Option<RegisteredEtsTable> {
        let guard = self.inner.read().unwrap();
        let idx = Self::resolve_idx(&guard, heap, tab)?;
        guard.tables.get(idx)?.clone()
    }

    pub fn all_table_identifiers(&self) -> Vec<(u32, bool, u32)> {
        let guard = self.inner.read().unwrap();
        guard
            .tables
            .iter()
            .filter_map(|opt| {
                let e = opt.as_ref()?;
                Some((e.id, e.named_table, e.name_atom))
            })
            .collect()
    }

    pub fn lookup_table(
        &self,
        heap: &HeapMut<'_>,
        tab: RawWord,
    ) -> Option<Arc<crate::ets_full::EtsTable>> {
        self.lookup_entry(heap, tab).map(|e| e.table)
    }

    pub fn delete_table(&self, heap: &HeapMut<'_>, tab: RawWord) -> bool {
        let mut guard = self.inner.write().unwrap();
        let Some(idx) = Self::resolve_idx(&guard, heap, tab) else {
            return false;
        };
        let Some(slot) = guard.tables.get_mut(idx) else {
            return false;
        };
        let Some(removed) = slot.take() else {
            return false;
        };
        if removed.named_table {
            guard.named.remove(&removed.name_atom);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::alloc_binary_raw;

    #[test]
    fn sharded_ets_zero_copy_lookup_element_on_immediate_and_sub_dag() {
        let ets = ShardedEtsSet::new(1);
        let mut writer = RegionOwner::with_capacity(128, 128);
        let (row_tuple, _) = writer
            .with_heap_mut(|heap| {
                let big_bin = alloc_binary_raw(heap, &[0x77; 128]);
                let pair = heap.alloc_tuple2(RawWord::small(10), RawWord::small(20));
                heap.alloc_tuple(&[RawWord::atom(42), RawWord::small(9999), pair, big_bin])
            })
            .unwrap();
        ets.insert(&mut writer, row_tuple).unwrap();

        let mut reader = RegionOwner::with_capacity(64, 64);
        assert_eq!(reader.young_used(), 0);

        // Immediate lookup (`pos = 2` -> `9999`) allocates ZERO words on `reader.young`!
        let (imm_val, _) = reader
            .with_heap_mut(|heap| ets.lookup_element_raw(heap, RawWord::atom(42), 2).unwrap())
            .unwrap();
        assert_eq!(imm_val, RawWord::small(9999));
        assert_eq!(reader.young_used(), 0);

        // Sub-DAG lookup (`pos = 3` -> `{10, 20}`) copies ONLY the 3-word 2-tuple, not the 5-word outer row or 128B binary!
        let (sub_pair, _) = reader
            .with_heap_mut(|heap| ets.lookup_element_raw(heap, RawWord::atom(42), 3).unwrap())
            .unwrap();
        assert_eq!(reader.young_used(), 3);
        reader
            .with_turn_read(sub_pair, |read, bw| {
                assert_eq!(
                    read.tuple_element_1based(bw, 1).unwrap().as_small(),
                    Some(10)
                );
                assert_eq!(
                    read.tuple_element_1based(bw, 2).unwrap().as_small(),
                    Some(20)
                );
            })
            .unwrap();
    }
}
