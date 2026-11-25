//! The slim address index: exact origin attribution for any backend.
//!
//! The provider records a tracked global allocation here when it cannot use
//! placement. This covers other backends and jemalloc threads or origins
//! without placement. One address hash picks the shard and the table slot.
//! Frees use the filter to skip the shard lock when a bucket is empty.

#![forbid(unsafe_code)]

use allocator_api2::alloc::System;
use hashbrown::{HashTable, hash_table};
use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicU16, Ordering},
};

// Splitting the index across shards lets threads freeing unrelated blocks
// take different locks.
const SHARDS: usize = 256;

// Keys are addresses returned by the allocator, not attacker-chosen input, so
// a fast non-cryptographic mix is enough. A folded 128-bit multiply spreads
// the always-zero low bits of aligned addresses across the hash. The table
// compares full addresses, so a collision costs a probe, never a wrong entry.
fn hash_address(address: usize) -> u64 {
    let product = (address as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835);
    (product as u64) ^ ((product >> 64) as u64)
}

// A block's shard comes from bits the table itself does not use: it takes the
// low bits to pick a slot and the top seven to filter probes.
fn shard_of(hash: u64) -> usize {
    ((hash >> 32) as usize) % SHARDS
}

// A counting filter in front of the shards. A free of a block that was never
// tracked, which is nearly every free, finds a zero counter and returns without
// taking a lock. A counter is nonzero while any tracked block hashes to it, so
// a collision only costs a lock. A saturated bucket stays nonzero and defers
// to the index permanently, since its exact occupancy is no longer known.
const FILTER: usize = 1 << 18;

fn filter_index(hash: u64) -> usize {
    ((hash >> 8) as usize) & (FILTER - 1)
}

type Entry = (usize, u16);

// The table allocates from `System` directly. Allocating through the global
// allocator would re-enter `Allocator` while it holds a shard lock.
type Entries = HashTable<Entry, System>;

// Each shard gets its own cache lines, so threads locking neighbouring shards
// do not contend on the same line. 128 bytes covers CPUs that fetch adjacent
// line pairs.
#[repr(align(128))]
struct Shard(Mutex<Entries>);

/// The origin slot of each tracked block, keyed by block address.
pub(crate) struct SlimIndex {
    shards: [Shard; SHARDS],
    filter: [AtomicU16; FILTER],
}

impl SlimIndex {
    pub(crate) const fn new() -> Self {
        Self {
            shards: [const { Shard(Mutex::new(HashTable::new_in(System))) }; SHARDS],
            filter: [const { AtomicU16::new(0) }; FILTER],
        }
    }

    fn shard(&self, hash: u64) -> MutexGuard<'_, Entries> {
        // A panic while holding a shard lock would mean unwinding out of the
        // allocator, so a poisoned lock cannot happen in a working process.
        match self.shards[shard_of(hash)].0.lock() {
            Ok(guard) => guard,
            Err(_) => std::process::abort(),
        }
    }

    fn may_track(&self, hash: u64) -> bool {
        self.filter[filter_index(hash)].load(Ordering::Relaxed) != 0
    }

    fn counted(&self, hash: u64) {
        let _ = self.filter[filter_index(hash)].try_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |count| count.checked_add(1),
        );
    }

    fn uncounted(&self, hash: u64) {
        let _ = self.filter[filter_index(hash)].try_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |count| (count != u16::MAX).then(|| count - 1),
        );
    }

    /// Records the block. Fails only if the shard cannot grow.
    pub(crate) fn admit(&self, address: usize, slot: u16) -> bool {
        let hash = hash_address(address);
        let mut entries = self.shard(hash);
        #[cfg(test)]
        let refused = FAIL_RESERVATION.with(|armed| armed.replace(false));
        #[cfg(not(test))]
        let refused = false;
        if refused || entries.try_reserve(1, entry_hash).is_err() {
            return false;
        }
        insert_unique(&mut entries, hash, address, slot);
        self.counted(hash);
        true
    }

    /// Resizes a tracked block through `resize` while its shard is locked,
    /// and moves its entry to the result. Returns `None`, without calling
    /// `resize`, for an untracked block; otherwise the tracked slot and the
    /// result.
    ///
    /// The lock stays held across the backend call so that, if the block
    /// moves, its old address cannot be handed out and admitted by another
    /// thread before its entry is gone. A refused resize changes nothing.
    pub(crate) fn resize(
        &self,
        address: usize,
        resize: impl FnOnce() -> *mut u8,
    ) -> Option<(u16, *mut u8)> {
        let hash = hash_address(address);
        if !self.may_track(hash) {
            return None;
        }
        let mut entries = self.shard(hash);
        let (_, slot) = *entries.find(hash, |(key, _)| *key == address)?;
        let resized = resize();
        if resized.is_null() || resized.addr() == address {
            return Some((slot, resized));
        }
        let Ok(occupied) = entries.find_entry(hash, |(key, _)| *key == address) else {
            std::process::abort();
        };
        occupied.remove();
        self.uncounted(hash);
        drop(entries);
        // The block has already moved, so it can be neither refused nor left
        // uncounted. If the shard cannot grow, the allocator is out of memory
        // for its own metadata: abort, as an out-of-memory allocation would.
        let new_hash = hash_address(resized.addr());
        let mut entries = self.shard(new_hash);
        if entries.try_reserve(1, entry_hash).is_err() {
            std::process::abort();
        }
        insert_unique(&mut entries, new_hash, resized.addr(), slot);
        self.counted(new_hash);
        Some((slot, resized))
    }

    #[cfg(test)]
    pub(crate) fn tracks(&self, address: usize) -> bool {
        self.slot_of(address).is_some()
    }

    pub(crate) fn slot_of(&self, address: usize) -> Option<u16> {
        let hash = hash_address(address);
        self.shard(hash)
            .find(hash, |(key, _)| *key == address)
            .map(|(_, slot)| *slot)
    }

    pub(crate) fn remove(&self, address: usize) -> Option<u16> {
        let hash = hash_address(address);
        if !self.may_track(hash) {
            return None;
        }
        let mut entries = self.shard(hash);
        let occupied = entries.find_entry(hash, |(key, _)| *key == address).ok()?;
        let ((_, slot), _) = occupied.remove();
        self.uncounted(hash);
        Some(slot)
    }
}

fn entry_hash((address, _): &Entry) -> u64 {
    hash_address(*address)
}

// The caller has reserved room, so this cannot allocate.
fn insert_unique(entries: &mut Entries, hash: u64, address: usize, slot: u16) {
    match entries.entry(hash, |(key, _)| *key == address, entry_hash) {
        hash_table::Entry::Vacant(vacant) => {
            vacant.insert((address, slot));
        }
        // An address can only be live once. A duplicate means a block was
        // freed without its entry being removed.
        hash_table::Entry::Occupied(_) => std::process::abort(),
    }
}

#[cfg(test)]
thread_local! { static FAIL_RESERVATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Makes the next `admit` on this thread fail as if the shard could not grow.
#[cfg(test)]
pub(crate) fn refuse_next_reservation() {
    FAIL_RESERVATION.with(|armed| armed.set(true));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crowded_filter_bucket_still_finds_a_tracked_address() {
        static INDEX: SlimIndex = SlimIndex::new();
        let address = 0x1000;
        let hash = hash_address(address);
        for _ in 0..u16::MAX {
            INDEX.counted(hash);
        }
        assert!(INDEX.admit(address, 1));
        assert!(INDEX.may_track(hash));
        for _ in 0..u16::MAX {
            INDEX.uncounted(hash);
        }
        assert_eq!(INDEX.remove(address), Some(1));
    }
}
