//! Thin compatibility facade (`EtsShard`) and `EtsRegistry` over
//! [`crate::ets_full`]'s canonical `SPACE_DETACHED` ETS engine.

use core::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_core_word::{HDR_SUBTAG_MASK, RawWord, TAG_BOXED};

use crate::ets_full::{EtsTable, EtsTableType};
use crate::origin_alloc::{Ets, OriginAlloc};
use crate::region::{HeapErr, HeapMut};

pub use crate::ets_full::SetShard as EtsShard;

pub const ETS_TID_REF_FLAG: u64 = 1_u64 << 62;

/// Metadata + handle for a live 4-mode `ets_full::EtsTable` inside [`EtsRegistry`].
#[derive(Clone)]
pub struct RegisteredEtsTable {
    pub id: u32,
    pub name_atom: u32,
    pub named_table: bool,
    pub owner_pid: RawWord,
    pub table_type: EtsTableType,
    pub protection_atom: u32,
    pub keypos_1based: usize,
    pub table: Arc<EtsTable>,
}

struct EtsRegistryInner {
    tables: Vec<Option<RegisteredEtsTable>, OriginAlloc<Ets>>,
    named: HashMap<u32, u32>,
}

static NEXT_ETS_REGISTRY_ID: AtomicU64 = AtomicU64::new(1);
static ETS_REGISTRY_DROP_HOOKS: RwLock<Vec<fn(u64)>> = RwLock::new(Vec::new());
static ETS_TABLE_COUNT_HOOK: std::sync::OnceLock<fn(u64) -> Option<usize>> =
    std::sync::OnceLock::new();

/// Registers the callback [`EtsRegistry::table_count`] asks first, with
/// [`EtsRegistry::instance_id`]: an upper-tier registry re-hosting this one's
/// tables answers its own count, and `None` leaves the count to this registry.
pub fn register_ets_table_count_hook(hook: fn(u64) -> Option<usize>) {
    let _ = ETS_TABLE_COUNT_HOOK.set(hook);
}

/// Registers a callback invoked with [`EtsRegistry::instance_id`] whenever an [`EtsRegistry`]
/// drops, allowing upper-tier re-hosted registries to release fallback state without upward deps.
pub fn register_ets_registry_drop_hook(hook: fn(u64)) {
    let mut guard = ETS_REGISTRY_DROP_HOOKS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !guard.iter().any(|&f| core::ptr::fn_addr_eq(f, hook)) {
        guard.push(hook);
    }
}

/// VM-owned 4-mode ETS table registry (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`)
/// accounted under `OriginAlloc<Ets>`.
///
/// This is the legacy compatibility facade: callers must pass table identifiers (a name
/// atom or an [`ETS_TID_REF_FLAG`]-tagged local ref) only to the `EtsRegistry` instance
/// that issued them, because numeric slot lookups are local to this registry. Neither
/// `EtsRegistry` nor `ets_full` checks a caller's access mode; per-caller `AccessMode`
/// enforcement lives in `dreamvm-ets`'s selected re-hosted registry, while the legacy
/// `dreamvm-core-bif` adapter calls straight through without an access check.
pub struct EtsRegistry {
    instance_id: u64,
    inner: RwLock<EtsRegistryInner>,
    pub nodes: dreamvm_core_word::NodeIdentityTable,
}

impl Drop for EtsRegistry {
    fn drop(&mut self) {
        let hooks: Vec<fn(u64)> = ETS_REGISTRY_DROP_HOOKS
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for hook in hooks {
            hook(self.instance_id);
        }
    }
}

impl Default for EtsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl EtsRegistry {
    pub fn new() -> Self {
        Self {
            instance_id: NEXT_ETS_REGISTRY_ID.fetch_add(1, AtomicOrdering::Relaxed),
            inner: RwLock::new(EtsRegistryInner {
                tables: Vec::new_in(OriginAlloc::new()),
                named: HashMap::new(),
            }),
            nodes: dreamvm_core_word::NodeIdentityTable::new(),
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn instance_id(&self) -> u64 {
        self.instance_id
    }

    /// The live tables of this VM (`erlang:system_info(ets_count)`): those of
    /// the registry that re-hosts this one, else this registry's own.
    #[must_use]
    pub fn table_count(&self) -> usize {
        if let Some(count) = ETS_TABLE_COUNT_HOOK
            .get()
            .and_then(|hook| hook(self.instance_id))
        {
            return count;
        }
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tables
            .iter()
            .filter(|t| t.is_some())
            .count()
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
            EtsTableType::Set,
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
        table_type: EtsTableType,
        keypos_1based: usize,
        owner_pid: RawWord,
        protection_atom: u32,
        atoms: Option<Arc<dreamvm_core_word::AtomTable>>,
    ) -> Result<Option<u32>, HeapErr> {
        if keypos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        let table = Arc::new(match atoms {
            Some(arc) => EtsTable::with_atoms(table_type, keypos_1based, arc)?,
            None => EtsTable::new(table_type, keypos_1based)?,
        });
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let idx = Self::resolve_idx(&guard, heap, tab)?;
        guard.tables.get(idx)?.clone()
    }

    pub fn all_table_identifiers(&self) -> Vec<(u32, bool, u32)> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .tables
            .iter()
            .filter_map(|opt| {
                let e = opt.as_ref()?;
                Some((e.id, e.named_table, e.name_atom))
            })
            .collect()
    }

    pub fn lookup_table(&self, heap: &HeapMut<'_>, tab: RawWord) -> Option<Arc<EtsTable>> {
        self.lookup_entry(heap, tab).map(|e| e.table)
    }

    pub fn delete_table(&self, heap: &HeapMut<'_>, tab: RawWord) -> bool {
        // Hold the directory lock only for the metadata update. The removed entry may hold
        // the last strong `Arc<EtsTable>`, whose rows own cold-slot carriers that can retire
        // shared cold slots while they drop; that teardown runs outside this lock.
        let removed = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            removed
        };
        drop(removed);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::alloc_binary_raw;
    use crate::region::RegionOwner;

    #[test]
    fn ets_table_zero_copy_lookup_element_on_immediate_and_sub_dag() {
        let ets = EtsTable::new(EtsTableType::Set, 1).unwrap();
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

        let (imm_val, _) = reader
            .with_heap_mut(|heap| {
                ets.lookup_element_in_heap(heap, RawWord::atom(42), 2)
                    .unwrap()
            })
            .unwrap();
        assert_eq!(imm_val, RawWord::small(9999));
        assert_eq!(reader.young_used(), 0);

        let (sub_pair, _) = reader
            .with_heap_mut(|heap| {
                ets.lookup_element_in_heap(heap, RawWord::atom(42), 3)
                    .unwrap()
            })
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

    #[test]
    fn delete_table_drops_rows_outside_the_registry_lock() {
        use core::sync::atomic::AtomicBool;

        use crate::cold_resources::{SharedColdResourceTable, alloc_cold_handle_in_heap};

        /// A row-owned immediate-drop resource that records whether the registry's
        /// directory lock is free at the moment its table tears it down.
        struct Probe {
            registry: Arc<EtsRegistry>,
            lock_free: Arc<AtomicBool>,
        }

        impl Drop for Probe {
            fn drop(&mut self) {
                self.lock_free.store(
                    self.registry.inner.try_read().is_ok(),
                    AtomicOrdering::Relaxed,
                );
            }
        }

        let registry = Arc::new(EtsRegistry::new());
        let lock_free = Arc::new(AtomicBool::new(false));
        let name_atom = 7_u32;
        registry.create_table(name_atom, true, 1).unwrap();

        let resources = SharedColdResourceTable::new();
        {
            let cold = resources.alloc_resource_immediate_drop(Probe {
                registry: Arc::clone(&registry),
                lock_free: Arc::clone(&lock_free),
            });
            RegionOwner::with_capacity(64, 0)
                .with_heap_mut(|heap| {
                    let table = registry
                        .lookup_table(heap, RawWord::atom(name_atom))
                        .unwrap();
                    let value = alloc_cold_handle_in_heap(heap, &cold);
                    let row = heap.alloc_tuple2(RawWord::atom(name_atom), value);
                    table.insert_in_heap(heap, row).unwrap();
                })
                .unwrap();
            // `cold` drops here, leaving the stored row's carrier as the only custody
            // claim, so tearing the table down retires the resource.
        }

        // `delete_table` keeps the directory lock only for the metadata update; the
        // removed entry's rows and their cold-resource custody drop after it releases.
        RegionOwner::with_capacity(64, 0)
            .with_heap_mut(|heap| {
                assert!(registry.delete_table(heap, RawWord::atom(name_atom)));
            })
            .unwrap();
        assert!(lock_free.load(AtomicOrdering::Relaxed));
    }

    #[test]
    fn ets_registry_directory_operations_recover_lock_poison() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let registry = EtsRegistry::new();
        let guard = registry.inner.write().unwrap();
        let _ = catch_unwind(AssertUnwindSafe(move || {
            let _poison = guard;
            panic!("poison the directory lock");
        }));

        // All four directory paths recover instead of panicking on the poison.
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_heap_mut(|heap| {
                assert!(registry.create_table(7, true, 1).unwrap().is_none());
                assert!(registry.lookup_table(heap, RawWord::atom(7)).is_some());
                assert_eq!(registry.all_table_identifiers().len(), 1);
                assert!(registry.delete_table(heap, RawWord::atom(7)));
                assert!(!registry.delete_table(heap, RawWord::atom(7)));
            })
            .unwrap();
    }
}
