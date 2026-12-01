//! The per-VM `persistent_term` table (`CorePersistentTermTable`), stored in the VM's
//! global literal pool (`LiteralPool`) as OTP stores it in literal areas
//! (`erl_bif_persistent.c`).
//!
//! `put/2` copies the key and value into the pool once. Runtime subterms keep their
//! sharing, while each module or persistent literal they reach is copied flat, as
//! `copy_shared_perform` does with `copy_literals` set. Lookups return the stored
//! `SPACE_LITERAL` pointers, so every read of a binding is the same object
//! (`erts_debug:same/2`) and costs no heap. `get/0` builds a fresh list and pairs and
//! flat-copies each key, but shares each value, as `do_get_all` does.
//!
//! The table publishes immutable snapshots: readers clone an `Arc` and drop the lock,
//! writers serialize on one `Mutex<()>`. A snapshot records the pool version its entries
//! need; a reader whose literal snapshot is older reads through a covering one and
//! asks its heap's owner to adopt it ([`HeapMut::request_literals`]), so the pointer it
//! is handed resolves for the rest of its turn.
//!
//! Each binding is one pool block. Replacing or erasing it retires the block, as
//! `delete_tuple` queues its literal area: the literal-area collector has every process
//! copy what it holds out of the block before the pool frees it. A copy of a cold
//! handle keeps its own custody, including when a write copies another binding.
//! A binding whose value is immediate needs no collector, since no
//! process can hold a pointer into it (keys are only ever handed out as copies): its
//! block is freed once the last table snapshot holding it drops, so no lookup still
//! comparing its key can read a reused range.

use std::alloc::Allocator;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use dreamvm_core_word::{
    ATOM_OK, AtomTable, RawWord, SPACE_DETACHED, SPACE_LITERAL, TAG_CONS, TAG_HEADER, TAG_MASK,
};

use crate::cold_resources::{ColdHandleId, ColdRef, cold_handle_key};
use crate::ets_full::{DetachedRow, EtsColdVec, EtsWordVec, hash_term_exact, term_eq_exact_cross};
use crate::flatmap::alloc_flatmap_pairs_raw;
use crate::literal_pool::{LiteralPool, LiteralSnapshot};
use crate::literal_release::{shift_literal_block, shift_literal_ptr};
use crate::origin_alloc::OriginAlloc;
use crate::region::{
    HeapErr, HeapMut, decode_header_layout, for_each_cold_carrier, pack_bytes_le_into_slice,
};

/// Outcome of `CorePersistentTermTable::put_new`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistentPutNewResult {
    /// Key was absent and inserted, or key already mapped to an `=:=`-identical value.
    Ok,
    /// Key already mapped to a distinct (`=/=`) value; OTP `persistent_term:put_new/2` raises `badarg`.
    Conflict,
}

/// Portable `persistent_term` binding descriptor inside a prevalidated boot image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistentSnapshotEntry {
    pub hash: u64,
    pub key: RawWord,
    pub value: RawWord,
    pub words_len: usize,
    pub base: usize,
    pub cold_ids: Vec<ColdHandleId>,
}

const WORD_BYTES: usize = core::mem::size_of::<RawWord>();

struct PersistentEntry {
    hash: u64,
    /// The stored key and value: `SPACE_LITERAL` pointers or immediates.
    key: RawWord,
    value: RawWord,
    /// Physical words stored in `LiteralPool` for this binding.
    words_len: usize,
    /// The pool block holding the stored words.
    base: usize,
    /// One carrier per cold handle in the stored words, shared with the block.
    cold_refs: Arc<[ColdRef]>,
    /// Set when a binding with an immediate value is retired: the pool frees the
    /// block once no table snapshot holds the entry, so no lookup still comparing
    /// its key reads a reused range.
    release_on_drop: OnceLock<Arc<LiteralPool>>,
}

impl Drop for PersistentEntry {
    fn drop(&mut self) {
        if let Some(pool) = self.release_on_drop.get() {
            pool.release_now(self.base);
        }
    }
}

struct PersistentTermSnapshot {
    entries: Vec<Arc<PersistentEntry>>,
    buckets: HashMap<u64, Vec<usize>>,
    /// Total literal-pool bytes backing the active entries.
    pool_bytes: usize,
    /// The literal snapshot version that resolves every entry.
    lit_version: u64,
}

impl PersistentTermSnapshot {
    fn empty(lit_version: u64) -> Self {
        Self {
            entries: Vec::new(),
            buckets: HashMap::new(),
            pool_bytes: 0,
            lit_version,
        }
    }

    /// Hashes `key` and finds its entry. `heap` must resolve every entry, and
    /// `atoms` carries the VM's fun-identity table, so a closure key hashes and
    /// compares as `=:=` compares it, not by its generation's packed coordinates.
    fn find(&self, heap: &HeapMut<'_>, key: RawWord, atoms: &AtomTable) -> (u64, Option<usize>) {
        let hash = hash_term_exact(heap, key, atoms.fun_table());
        let pos = self.buckets.get(&hash).and_then(|indices| {
            indices.iter().copied().find(|&idx| {
                term_eq_exact_cross(heap, self.entries[idx].key, heap, key, Some(atoms))
            })
        });
        (hash, pos)
    }

    fn reindexed(entries: Vec<Arc<PersistentEntry>>, lit_version: u64) -> Self {
        let mut buckets: HashMap<u64, Vec<usize>> = HashMap::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            buckets.entry(entry.hash).or_default().push(idx);
        }
        let pool_bytes = entries.iter().map(|e| e.words_len * WORD_BYTES).sum();
        Self {
            entries,
            buckets,
            pool_bytes,
            lit_version,
        }
    }
}

/// Per-VM persistent-term store shared across all schedulers in a `CodeServer` / `CoreVm`.
pub struct CorePersistentTermTable {
    literals: Arc<LiteralPool>,
    write_lock: Mutex<()>,
    current: RwLock<Arc<PersistentTermSnapshot>>,
}

impl Default for CorePersistentTermTable {
    fn default() -> Self {
        Self::new()
    }
}

impl CorePersistentTermTable {
    /// An empty table over a literal pool of its own.
    #[must_use]
    pub fn new() -> Self {
        Self::with_literals(Arc::new(LiteralPool::new()))
    }

    /// An empty table that stores its bindings in `literals`, the pool the heaps that
    /// call it read their `SPACE_LITERAL` words from.
    #[must_use]
    pub fn with_literals(literals: Arc<LiteralPool>) -> Self {
        let lit_version = literals.version();
        Self {
            literals,
            write_lock: Mutex::new(()),
            current: RwLock::new(Arc::new(PersistentTermSnapshot::empty(lit_version))),
        }
    }

    /// The literal pool the table stores its bindings in.
    #[must_use]
    pub fn literals(&self) -> &Arc<LiteralPool> {
        &self.literals
    }

    #[inline]
    fn snapshot(&self) -> Arc<PersistentTermSnapshot> {
        Arc::clone(&*self.current.read().unwrap_or_else(|e| e.into_inner()))
    }

    fn publish(&self, next: PersistentTermSnapshot) -> Arc<PersistentTermSnapshot> {
        let mut guard = self.current.write().unwrap_or_else(|e| e.into_inner());
        core::mem::replace(&mut *guard, Arc::new(next))
    }

    /// Retires `entry`'s block: through the literal-area collector when its value may
    /// be held by a process; when the value is immediate, no process can hold it, so
    /// the block is freed as soon as no lookup can still reach it (`delete_tuple`).
    fn retire(&self, entry: &PersistentEntry) {
        if entry.value.is_direct_ptr() {
            self.literals.retire(entry.base);
        } else {
            let _ = entry.release_on_drop.set(Arc::clone(&self.literals));
        }
    }

    /// Runs `f` over `heap` with a literal space at least as new as `lit_version`, and
    /// returns the covering snapshot it used when `heap`'s own was older. A caller that
    /// hands out a stored literal asks the heap's owner to adopt that snapshot
    /// ([`HeapMut::request_literals`]).
    ///
    /// `heap` must read this table's pool: versions order the snapshots of one pool
    /// only, and a heap moved to another pool's snapshot misreads its own literals.
    fn with_covering<R>(
        &self,
        heap: &mut HeapMut<'_>,
        lit_version: u64,
        f: impl FnOnce(&mut HeapMut<'_>) -> R,
    ) -> (R, Option<LiteralSnapshot>) {
        if heap.lit.version() >= lit_version {
            return (f(heap), None);
        }
        debug_assert!(
            heap.lit.is_of(&self.literals) || heap.lit.len() == 1,
            "a persistent_term table read through another pool's literals"
        );
        let lits = self.literals.covering(lit_version);
        (heap.with_literal_view(&lits, f), Some(lits))
    }

    /// Looks up `key` (`=:=`) and returns its stored value, the same object on
    /// every call. `atoms` carries the VM's atom and fun tables, so a closure
    /// key is found whenever `=:=` calls the stored key and the probe equal.
    ///
    /// A stored object may lie past `heap`'s literal snapshot. The heap's owner then
    /// adopts a covering snapshot when this heap scope ends; until then `heap.lit` is
    /// the older one and cannot read the returned object.
    pub fn get(&self, heap: &mut HeapMut<'_>, atoms: &AtomTable, key: RawWord) -> Option<RawWord> {
        let snap = self.snapshot();
        if snap.entries.is_empty() {
            return None;
        }
        let (value, covering) = self.with_covering(heap, snap.lit_version, |heap| {
            let (_, pos) = snap.find(heap, key, atoms);
            pos.map(|idx| snap.entries[idx].value)
        });
        if let (Some(value), Some(lits)) = (value, &covering)
            && value.is_direct_ptr()
        {
            heap.request_literals(lits);
        }
        value
    }

    /// Materializes `[{Key, Value}, ...]` for `persistent_term:get/0`: a fresh list and
    /// pairs, a flat copy of each key, and each stored value itself.
    pub fn get_all(&self, heap: &mut HeapMut<'_>) -> Result<RawWord, HeapErr> {
        let snap = self.snapshot();
        if snap.entries.is_empty() {
            return Ok(RawWord::nil());
        }
        let (list, covering) = self.with_covering(heap, snap.lit_version, |heap| {
            let mut list = RawWord::nil();
            for entry in snap.entries.iter().rev() {
                let key = copy_literal_to_heap(heap, entry.key, &entry.cold_refs)?;
                let pair = heap.alloc_tuple2(key, entry.value);
                list = heap.alloc_cons(pair, list);
            }
            Ok(list)
        });
        if let Some(lits) = &covering {
            heap.request_literals(lits);
        }
        list
    }

    /// Publishes `(key, value)` (`persistent_term:put/2`). No-op if already
    /// `=:=` equal; `atoms` carries the VM's atom and fun tables, so an equal
    /// write is detected whenever `=:=` calls the stored key and value equal
    /// the new ones.
    pub fn put(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        key: RawWord,
        value: RawWord,
    ) -> Result<RawWord, HeapErr> {
        self.write(heap, atoms, key, value, false)?;
        Ok(RawWord::atom(ATOM_OK))
    }

    /// Publishes `(key, value)` if absent or `=:=`-identical
    /// (`persistent_term:put_new/2`), with the VM's atom and fun tables as
    /// [`Self::put`] does.
    pub fn put_new(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        key: RawWord,
        value: RawWord,
    ) -> Result<PersistentPutNewResult, HeapErr> {
        self.write(heap, atoms, key, value, true)
    }

    fn write(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        key: RawWord,
        value: RawWord,
        only_new: bool,
    ) -> Result<PersistentPutNewResult, HeapErr> {
        let guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let prev = self.snapshot();
        let (result, retired, replaced) = self
            .with_covering(heap, prev.lit_version, |heap| {
                let (hash, existing) = prev.find(heap, key, atoms);
                if let Some(pos) = existing {
                    // `put_common`: an `EQ` value changes nothing and keeps its identity.
                    if term_eq_exact_cross(
                        &*heap,
                        prev.entries[pos].value,
                        &*heap,
                        value,
                        Some(atoms),
                    ) {
                        return (Ok(PersistentPutNewResult::Ok), None, None);
                    }
                    if only_new {
                        return (Ok(PersistentPutNewResult::Conflict), None, None);
                    }
                }

                let mut cold_refs = Vec::new();
                // The block is built addressed from `0`, then shifted to where the pool
                // places it.
                let mut words = Vec::new();
                let stored = match copy_terms_into(
                    heap,
                    &[key, value],
                    &mut words,
                    SPACE_LITERAL,
                    &mut |word, slot, generation| {
                        for_each_cold_carrier(
                            heap.lit,
                            heap.cold,
                            word,
                            slot,
                            generation,
                            |cold| {
                                push_unique(&mut cold_refs, cold);
                            },
                        );
                    },
                ) {
                    Ok(stored) => stored,
                    Err(err) => return (Err(err), None, None),
                };
                let cold_refs: Arc<[ColdRef]> = Arc::from(cold_refs);
                let words_len = words.len();
                let block = self
                    .literals
                    .insert(words_len, Arc::clone(&cold_refs), |base, dst| {
                        dst.copy_from_slice(&words);
                        shift_literal_block(dst, base);
                    });
                let entry = Arc::new(PersistentEntry {
                    hash,
                    key: shift_literal_ptr(stored[0], block.base),
                    value: shift_literal_ptr(stored[1], block.base),
                    words_len,
                    base: block.base,
                    cold_refs,
                    release_on_drop: OnceLock::new(),
                });
                let lit_version = block.version.max(prev.lit_version);

                let mut entries = prev.entries.clone();
                let retired = if let Some(pos) = existing {
                    Some(core::mem::replace(&mut entries[pos], entry))
                } else {
                    entries.push(entry);
                    None
                };
                let replaced =
                    self.publish(PersistentTermSnapshot::reindexed(entries, lit_version));
                (Ok(PersistentPutNewResult::Ok), retired, Some(replaced))
            })
            .0;
        drop(guard);
        if let Some(old) = retired {
            self.retire(&old);
            drop(old);
        }
        drop((prev, replaced));
        result
    }

    /// Removes `key` (`persistent_term:erase/1`), returning `true` when an
    /// entry was erased; `atoms` carries the VM's atom and fun tables, so a
    /// closure key is erased whenever `=:=` calls the stored key and the probe
    /// equal.
    pub fn erase(&self, heap: &mut HeapMut<'_>, atoms: &AtomTable, key: RawWord) -> bool {
        let guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let prev = self.snapshot();
        if prev.entries.is_empty() {
            drop(guard);
            drop(prev);
            return false;
        }
        let ((_, found), _) =
            self.with_covering(heap, prev.lit_version, |heap| prev.find(heap, key, atoms));
        let Some(pos) = found else {
            drop(guard);
            drop(prev);
            return false;
        };
        let mut entries = prev.entries.clone();
        let removed = entries.remove(pos);
        let replaced = self.publish(PersistentTermSnapshot::reindexed(entries, prev.lit_version));
        drop(guard);
        self.retire(&removed);
        drop((removed, prev, replaced));
        true
    }

    /// Clears all entries (`erts_internal:erase_persistent_terms/0`).
    pub fn erase_all(&self) -> usize {
        let guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let prev = self.snapshot();
        let replaced = self.publish(PersistentTermSnapshot::empty(prev.lit_version));
        drop(guard);
        for entry in &prev.entries {
            self.retire(entry);
        }
        let count = prev.entries.len();
        drop((prev, replaced));
        count
    }

    /// Returns the live binding count and logical footprint for `persistent_term:info/0`.
    /// The footprint includes the snapshot struct, one struct per live entry,
    /// and its literal words. Container buffers, shared ownership bookkeeping,
    /// and off-heap resources are outside this estimate.
    #[must_use]
    pub fn info(&self) -> (usize, usize) {
        let snap = self.snapshot();
        let table_bytes = core::mem::size_of::<PersistentTermSnapshot>()
            + snap.entries.len() * core::mem::size_of::<PersistentEntry>();
        (snap.entries.len(), table_bytes + snap.pool_bytes)
    }

    /// Materializes `#{count => Count, memory => Bytes}` onto `heap`.
    pub fn info_map(&self, heap: &mut HeapMut<'_>, atoms: &AtomTable) -> Result<RawWord, HeapErr> {
        let (count, mem) = self.info();
        let k_count = RawWord::atom(atoms.intern("count"));
        let k_mem = RawWord::atom(atoms.intern("memory"));
        alloc_flatmap_pairs_raw(
            heap,
            &[
                (k_count, RawWord::small(count as i64)),
                (k_mem, RawWord::small(mem as i64)),
            ],
        )
    }

    /// Exports all active bindings in table order for boot snapshot capture.
    #[must_use]
    pub fn export_boot_snapshot(&self) -> Vec<PersistentSnapshotEntry> {
        let snap = self.snapshot();
        snap.entries
            .iter()
            .map(|e| PersistentSnapshotEntry {
                hash: e.hash,
                key: e.key,
                value: e.value,
                words_len: e.words_len,
                base: e.base,
                cold_ids: e.cold_refs.iter().map(ColdRef::id).collect(),
            })
            .collect()
    }

    /// Rehydrates a fresh table from validated boot bindings against the
    /// already-restored [`LiteralPool`] at `lit_version`.
    ///
    /// The boot image must preserve the exported key hashes and literal block
    /// coordinates. The caller must resolve every cold ID to its restored carrier.
    pub fn restore_boot_snapshot(
        &self,
        entries: &[PersistentSnapshotEntry],
        lit_version: u64,
        resolve_cold: impl Fn(ColdHandleId) -> Option<ColdRef>,
    ) {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let built: Vec<Arc<PersistentEntry>> = entries
            .iter()
            .map(|e| {
                let cold_refs: Vec<ColdRef> = e
                    .cold_ids
                    .iter()
                    .filter_map(|&id| resolve_cold(id))
                    .collect();
                Arc::new(PersistentEntry {
                    hash: e.hash,
                    key: e.key,
                    value: e.value,
                    words_len: e.words_len,
                    base: e.base,
                    cold_refs: Arc::from(cold_refs),
                    release_on_drop: OnceLock::new(),
                })
            })
            .collect();
        self.publish(PersistentTermSnapshot::reindexed(built, lit_version));
    }
}

fn push_unique(carriers: &mut Vec<ColdRef>, cold: &ColdRef) {
    if !carriers.iter().any(|c| c.same_custody(cold)) {
        carriers.push(cold.clone());
    }
}

/// Copies `literal` (a stored key) into `heap` without sharing, as `copy_struct` does.
/// `cold_refs` are the binding's carriers; the copy takes those of the key's handles.
fn copy_literal_to_heap(
    heap: &mut HeapMut<'_>,
    literal: RawWord,
    cold_refs: &[ColdRef],
) -> Result<RawWord, HeapErr> {
    if !literal.is_direct_ptr() {
        return Ok(literal);
    }
    let mut words: EtsWordVec = Vec::new_in(OriginAlloc::new());
    let mut row_cold: EtsColdVec = Vec::new_in(OriginAlloc::new());
    let root = copy_terms_into(
        heap,
        &[literal],
        &mut words,
        SPACE_DETACHED,
        &mut |_, slot, generation| {
            for carrier in cold_refs {
                let id = carrier.id();
                if id.slot_idx == slot
                    && id.generation == generation
                    && !row_cold.iter().any(|c| c.same_custody(carrier))
                {
                    row_cold.push(carrier.clone());
                }
            }
        },
    )?[0];
    let row = DetachedRow::from_parts(words, Vec::new_in(OriginAlloc::new()), row_cold, root);
    Ok(row.copy_to_heap(heap, root))
}

/// The pointer tag of a heap object reference, direct or in overflow scratch.
#[inline]
fn object_tag(w: RawWord) -> Option<u64> {
    if w.is_direct_ptr() {
        Some(w.0 & TAG_MASK)
    } else {
        w.as_overflow_ref().map(|(tag, _)| tag)
    }
}

/// Appends a copy of each of `roots` to `out` and returns the copies, addressed as
/// `space` pointers to their absolute index in `out`.
///
/// This is `copy_shared_perform` with `copy_literals` set: a runtime object reached
/// twice is copied once, while every occurrence of a `SPACE_LITERAL` object is copied
/// flat. Off-heap binaries become heap binaries, the layout module literals already
/// use, and `on_cold` receives each cold handle's source word and custody key.
/// The copy is a breadth-first scan of `out`, so deep terms use no recursion.
fn copy_terms_into<A: Allocator>(
    heap: &HeapMut<'_>,
    roots: &[RawWord],
    out: &mut Vec<RawWord, A>,
    space: usize,
    on_cold: &mut dyn FnMut(RawWord, u32, u32),
) -> Result<Vec<RawWord>, HeapErr> {
    let mut memo: HashMap<u64, RawWord> = HashMap::new();
    let mut scan = out.len();
    let mut copied = Vec::with_capacity(roots.len());
    for &root in roots {
        copied.push(place_object(heap, root, out, space, &mut memo, on_cold)?);
    }
    while scan < out.len() {
        let w0 = out[scan];
        let (start, end, total) = if (w0.0 & TAG_MASK) == TAG_HEADER {
            let layout = decode_header_layout(w0.0).ok_or(HeapErr::BadArg)?;
            (layout.traced_start, layout.traced_end, layout.total_words)
        } else {
            (0, 2, 2)
        };
        for off in start..end {
            let field = out[scan + off];
            out[scan + off] = place_object(heap, field, out, space, &mut memo, on_cold)?;
        }
        scan += total;
    }
    Ok(copied)
}

/// Appends the object `w` names to `out` with its fields still naming the source, or
/// returns its earlier copy.
fn place_object<A: Allocator>(
    heap: &HeapMut<'_>,
    w: RawWord,
    out: &mut Vec<RawWord, A>,
    space: usize,
    memo: &mut HashMap<u64, RawWord>,
    on_cold: &mut dyn FnMut(RawWord, u32, u32),
) -> Result<RawWord, HeapErr> {
    let Some(tag) = object_tag(w) else {
        return Ok(w);
    };
    let literal = w.is_direct_ptr() && w.ptr_space() == SPACE_LITERAL;
    if !literal && let Some(&done) = memo.get(&w.0) {
        return Ok(done);
    }
    let idx = out.len();
    if tag == TAG_CONS {
        let pair = heap
            .object_tail(w, TAG_CONS)
            .and_then(|s| s.get(..2))
            .ok_or(HeapErr::BadArg)?;
        out.extend_from_slice(pair);
    } else {
        let tail = heap.object_tail(w, tag).ok_or(HeapErr::BadArg)?;
        let hdr = *tail.first().ok_or(HeapErr::BadArg)?;
        let layout = decode_header_layout(hdr.0).ok_or(HeapErr::BadArg)?;
        if layout.marks_refc_bin {
            let byte_len = RawWord::header_payload(hdr.0);
            let bin_id = tail.get(1).ok_or(HeapErr::BadArg)?.0 as u32;
            let bytes = heap
                .bins
                .get_slice(bin_id, byte_len)
                .ok_or(HeapErr::BadArg)?;
            out.push(RawWord::heap_bin_header(byte_len));
            let data = out.len();
            out.resize(data + byte_len.div_ceil(WORD_BYTES), RawWord(0));
            pack_bytes_le_into_slice(&mut out[data..], bytes);
        } else {
            let obj = tail.get(..layout.total_words).ok_or(HeapErr::BadArg)?;
            if let Some((slot, generation)) = cold_handle_key(obj) {
                on_cold(w, slot, generation);
            }
            out.extend_from_slice(obj);
        }
    }
    let copy = RawWord::direct(tag, space, idx);
    if !literal {
        memo.insert(w.0, copy);
    }
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cold_resources::{SharedColdResourceTable, alloc_cold_handle_in_heap};
    use crate::region::RegionOwner;
    use dreamvm_core_word::{
        CLOSURE_FLAG_HAS_MOD_ID, CLOSURE_FLAG_WIRE_FUN, FunIdentity, FunIdentityTable, FunLambda,
        SPACE_YOUNG,
    };

    fn table_and_heap() -> (CorePersistentTermTable, RegionOwner, AtomTable) {
        let table = CorePersistentTermTable::new();
        let owner = RegionOwner::with_literals(64, 64, table.literals().snapshot());
        (table, owner, AtomTable::with_bootstrap())
    }

    #[test]
    fn copied_literal_keys_and_values_keep_their_cold_handles() {
        let (table, mut writer, atoms) = table_and_heap();
        let resources = SharedColdResourceTable::new();
        let key_source = RawWord::atom(7);
        let value_source = RawWord::atom(8);
        writer
            .with_heap_mut(|heap| {
                for source in [key_source, value_source] {
                    let cold = resources.alloc_resource(source);
                    let handle = alloc_cold_handle_in_heap(heap, &cold);
                    let value = heap.alloc_tuple(&[handle]);
                    table.put(heap, &atoms, source, value).unwrap();
                }
            })
            .unwrap();
        drop(writer);

        let mut reader = RegionOwner::with_literals(64, 0, table.literals().snapshot());
        let ((key, value), _) = reader
            .with_heap_mut(|heap| {
                (
                    table.get(heap, &atoms, key_source).unwrap(),
                    table.get(heap, &atoms, value_source).unwrap(),
                )
            })
            .unwrap();
        reader
            .with_heap_mut(|heap| {
                assert!(heap.cold.is_empty());
                table.put(heap, &atoms, key, value).unwrap();
                assert!(table.erase(heap, &atoms, key_source));
                assert!(table.erase(heap, &atoms, value_source));
            })
            .unwrap();
        drop(reader);

        assert!(table.literals().switch_area());
        assert!(table.literals().switch_area());
        assert!(!table.literals().switch_area());
        assert_eq!(
            resources.live_count(),
            2,
            "the new binding owns both handles"
        );
        let snap = table.snapshot();
        assert_eq!(snap.entries[0].cold_refs.len(), 2);
        drop(snap);
        assert_eq!(table.erase_all(), 1);
        assert!(table.literals().switch_area());
        assert!(!table.literals().switch_area());
        assert_eq!(resources.live_count(), 0);
    }

    #[test]
    fn lookups_return_the_stored_object_and_publish_coverage() {
        let (table, mut owner, atoms) = table_and_heap();
        let ((), _) = owner
            .with_heap_mut(|heap| {
                let inner = heap.alloc_tuple(&[RawWord::small(1), RawWord::small(2)]);
                let value = heap.alloc_tuple(&[inner, inner]);
                table.put(heap, &atoms, RawWord::atom(7), value).unwrap();
            })
            .unwrap();
        let top = owner.young_top;
        let (first, _) = owner
            .with_heap_mut(|heap| table.get(heap, &atoms, RawWord::atom(7)).unwrap())
            .unwrap();
        // The owner adopted a snapshot that resolves the literal it was handed.
        assert_eq!(first.ptr_space(), SPACE_LITERAL);
        assert!(owner.lit.len() > first.ptr_index());
        let (second, _) = owner
            .with_heap_mut(|heap| table.get(heap, &atoms, RawWord::atom(7)).unwrap())
            .unwrap();
        assert_eq!(first, second);
        // Runtime sharing survives the copy: both elements are one object.
        let idx = first.ptr_index();
        assert_eq!(owner.lit[idx + 1], owner.lit[idx + 2]);
        assert_eq!(owner.young_top, top, "a lookup allocates no heap words");
    }

    #[test]
    fn only_a_returned_stored_object_moves_the_reader_to_a_newer_snapshot() {
        let (table, mut writer, atoms) = table_and_heap();
        let mut reader = RegionOwner::with_literals(64, 0, table.literals().snapshot());
        let ((), _) = writer
            .with_heap_mut(|heap| {
                let boxed = heap.alloc_tuple(&[RawWord::small(1)]);
                table.put(heap, &atoms, RawWord::atom(1), boxed).unwrap();
                let key = heap.alloc_tuple(&[RawWord::small(2)]);
                table.put(heap, &atoms, key, RawWord::atom(9)).unwrap();
            })
            .unwrap();
        let before = reader.lit.version();
        let ((missing, immediate), _) = reader
            .with_heap_mut(|heap| {
                let key = heap.alloc_tuple(&[RawWord::small(2)]);
                (
                    table.get(heap, &atoms, RawWord::atom(5)),
                    table.get(heap, &atoms, key),
                )
            })
            .unwrap();
        assert_eq!((missing, immediate), (None, Some(RawWord::atom(9))));
        assert_eq!(reader.lit.version(), before, "nothing to read through it");
        let (boxed, _) = reader
            .with_heap_mut(|heap| table.get(heap, &atoms, RawWord::atom(1)).unwrap())
            .unwrap();
        assert!(reader.lit.version() > before);
        assert!(reader.lit.len() > boxed.ptr_index());
    }

    #[test]
    fn equal_puts_keep_identity_and_info_tracks_stored_words() {
        let (table, mut owner, atoms) = table_and_heap();
        let (c0, m0) = table.info();
        assert_eq!(c0, 0);
        let ((), _) = owner
            .with_heap_mut(|heap| {
                table
                    .put(heap, &atoms, RawWord::atom(1), RawWord::atom(2))
                    .unwrap();
            })
            .unwrap();
        let (c1, m1) = table.info();
        assert_eq!(c1, 1);
        assert!(m1 > m0);
        let (first, _) = owner
            .with_heap_mut(|heap| {
                let v =
                    heap.alloc_tuple(&[RawWord::small(1), RawWord::small(2), RawWord::small(3)]);
                table.put(heap, &atoms, RawWord::atom(3), v).unwrap();
                table.get(heap, &atoms, RawWord::atom(3)).unwrap()
            })
            .unwrap();
        let (c2, m2) = table.info();
        assert_eq!(c2, 2);
        assert!(m2 > m1);
        let (again, _) = owner
            .with_heap_mut(|heap| {
                let v =
                    heap.alloc_tuple(&[RawWord::small(1), RawWord::small(2), RawWord::small(3)]);
                table.put(heap, &atoms, RawWord::atom(3), v).unwrap();
                assert_eq!(
                    table
                        .put_new(heap, &atoms, RawWord::atom(3), RawWord::nil())
                        .unwrap(),
                    PersistentPutNewResult::Conflict
                );
                table.get(heap, &atoms, RawWord::atom(3)).unwrap()
            })
            .unwrap();
        assert_eq!(first, again);
        assert_eq!(table.info(), (2, m2));
        let ((), _) = owner
            .with_heap_mut(|heap| {
                assert!(table.erase(heap, &atoms, RawWord::atom(3)));
                assert!(!table.erase(heap, &atoms, RawWord::atom(3)));
            })
            .unwrap();
        assert_eq!(table.info(), (1, m1));
    }

    #[test]
    fn retired_bindings_go_to_the_collector_or_free_after_their_last_lookup() {
        let (table, mut owner, atoms) = table_and_heap();
        let ((), _) = owner
            .with_heap_mut(|heap| {
                let boxed = heap.alloc_tuple(&[RawWord::small(1)]);
                table.put(heap, &atoms, RawWord::atom(1), boxed).unwrap();
                let key = heap.alloc_tuple(&[RawWord::small(2)]);
                table.put(heap, &atoms, key, RawWord::atom(9)).unwrap();
                // Two immediates take no range at all.
                table
                    .put(heap, &atoms, RawWord::atom(3), RawWord::atom(9))
                    .unwrap();
            })
            .unwrap();
        let live = table.literals().stats().block_words;
        // A lookup in progress holds the table snapshot that still has the binding.
        let held = table.snapshot();
        let ((), _) = owner
            .with_heap_mut(|heap| {
                assert!(table.erase(heap, &atoms, RawWord::atom(1)));
                let key = heap.alloc_tuple(&[RawWord::small(2)]);
                assert!(table.erase(heap, &atoms, key));
                assert!(table.erase(heap, &atoms, RawWord::atom(3)));
            })
            .unwrap();
        // The boxed value may be held by a process: it waits for the collector.
        assert_eq!(table.literals().take_notifications(), 1);
        assert_eq!(table.literals().stats().block_words, live);
        drop(held);
        // The immediate one is freed once no lookup can reach it.
        assert!(table.literals().stats().block_words < live);
        assert!(table.literals().switch_area());
        assert!(!table.literals().switch_area());
        assert_eq!(table.literals().stats().block_words, 0);
    }

    #[test]
    fn closure_keys_look_up_and_no_op_through_decoded_copies_like_eqeq() {
        let funs = Arc::new(FunIdentityTable::default());
        let atoms = AtomTable::with_bootstrap();
        atoms.attach_fun_table(Arc::clone(&funs));
        let m_atom = atoms.intern("m");
        // A loaded fun and its decoded copy are one fun to `=:=`, while their
        // raw words differ.
        funs.record(
            70,
            FunIdentity {
                module_atom: m_atom,
                uniq: [0x5A; 16],
                lambdas: Box::new([FunLambda {
                    index: 0,
                    old_uniq: -11,
                    arity: 0,
                }]),
            },
        );
        let decoded_copy = |heap: &mut HeapMut<'_>| {
            let uniq = crate::binary::alloc_binary_raw(heap, &[0x5A; 16]);
            heap.alloc_closure(
                CLOSURE_FLAG_WIRE_FUN,
                u64::from(m_atom),
                &[
                    RawWord::small(0),
                    RawWord::small(-11),
                    uniq,
                    RawWord::local_pid(0, 1, 0),
                ],
            )
        };

        // The helper's seed atom table has no fun table; this test carries its
        // own, with the two module generations recorded below.
        let (table, mut owner, _) = table_and_heap();
        let ((stored_word,), _) = owner
            .with_heap_mut(|heap| {
                let gen1 = heap.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, 70, &[]);
                let value = heap.alloc_tuple(&[RawWord::atom(atoms.intern("v"))]);
                table.put(heap, &atoms, gen1, value).unwrap();
                // The binding's value is one stored literal object from here on.
                let stored = table.get(heap, &atoms, gen1).unwrap();
                (stored,)
            })
            .unwrap();

        // The decoded copy looks the binding up, as `=:=` says.
        let ((found, count), _) = owner
            .with_heap_mut(|heap| {
                let copy = decoded_copy(heap);
                let found = table.get(heap, &atoms, copy);
                let (count, _) = table.info();
                (found, count)
            })
            .unwrap();
        assert_eq!(found, Some(stored_word), "lookup agrees with `=:=`");
        assert_eq!(count, 1);

        // An equal write through the decoded copy changes nothing and keeps the
        // stored object's identity.
        let ((identity_kept, count), _) = owner
            .with_heap_mut(|heap| {
                let copy = decoded_copy(heap);
                let equal_value = heap.alloc_tuple(&[RawWord::atom(atoms.intern("v"))]);
                table.put(heap, &atoms, copy, equal_value).unwrap();
                let kept = table.get(heap, &atoms, copy);
                let (count, _) = table.info();
                (kept, count)
            })
            .unwrap();
        assert_eq!(
            identity_kept,
            Some(stored_word),
            "an equal put keeps its identity"
        );
        assert_eq!(count, 1);

        // `put_new` sees the key as present through the decoded copy.
        let ((conflict, count), _) = owner
            .with_heap_mut(|heap| {
                let copy = decoded_copy(heap);
                let other = heap.alloc_tuple(&[RawWord::atom(atoms.intern("other"))]);
                let conflict = table.put_new(heap, &atoms, copy, other);
                let (count, _) = table.info();
                (conflict, count)
            })
            .unwrap();
        assert_eq!(conflict, Ok(PersistentPutNewResult::Conflict));
        assert_eq!(count, 1);

        // Erasing through the gen-2 fun removes the one binding.
        let ((erased, count), _) = owner
            .with_heap_mut(|heap| {
                let copy = decoded_copy(heap);
                let erased = table.erase(heap, &atoms, copy);
                let (count, _) = table.info();
                (erased, count)
            })
            .unwrap();
        assert!(erased);
        assert_eq!(count, 0);
    }

    #[test]
    fn snapshot_copies_keys_and_shares_values() {
        let (table, mut owner, atoms) = table_and_heap();
        let ((), _) = owner
            .with_heap_mut(|heap| {
                let key = heap.alloc_tuple(&[RawWord::atom(5)]);
                let value = heap.alloc_tuple(&[RawWord::atom(6)]);
                table.put(heap, &atoms, key, value).unwrap();
            })
            .unwrap();
        let (list, _) = owner
            .with_heap_mut(|heap| table.get_all(heap).unwrap())
            .unwrap();
        let (pair, value) = owner
            .with_turn_read(list, |read, l| {
                let (pair, _) = read.as_cons(l).unwrap();
                let key = read.tuple_element_1based(pair, 1).unwrap();
                let value = read.tuple_element_1based(pair, 2).unwrap();
                (key.raw(), value.raw())
            })
            .unwrap();
        assert_eq!(pair.ptr_space(), SPACE_YOUNG, "keys are copied");
        assert_eq!(value.ptr_space(), SPACE_LITERAL, "values are shared");
    }
}
