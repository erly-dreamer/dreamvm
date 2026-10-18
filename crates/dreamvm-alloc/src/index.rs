use crate::account::Account;
use allocator_api2::alloc::System;
use hashbrown::{HashTable, hash_table};
use std::sync::{Mutex, MutexGuard};

// Splitting the index across shards lets threads freeing unrelated blocks
// take different locks.
const SHARDS: usize = 16;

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

// The table allocates from `System` directly. Allocating through the global
// allocator would re-enter `Allocator` while it holds a shard lock.
type Entries = HashTable<(usize, Entry), System>;

pub(crate) struct Entry {
    pub(crate) account: Account,
    pub(crate) bytes: usize,
}

// Each shard gets its own cache lines, so threads locking neighbouring shards
// do not contend on the same line. 128 bytes covers CPUs that fetch adjacent
// line pairs.
#[repr(align(128))]
struct Shard(Mutex<Entries>);

/// Which account each tracked block is charged to, keyed by block address.
pub(crate) struct Index {
    shards: [Shard; SHARDS],
}

impl Index {
    pub(crate) const fn new() -> Self {
        Self {
            shards: [const { Shard(Mutex::new(HashTable::new_in(System))) }; SHARDS],
        }
    }

    fn shard(&self, hash: u64) -> MutexGuard<'_, Entries> {
        let index = shard_of(hash);
        // A panic while holding a shard lock would mean unwinding out of the
        // allocator, so a poisoned lock cannot happen in a working process.
        match self.shards[index].0.lock() {
            Ok(guard) => guard,
            Err(_) => std::process::abort(),
        }
    }

    /// Charges `bytes` to `account` and records the block. Fails only if the
    /// shard cannot grow, and then hands the account back uncharged. The
    /// caller drops it outside the lock, because dropping the last handle
    /// frees memory.
    pub(crate) fn admit(
        &self,
        address: usize,
        account: Account,
        bytes: usize,
    ) -> Result<(), Account> {
        // Charging first keeps the atomic update out of the lock. The block
        // is not yet visible to any other thread, so nothing can free it in
        // between.
        account.charge(bytes);
        let hash = hash_address(address);
        let mut entries = self.shard(hash);
        #[cfg(test)]
        let refused = FAIL_RESERVATION.with(|armed| armed.replace(false));
        #[cfg(not(test))]
        let refused = false;
        if refused || entries.try_reserve(1, entry_hash).is_err() {
            drop(entries);
            account.release(bytes);
            return Err(account);
        }
        // An address can only be live once. A duplicate means a block was
        // freed without its entry being removed.
        insert_unique(&mut entries, hash, address, Entry { account, bytes });
        Ok(())
    }

    /// Resizes a tracked block through `resize` while its shard is locked,
    /// and moves its entry and charge to the result. Returns `None`, without
    /// calling `resize`, for an untracked block.
    ///
    /// The lock stays held across the backend call so that, if the block
    /// moves, its old address cannot be handed out and admitted by another
    /// thread before its entry is gone. A refused resize changes nothing.
    pub(crate) fn resize(
        &self,
        address: usize,
        new_bytes: usize,
        resize: impl FnOnce() -> *mut u8,
    ) -> Option<*mut u8> {
        let hash = hash_address(address);
        let mut entries = self.shard(hash);
        let (_, entry) = entries.find_mut(hash, |(key, _)| *key == address)?;
        let resized = resize();
        if resized.is_null() {
            return Some(resized);
        }
        if new_bytes > entry.bytes {
            entry.account.charge(new_bytes - entry.bytes);
        } else {
            entry.account.release(entry.bytes - new_bytes);
        }
        entry.bytes = new_bytes;
        if resized.addr() != address {
            let Ok(occupied) = entries.find_entry(hash, |(key, _)| *key == address) else {
                std::process::abort();
            };
            let ((_, entry), _) = occupied.remove();
            drop(entries);
            self.record_moved(resized.addr(), entry);
        }
        Some(resized)
    }

    // The block has already moved, so it can be neither refused nor left
    // uncounted. If the shard cannot grow, the allocator is out of memory for
    // its own metadata: abort, as an out-of-memory allocation would.
    fn record_moved(&self, address: usize, entry: Entry) {
        let hash = hash_address(address);
        let mut entries = self.shard(hash);
        if entries.try_reserve(1, entry_hash).is_err() {
            std::process::abort();
        }
        insert_unique(&mut entries, hash, address, entry);
    }

    #[cfg(test)]
    pub(crate) fn tracks(&self, address: usize) -> bool {
        let hash = hash_address(address);
        self.shard(hash)
            .find(hash, |(key, _)| *key == address)
            .is_some()
    }

    pub(crate) fn observes(&self, address: usize, account: &Account, bytes: usize) -> bool {
        let hash = hash_address(address);
        self.shard(hash)
            .find(hash, |(key, _)| *key == address)
            .is_some_and(|(_, entry)| entry.bytes == bytes && entry.account.is(account))
    }

    pub(crate) fn remove(&self, address: usize) -> Option<Entry> {
        let hash = hash_address(address);
        let mut entries = self.shard(hash);
        let occupied = entries.find_entry(hash, |(key, _)| *key == address).ok()?;
        let ((_, entry), _) = occupied.remove();
        Some(entry)
    }
}

fn entry_hash((address, _): &(usize, Entry)) -> u64 {
    hash_address(*address)
}

// The caller has reserved room, so this cannot allocate.
fn insert_unique(entries: &mut Entries, hash: u64, address: usize, entry: Entry) {
    match entries.entry(hash, |(key, _)| *key == address, entry_hash) {
        hash_table::Entry::Vacant(vacant) => {
            vacant.insert((address, entry));
        }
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
