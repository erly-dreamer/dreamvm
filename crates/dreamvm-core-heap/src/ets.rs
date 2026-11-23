//! Thin compatibility facade (`ShardedEtsSet`, `EtsShard`) and `EtsRegistry` over
//! [`crate::ets_full`]'s canonical `SPACE_DETACHED` ETS engine.

use core::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_core_word::{HDR_SUBTAG_MASK, RawWord, TAG_BOXED};

use crate::ets_full::{EtsTable, EtsTableType};
use crate::origin_alloc::{Ets, OriginAlloc};
use crate::region::{HeapErr, HeapMut, RegionOwner};

pub use crate::ets_full::SetShard as EtsShard;

pub const ETS_TID_REF_FLAG: u64 = 1_u64 << 62;

/// Compatibility `set` wrapper delegating directly to [`crate::ets_full::EtsTable`].
pub struct ShardedEtsSet {
    pub keypos_1based: usize,
    table: EtsTable,
}

impl ShardedEtsSet {
    #[must_use]
    pub fn new(keypos_1based: usize) -> Self {
        let kp = keypos_1based.max(1);
        let table = EtsTable::new(EtsTableType::Set, kp).expect("non-zero keypos");
        Self {
            keypos_1based: kp,
            table,
        }
    }

    /// Inserts `tuple_root` from `owner` into the underlying `SPACE_DETACHED` `EtsTable`.
    pub fn insert(&self, owner: &mut RegionOwner, tuple_root: RawWord) -> Result<(), HeapErr> {
        self.table.insert(owner, tuple_root)
    }

    /// Inserts `tuple_root` directly from an active `HeapMut<'_>`.
    pub fn insert_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<(), HeapErr> {
        self.table.insert_in_heap(heap, tuple_root)
    }

    /// OTP `ets:lookup(Tab, Key)` — returns `[RowTuple]` or `[]` (`Nil`).
    pub fn lookup_raw(&self, heap: &mut HeapMut<'_>, key: RawWord) -> RawWord {
        self.table.lookup_in_heap(heap, key)
    }

    /// OTP `ets:lookup_element(Tab, Key, Pos)`.
    pub fn lookup_element_raw(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        pos_1based: usize,
    ) -> Result<RawWord, HeapErr> {
        self.table.lookup_element_in_heap(heap, key, pos_1based)
    }
}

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

/// VM-owned 4-mode ETS table registry (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`)
/// accounted under `OriginAlloc<Ets>`.
pub struct EtsRegistry {
    instance_id: u64,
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

    pub fn lookup_table(&self, heap: &HeapMut<'_>, tab: RawWord) -> Option<Arc<EtsTable>> {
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

        let (imm_val, _) = reader
            .with_heap_mut(|heap| ets.lookup_element_raw(heap, RawWord::atom(42), 2).unwrap())
            .unwrap();
        assert_eq!(imm_val, RawWord::small(9999));
        assert_eq!(reader.young_used(), 0);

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
