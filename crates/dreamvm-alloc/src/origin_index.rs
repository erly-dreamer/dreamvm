use crate::origin::{self, Origin};
use allocator_api2::alloc::System;
use hashbrown::{HashMap, hash_map::RawEntryMut};
use std::{
    hash::{BuildHasherDefault, Hasher},
    sync::{Mutex, MutexGuard},
};

// Fixed qualification topology, with no runtime policy selector. These shards
// avoid a process-wide linear search; their overhead remains unqualified.
const SHARDS: usize = 16;
// Keys are trusted allocator addresses, not attacker-selected message bytes.
// Mix their aligned low bits into the full hash without cryptographic work.
// HashMap still compares the complete usize key after any hash collision.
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
        // The index uses usize::hash, which calls write_usize. Keep the trait
        // method defined for other byte input without dropping any bytes.
        for &byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(byte);
            self.0 = (self.0 ^ (self.0 >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        }
    }
}

type Entries = HashMap<usize, Entry, BuildHasherDefault<AddressHasher>, System>;
pub(crate) struct Entry {
    pub(crate) origin: Origin,
    pub(crate) bytes: usize,
}
pub(crate) struct Index {
    shards: [Mutex<Entries>; SHARDS],
}

impl Index {
    pub(crate) const fn new() -> Self {
        Self {
            shards: [const { Mutex::new(HashMap::with_hasher_in(BuildHasherDefault::new(), System)) };
                SHARDS],
        }
    }

    fn shard(&self, hash: u64) -> MutexGuard<'_, Entries> {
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
        if entries.try_reserve(1).is_err() {
            return Err(origin);
        }
        if !origin::allocated(Some(&origin), bytes) {
            return Err(origin);
        }
        match entries
            .raw_entry_mut()
            .from_hash(hash, |key| *key == address)
        {
            RawEntryMut::Vacant(entry) => {
                entry.insert_hashed_nocheck(hash, address, Entry { origin, bytes });
            }
            RawEntryMut::Occupied(_) => std::process::abort(),
        }
        Ok(())
    }

    pub(crate) fn origin(&self, address: usize) -> Option<Origin> {
        let hash = mix_address(address);
        self.shard(hash)
            .raw_entry()
            .from_hash(hash, |key| *key == address)
            .map(|(_, entry)| entry.origin.clone())
    }

    pub(crate) fn remove(&self, address: usize) -> Option<Entry> {
        let hash = mix_address(address);
        let mut entries = self.shard(hash);
        match entries
            .raw_entry_mut()
            .from_hash(hash, |key| *key == address)
        {
            RawEntryMut::Occupied(entry) => Some(entry.remove_entry().1),
            RawEntryMut::Vacant(_) => None,
        }
    }
}

#[cfg(test)]
thread_local! { static FAIL_RESERVATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(test)]
pub(crate) fn refuse_next_reservation() {
    FAIL_RESERVATION.with(|armed| armed.set(true));
}
