//! The fallback `application` environment table (`application:get_env/2,3`,
//! `set_env`, `unset_env`, `get_all_env`) the interpreter serves while no real
//! `application_controller` runs.
//!
//! OTP keeps the environment in an ETS table, so every read is a copy: values live as
//! immutable `SPACE_DETACHED` (`DetachedRow`) rows and each lookup copies its row into
//! the caller's heap. Readers clone an `Arc` snapshot and release the lock before
//! copying; writers serialize under one `Mutex<()>` and publish a replacement.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use dreamvm_core_word::{ATOM_OK, RawWord, SPACE_YOUNG, TAG_CONS, TAG_TUPLE};

use crate::ets_full::{DetachedRow, hash_term_exact, term_eq_exact_cross};
use crate::region::{HeapErr, HeapMut};

struct AppEnvEntry {
    hash: u64,
    key: DetachedRow,
    value: DetachedRow,
}

#[derive(Default)]
struct AppEnvSnapshot {
    entries: Vec<Arc<AppEnvEntry>>,
    buckets: HashMap<u64, Vec<usize>>,
}

/// One VM's fallback application environment, keyed by `{App, Key}`.
pub struct AppEnvTable {
    write_lock: Mutex<()>,
    current: RwLock<Arc<AppEnvSnapshot>>,
}

impl Default for AppEnvTable {
    fn default() -> Self {
        Self::new()
    }
}

impl AppEnvTable {
    /// Creates an empty table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            write_lock: Mutex::new(()),
            current: RwLock::new(Arc::new(AppEnvSnapshot::default())),
        }
    }

    #[inline]
    fn snapshot(&self) -> Arc<AppEnvSnapshot> {
        Arc::clone(&*self.current.read().unwrap_or_else(|e| e.into_inner()))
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

    /// Materializes `[{Key, Value}, ...]` for every entry into `heap`.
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

    /// Binds `key` to a copy of `value`. A no-op if already bound to an `=:=` value.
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
        let new_entry = Arc::new(AppEnvEntry {
            hash: h,
            key: det_key,
            value: det_val,
        });

        let mut entries = prev.entries.clone();
        let mut buckets = prev.buckets.clone();
        if let Some(pos) = existing_pos {
            entries[pos] = new_entry;
        } else {
            let pos = entries.len();
            entries.push(new_entry);
            buckets.entry(h).or_default().push(pos);
        }

        let next = Arc::new(AppEnvSnapshot { entries, buckets });
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = next;
        drop(prev);
        Ok(RawWord::atom(ATOM_OK))
    }

    /// Removes `key`, returning `true` when an entry was erased.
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
        let mut buckets: HashMap<u64, Vec<usize>> = HashMap::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            buckets.entry(entry.hash).or_default().push(idx);
        }

        let next = Arc::new(AppEnvSnapshot { entries, buckets });
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = next;
        drop(removed);
        drop(prev);
        true
    }

    /// Exports all active fallback application-environment `(hash, key, value)` entries.
    #[must_use]
    pub fn export_boot_snapshot(&self) -> Vec<(u64, DetachedRow, DetachedRow)> {
        let snap = self.snapshot();
        snap.entries
            .iter()
            .map(|e| (e.hash, e.key.clone(), e.value.clone()))
            .collect()
    }

    /// Restores fallback application-environment entries from a boot snapshot.
    pub fn restore_boot_snapshot(&self, items: Vec<(u64, DetachedRow, DetachedRow)>) {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = Vec::with_capacity(items.len());
        let mut buckets: HashMap<u64, Vec<usize>> = HashMap::with_capacity(items.len());
        for (idx, (hash, key, value)) in items.into_iter().enumerate() {
            entries.push(Arc::new(AppEnvEntry { hash, key, value }));
            buckets.entry(hash).or_default().push(idx);
        }
        *self.current.write().unwrap_or_else(|e| e.into_inner()) =
            Arc::new(AppEnvSnapshot { entries, buckets });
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
