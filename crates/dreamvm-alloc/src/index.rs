use crate::account::Account;
use allocator_api2::alloc::System;
use hashbrown::HashMap;
use std::{
    hash::{BuildHasherDefault, Hasher},
    sync::{Mutex, MutexGuard},
};

// Splitting the index across shards lets threads freeing unrelated blocks
// take different locks.
const SHARDS: usize = 16;

// Keys are addresses returned by the allocator, not attacker-chosen input, so
// a fast non-cryptographic mix is enough. It spreads the always-zero low bits
// of aligned addresses across the hash. The map compares full keys, so a
// collision costs a probe, never a wrong entry.
fn mix_address(address: usize) -> u64 {
    let mut value = address as u64;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[derive(Default)]
struct AddressHasher(u64);

impl Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write_usize(&mut self, address: usize) {
        self.0 = mix_address(address);
    }

    fn write(&mut self, bytes: &[u8]) {
        // The index hashes `usize` keys, which call `write_usize`. This path
        // exists only because `Hasher` requires it.
        for &byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(byte);
            self.0 = (self.0 ^ (self.0 >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        }
    }
}

// The map allocates from `System` directly. Allocating through the global
// allocator would re-enter `Allocator` while it holds a shard lock.
type Entries = HashMap<usize, Entry, BuildHasherDefault<AddressHasher>, System>;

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
            shards: [const {
                Shard(Mutex::new(HashMap::with_hasher_in(
                    BuildHasherDefault::new(),
                    System,
                )))
            }; SHARDS],
        }
    }

    fn shard(&self, address: usize) -> MutexGuard<'_, Entries> {
        let index = (mix_address(address) as usize) % SHARDS;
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
        let mut entries = self.shard(address);
        #[cfg(test)]
        let refused = FAIL_RESERVATION.with(|armed| armed.replace(false));
        #[cfg(not(test))]
        let refused = false;
        if refused || entries.try_reserve(1).is_err() {
            drop(entries);
            account.release(bytes);
            return Err(account);
        }
        // An address can only be live once. A duplicate means a block was
        // freed without its entry being removed.
        if entries.insert(address, Entry { account, bytes }).is_some() {
            std::process::abort();
        }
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
        let mut entries = self.shard(address);
        let entry = entries.get_mut(&address)?;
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
            let Some(entry) = entries.remove(&address) else {
                std::process::abort();
            };
            drop(entries);
            self.record_moved(resized.addr(), entry);
        }
        Some(resized)
    }

    // The block has already moved, so it can be neither refused nor left
    // uncounted. If the shard cannot grow, the allocator is out of memory for
    // its own metadata: abort, as an out-of-memory allocation would.
    fn record_moved(&self, address: usize, entry: Entry) {
        let mut entries = self.shard(address);
        if entries.try_reserve(1).is_err() || entries.insert(address, entry).is_some() {
            std::process::abort();
        }
    }

    #[cfg(test)]
    pub(crate) fn tracks(&self, address: usize) -> bool {
        self.shard(address).contains_key(&address)
    }

    pub(crate) fn observes(&self, address: usize, account: &Account, bytes: usize) -> bool {
        self.shard(address)
            .get(&address)
            .is_some_and(|entry| entry.bytes == bytes && entry.account.is(account))
    }

    pub(crate) fn remove(&self, address: usize) -> Option<Entry> {
        self.shard(address).remove(&address)
    }
}

#[cfg(test)]
thread_local! { static FAIL_RESERVATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Makes the next `admit` on this thread fail as if the shard could not grow.
#[cfg(test)]
pub(crate) fn refuse_next_reservation() {
    FAIL_RESERVATION.with(|armed| armed.set(true));
}
