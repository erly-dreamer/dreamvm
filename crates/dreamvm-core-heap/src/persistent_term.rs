//! Per-VM persistent-term table (`CorePersistentTermTable`) backed by immutable
//! `SPACE_DETACHED` (`DetachedRow`) snapshots under `OriginAlloc<Ets>`.
//!
//! Readers clone an `Arc<PersistentTermSnapshot>` in `O(1)` and release the read lock
//! before copying values into the calling actor's heap (`0` writer contention on reads).
//! Writers serialize under a single `Mutex<()>`, check idempotence (`=:=`), and atomically
//! publish a replacement `Arc<PersistentTermSnapshot>`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use dreamvm_core_word::{ATOM_OK, AtomTable, RawWord, SPACE_YOUNG, TAG_CONS, TAG_TUPLE};

use crate::ets_full::{DetachedRow, hash_term_exact, term_eq_exact_cross};
use crate::flatmap::alloc_flatmap_pairs_raw;
use crate::region::{HeapErr, HeapMut};

/// Outcome of `CorePersistentTermTable::put_new`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistentPutNewResult {
    /// Key was absent and inserted, or key already mapped to an `=:=`-identical value.
    Ok,
    /// Key already mapped to a distinct (`=/=`) value; OTP `persistent_term:put_new/2` raises `badarg`.
    Conflict,
}

struct PersistentEntry {
    hash: u64,
    key: DetachedRow,
    value: DetachedRow,
    memory_bytes: usize,
}

#[derive(Default)]
struct PersistentTermSnapshot {
    entries: Vec<Arc<PersistentEntry>>,
    buckets: HashMap<u64, Vec<usize>>,
    total_memory_bytes: usize,
}

/// Per-VM persistent-term store shared across all schedulers in a `CodeServer` / `CoreVm`.
pub struct CorePersistentTermTable {
    write_lock: Mutex<()>,
    current: RwLock<Arc<PersistentTermSnapshot>>,
}

impl Default for CorePersistentTermTable {
    fn default() -> Self {
        Self::new()
    }
}

impl CorePersistentTermTable {
    /// Creates an empty per-VM persistent-term table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            write_lock: Mutex::new(()),
            current: RwLock::new(Arc::new(PersistentTermSnapshot::default())),
        }
    }

    #[inline]
    fn snapshot(&self) -> Arc<PersistentTermSnapshot> {
        Arc::clone(&*self.current.read().unwrap_or_else(|e| e.into_inner()))
    }

    fn row_memory_bytes(row: &DetachedRow) -> usize {
        let word_bytes = row.words.len() * core::mem::size_of::<RawWord>();
        let bin_bytes: usize = row.shared_bins.iter().map(|b| b.len()).sum();
        word_bytes.saturating_add(bin_bytes)
    }

    /// Looks up `key` (`=:=`) and copies its stored value into `heap` if present.
    pub fn get(&self, heap: &mut HeapMut<'_>, key: RawWord) -> Option<RawWord> {
        let snap = self.snapshot();
        if snap.entries.is_empty() {
            return None;
        }
        let h = hash_term_exact(&*heap, key);
        let indices = snap.buckets.get(&h)?;
        for &idx in indices {
            let entry = snap.entries.get(idx)?;
            if term_eq_exact_cross(&entry.key, entry.key.root, &*heap, key) {
                return Some(entry.value.copy_to_heap(heap, entry.value.root));
            }
        }
        None
    }

    /// Materializes `[{Key, Value}, ...]` for `persistent_term:get/0` into `heap`.
    pub fn get_all(&self, heap: &mut HeapMut<'_>) -> RawWord {
        let snap = self.snapshot();
        let mut list = RawWord::nil();
        for entry in snap.entries.iter().rev() {
            let k = entry.key.copy_to_heap(heap, entry.key.root);
            let v = entry.value.copy_to_heap(heap, entry.value.root);
            let tup = alloc_pair_tuple(heap, k, v);
            list = alloc_cons(heap, tup, list);
        }
        list
    }

    /// Publishes `(key, value)` (`persistent_term:put/2`). No-op if already `=:=` equal.
    pub fn put(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        value: RawWord,
    ) -> Result<RawWord, HeapErr> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let prev = self.snapshot();
        let h = hash_term_exact(&*heap, key);

        let mut existing_pos: Option<usize> = None;
        if let Some(indices) = prev.buckets.get(&h) {
            for &idx in indices {
                if let Some(entry) = prev.entries.get(idx)
                    && term_eq_exact_cross(&entry.key, entry.key.root, &*heap, key)
                {
                    if term_eq_exact_cross(&entry.value, entry.value.root, &*heap, value) {
                        return Ok(RawWord::atom(ATOM_OK));
                    }
                    existing_pos = Some(idx);
                    break;
                }
            }
        }

        let det_key = DetachedRow::from_heap_mut(heap, key)?;
        let det_val = DetachedRow::from_heap_mut(heap, value)?;
        let entry_bytes = 24usize
            .saturating_add(Self::row_memory_bytes(&det_key))
            .saturating_add(Self::row_memory_bytes(&det_val));
        let new_entry = Arc::new(PersistentEntry {
            hash: h,
            key: det_key,
            value: det_val,
            memory_bytes: entry_bytes,
        });

        let mut entries = prev.entries.clone();
        let mut buckets = prev.buckets.clone();
        let mut total_memory_bytes = prev.total_memory_bytes;

        if let Some(pos) = existing_pos {
            total_memory_bytes = total_memory_bytes
                .saturating_sub(entries[pos].memory_bytes)
                .saturating_add(entry_bytes);
            entries[pos] = new_entry;
        } else {
            let pos = entries.len();
            entries.push(new_entry);
            buckets.entry(h).or_default().push(pos);
            total_memory_bytes = total_memory_bytes.saturating_add(entry_bytes);
        }

        let next = Arc::new(PersistentTermSnapshot {
            entries,
            buckets,
            total_memory_bytes,
        });
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = next;
        drop(prev);
        Ok(RawWord::atom(ATOM_OK))
    }

    /// Publishes `(key, value)` if absent or `=:=`-identical (`persistent_term:put_new/2`).
    pub fn put_new(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        value: RawWord,
    ) -> Result<PersistentPutNewResult, HeapErr> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let prev = self.snapshot();
        let h = hash_term_exact(&*heap, key);

        if let Some(indices) = prev.buckets.get(&h) {
            for &idx in indices {
                if let Some(entry) = prev.entries.get(idx)
                    && term_eq_exact_cross(&entry.key, entry.key.root, &*heap, key)
                {
                    if term_eq_exact_cross(&entry.value, entry.value.root, &*heap, value) {
                        return Ok(PersistentPutNewResult::Ok);
                    }
                    return Ok(PersistentPutNewResult::Conflict);
                }
            }
        }

        let det_key = DetachedRow::from_heap_mut(heap, key)?;
        let det_val = DetachedRow::from_heap_mut(heap, value)?;
        let entry_bytes = 24usize
            .saturating_add(Self::row_memory_bytes(&det_key))
            .saturating_add(Self::row_memory_bytes(&det_val));
        let new_entry = Arc::new(PersistentEntry {
            hash: h,
            key: det_key,
            value: det_val,
            memory_bytes: entry_bytes,
        });

        let mut entries = prev.entries.clone();
        let mut buckets = prev.buckets.clone();
        let pos = entries.len();
        entries.push(new_entry);
        buckets.entry(h).or_default().push(pos);
        let total_memory_bytes = prev.total_memory_bytes.saturating_add(entry_bytes);

        let next = Arc::new(PersistentTermSnapshot {
            entries,
            buckets,
            total_memory_bytes,
        });
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = next;
        drop(prev);
        Ok(PersistentPutNewResult::Ok)
    }

    /// Removes `key` (`persistent_term:erase/1`), returning `true` when an entry was erased.
    pub fn erase(&self, heap: &HeapMut<'_>, key: RawWord) -> bool {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let prev = self.snapshot();
        if prev.entries.is_empty() {
            return false;
        }
        let h = hash_term_exact(heap, key);
        let mut found_pos: Option<usize> = None;
        if let Some(indices) = prev.buckets.get(&h) {
            for &idx in indices {
                if let Some(entry) = prev.entries.get(idx)
                    && term_eq_exact_cross(&entry.key, entry.key.root, heap, key)
                {
                    found_pos = Some(idx);
                    break;
                }
            }
        }
        let Some(pos) = found_pos else {
            return false;
        };

        let mut entries = prev.entries.clone();
        let removed = entries.swap_remove(pos);
        let total_memory_bytes = prev.total_memory_bytes.saturating_sub(removed.memory_bytes);
        let mut buckets: HashMap<u64, Vec<usize>> = HashMap::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            buckets.entry(entry.hash).or_default().push(idx);
        }

        let next = Arc::new(PersistentTermSnapshot {
            entries,
            buckets,
            total_memory_bytes,
        });
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = next;
        drop(removed);
        drop(prev);
        true
    }

    /// Clears all entries (`erts_internal:erase_persistent_terms/0`).
    pub fn erase_all(&self) -> usize {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::mem::replace(
            &mut *self.current.write().unwrap_or_else(|e| e.into_inner()),
            Arc::new(PersistentTermSnapshot::default()),
        );
        prev.entries.len()
    }

    /// Returns `(count, memory_bytes)` for `persistent_term:info/0`.
    #[must_use]
    pub fn info(&self) -> (usize, usize) {
        let snap = self.snapshot();
        (snap.entries.len(), snap.total_memory_bytes)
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
}

#[inline]
fn alloc_pair_tuple(heap: &mut HeapMut<'_>, a: RawWord, b: RawWord) -> RawWord {
    let top = heap.young_top;
    if let Some(dst) = heap.young.get_mut(top..top + 3) {
        dst[0] = RawWord::tuple_header(2);
        dst[1] = a;
        dst[2] = b;
        heap.young_top = top + 3;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_tuple(&[a, b])
    }
}

#[inline]
fn alloc_cons(heap: &mut HeapMut<'_>, head: RawWord, tail: RawWord) -> RawWord {
    let top = heap.young_top;
    if let Some(dst) = heap.young.get_mut(top..top + 2) {
        dst[0] = head;
        dst[1] = tail;
        heap.young_top = top + 2;
        RawWord::direct(TAG_CONS, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_cons(head, tail)
    }
}
