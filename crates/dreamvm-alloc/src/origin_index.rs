use crate::origin::{self, Origin};
use allocator_api2::alloc::System;
use std::sync::{Mutex, MutexGuard};

// Fixed qualification topology, with no runtime policy selector. These shards
// avoid a process-wide linear search; their overhead remains unqualified.
const SHARDS: usize = 16;
// Keys are trusted allocator addresses, not attacker-selected message bytes.
// Mix their aligned low bits into the full hash without cryptographic work.
// The table compares the complete usize key after any hash collision.
fn mix_address(address: usize) -> u64 {
    let mut value = address as u64;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

type Buckets = allocator_api2::vec::Vec<Option<Bucket>, System>;
struct Bucket {
    address: usize,
    entry: Entry,
}
pub(crate) struct Entry {
    pub(crate) origin: Origin,
    pub(crate) bytes: usize,
}
struct Table {
    buckets: Buckets,
    len: usize,
}
impl Table {
    const fn new() -> Self {
        Self {
            buckets: Buckets::new_in(System),
            len: 0,
        }
    }

    fn home(hash: u64, capacity: usize) -> usize {
        ((hash >> 4) as usize) & (capacity - 1)
    }

    fn find(&self, address: usize, hash: u64) -> Option<usize> {
        let capacity = self.buckets.len();
        if capacity == 0 {
            return None;
        }
        let mut slot = Self::home(hash, capacity);
        for _ in 0..capacity {
            match &self.buckets[slot] {
                None => return None,
                Some(bucket) if bucket.address == address => return Some(slot),
                Some(_) => slot = (slot + 1) & (capacity - 1),
            }
        }
        std::process::abort()
    }

    fn vacant(&self, address: usize, hash: u64) -> usize {
        let capacity = self.buckets.len();
        let mut slot = Self::home(hash, capacity);
        for _ in 0..capacity {
            match &self.buckets[slot] {
                None => return slot,
                Some(bucket) if bucket.address == address => std::process::abort(),
                Some(_) => slot = (slot + 1) & (capacity - 1),
            }
        }
        std::process::abort()
    }

    fn reserve_one(&mut self) -> Result<(), ()> {
        let needed = self.len.checked_add(1).ok_or(())?;
        if needed <= self.buckets.len() / 2 {
            return Ok(());
        }
        let capacity = self.buckets.len().max(4).checked_mul(2).ok_or(())?;
        let mut replacement = Self::new();
        replacement
            .buckets
            .try_reserve_exact(capacity)
            .map_err(|_| ())?;
        replacement.buckets.resize_with(capacity, || None);
        // Allocation and initialization finish before any original owner moves.
        for old in &mut self.buckets {
            if let Some(bucket) = old.take() {
                let slot = replacement.vacant(bucket.address, mix_address(bucket.address));
                replacement.buckets[slot] = Some(bucket);
                replacement.len += 1;
            }
        }
        *self = replacement;
        Ok(())
    }

    fn remove(&mut self, address: usize, hash: u64) -> Option<Entry> {
        let mut hole = self.find(address, hash)?;
        let removed = self.buckets[hole]
            .take()
            .unwrap_or_else(|| std::process::abort());
        self.len = self
            .len
            .checked_sub(1)
            .unwrap_or_else(|| std::process::abort());
        let capacity = self.buckets.len();
        let mask = capacity - 1;
        let mut cursor = (hole + 1) & mask;
        for _ in 0..capacity {
            let Some(bucket) = &self.buckets[cursor] else {
                return Some(removed.entry);
            };
            let home = Self::home(mix_address(bucket.address), capacity);
            if (hole.wrapping_sub(home) & mask) < (cursor.wrapping_sub(home) & mask) {
                self.buckets[hole] = self.buckets[cursor].take();
                hole = cursor;
            }
            cursor = (cursor + 1) & mask;
        }
        std::process::abort()
    }
}
pub(crate) struct Index {
    shards: [Mutex<Table>; SHARDS],
}

impl Index {
    pub(crate) const fn new() -> Self {
        Self {
            shards: [const { Mutex::new(Table::new()) }; SHARDS],
        }
    }

    fn shard(&self, hash: u64) -> MutexGuard<'_, Table> {
        let index = (hash as usize) % SHARDS;
        match self.shards[index].lock() {
            Ok(guard) => guard,
            Err(_) => std::process::abort(),
        }
    }

    // System is the map's explicit allocator, so reservation cannot recurse
    // through the global observer. The Origin is returned on every refusal,
    // then retired by the caller after this original guard has dropped.
    pub(crate) fn admit(&self, address: usize, origin: Origin, bytes: usize) -> Result<(), Origin> {
        let hash = mix_address(address);
        let mut entries = self.shard(hash);
        #[cfg(test)]
        if FAIL_RESERVATION.with(|armed| armed.replace(false)) {
            return Err(origin);
        }
        if entries.reserve_one().is_err() {
            return Err(origin);
        }
        let slot = entries.vacant(address, hash);
        if !origin::allocated(Some(&origin), bytes) {
            return Err(origin);
        }
        entries.buckets[slot] = Some(Bucket {
            address,
            entry: Entry { origin, bytes },
        });
        entries.len += 1;
        Ok(())
    }

    pub(crate) fn origin(&self, address: usize) -> Option<Origin> {
        let hash = mix_address(address);
        let entries = self.shard(hash);
        let slot = entries.find(address, hash)?;
        Some(
            entries.buckets[slot]
                .as_ref()
                .unwrap_or_else(|| std::process::abort())
                .entry
                .origin
                .clone(),
        )
    }

    pub(crate) fn remove(&self, address: usize) -> Option<Entry> {
        let hash = mix_address(address);
        self.shard(hash).remove(address, hash)
    }
}

#[cfg(test)]
thread_local! { static FAIL_RESERVATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(test)]
pub(crate) fn refuse_next_reservation() {
    FAIL_RESERVATION.with(|armed| armed.set(true));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::origin::OriginAccount;

    #[test]
    fn colliding_wraparound_deletion_and_growth_preserve_original_entries() {
        let index = Index::new();
        let account = OriginAccount::new();
        let addresses: Vec<_> = (1..100_000)
            .filter(|&address| {
                let hash = mix_address(address);
                hash & 15 == 0 && Table::home(hash, 8) == 7
            })
            .take(6)
            .collect();
        assert_eq!(addresses.len(), 6);
        for &address in &addresses[..4] {
            index.admit(address, account.origin(), address).unwrap();
        }
        // The original cluster wraps from the last bucket through bucket zero.
        for &address in &[addresses[1], addresses[0]] {
            let removed = index.remove(address).unwrap();
            assert_eq!(removed.bytes, address);
            origin::released(Some(&removed.origin), removed.bytes);
        }
        for &address in &addresses[2..4] {
            assert!(index.origin(address).is_some());
        }
        for &address in &addresses[4..] {
            index.admit(address, account.origin(), address).unwrap();
        }
        // Force growth of the live cluster without cloning or losing an entry.
        let extra = (100_000..)
            .find(|&address| mix_address(address) & 15 == 0)
            .unwrap();
        let before_refusal = account.snapshot();
        refuse_next_reservation();
        assert!(index.admit(extra, account.origin(), extra).is_err());
        assert_eq!(account.snapshot(), before_refusal);
        assert!(index.origin(extra).is_none());
        index.admit(extra, account.origin(), extra).unwrap();
        for address in addresses[2..].iter().copied().chain([extra]) {
            let removed = index.remove(address).unwrap();
            assert_eq!(removed.bytes, address);
            origin::released(Some(&removed.origin), removed.bytes);
            assert!(index.origin(address).is_none());
        }
        assert_eq!(account.snapshot().live_bytes, 0);
    }
}
