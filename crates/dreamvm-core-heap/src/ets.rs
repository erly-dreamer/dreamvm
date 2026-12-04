//! Per-VM ETS identity handle ([`EtsRegistry`]) and the [`EtsShard`] alias
//! over [`crate::ets_full`]'s `SPACE_DETACHED` ETS engine.
//!
//! The table directory and every `ets:*` BIF live in `dreamvm-ets`, which
//! re-hosts each [`EtsRegistry`] by its [`EtsRegistry::instance_id`].

use core::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::RwLock;

pub use crate::ets_full::SetShard as EtsShard;

pub const ETS_TID_REF_FLAG: u64 = 1_u64 << 62;

static NEXT_ETS_REGISTRY_ID: AtomicU64 = AtomicU64::new(1);
static ETS_REGISTRY_DROP_HOOKS: RwLock<Vec<fn(u64)>> = RwLock::new(Vec::new());
static ETS_TABLE_COUNT_HOOK: std::sync::OnceLock<fn(u64) -> Option<usize>> =
    std::sync::OnceLock::new();

/// Registers the callback [`EtsRegistry::table_count`] asks with
/// [`EtsRegistry::instance_id`]: the upper-tier registry re-hosting this one
/// answers its own count, and `None` means it holds no tables.
pub fn register_ets_table_count_hook(hook: fn(u64) -> Option<usize>) {
    let _ = ETS_TABLE_COUNT_HOOK.set(hook);
}

/// Registers a callback invoked with [`EtsRegistry::instance_id`] whenever an [`EtsRegistry`]
/// drops, allowing upper-tier re-hosted registries to release their state without upward deps.
pub fn register_ets_registry_drop_hook(hook: fn(u64)) {
    let mut guard = ETS_REGISTRY_DROP_HOOKS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !guard.iter().any(|&f| core::ptr::fn_addr_eq(f, hook)) {
        guard.push(hook);
    }
}

/// A VM's ETS identity: the key `dreamvm-ets` re-hosts the VM's tables under,
/// plus the VM's node identity table.
///
/// It holds no tables itself. Without `dreamvm-ets` linked, a VM has no ETS
/// and [`Self::table_count`] reads `0`.
pub struct EtsRegistry {
    instance_id: u64,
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
            nodes: dreamvm_core_word::NodeIdentityTable::new(),
        }
    }

    #[inline(always)]
    #[must_use]
    pub const fn instance_id(&self) -> u64 {
        self.instance_id
    }

    /// The live tables of this VM (`erlang:system_info(ets_count)`), as the
    /// registry that re-hosts this one counts them.
    #[must_use]
    pub fn table_count(&self) -> usize {
        ETS_TABLE_COUNT_HOOK
            .get()
            .and_then(|hook| hook(self.instance_id))
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use crate::binary::alloc_binary_raw;
    use crate::ets_full::{EtsTable, EtsTableType};
    use crate::region::RegionOwner;
    use dreamvm_core_word::RawWord;

    #[test]
    fn ets_lookup_element_zero_copy_immediate_and_three_word_boxed_copy() {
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
}
