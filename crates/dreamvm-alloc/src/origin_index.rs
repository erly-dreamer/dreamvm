use crate::origin::{self, Origin};
use allocator_api2::alloc::System;
use hashbrown::HashMap;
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

type AccountMap<T> = HashMap<usize, T, BuildHasherDefault<AddressHasher>, System>;
struct Entry {
    origin_key: usize,
    bytes: usize,
}
struct Group {
    origin: Origin,
    count: usize,
}
struct Shard {
    entries: AccountMap<Entry>,
    groups: AccountMap<Group>,
}
impl Shard {
    const fn new() -> Self {
        Self {
            entries: HashMap::with_hasher_in(BuildHasherDefault::new(), System),
            groups: HashMap::with_hasher_in(BuildHasherDefault::new(), System),
        }
    }
}
pub(crate) struct Index {
    shards: [Mutex<Shard>; SHARDS],
}

impl Index {
    pub(crate) const fn new() -> Self {
        Self {
            shards: [const { Mutex::new(Shard::new()) }; SHARDS],
        }
    }

    fn shard(&self, address: usize) -> MutexGuard<'_, Shard> {
        let index = (mix_address(address) as usize) % SHARDS;
        match self.shards[index].lock() {
            Ok(guard) => guard,
            Err(_) => std::process::abort(),
        }
    }

    // Both maps allocate observer metadata directly through System. Admit all
    // metadata and count growth before charging or publishing an entry.
    pub(crate) fn admit(&self, address: usize, origin: &Origin, bytes: usize) -> Result<(), ()> {
        let mut shard = self.shard(address);
        if shard.entries.contains_key(&address) {
            std::process::abort();
        }
        #[cfg(test)]
        if refuse_reservation() {
            return Err(());
        }
        shard.entries.try_reserve(1).map_err(|_| ())?;
        let key = origin.key();
        let count = match shard.groups.get(&key) {
            Some(group) => group.count.checked_add(1).ok_or(())?,
            None => {
                #[cfg(test)]
                if refuse_reservation() {
                    return Err(());
                }
                shard.groups.try_reserve(1).map_err(|_| ())?;
                1
            }
        };
        if !origin::allocated(Some(origin), bytes) {
            return Err(());
        }
        match shard.groups.get_mut(&key) {
            Some(group) => group.count = count,
            None => {
                if shard
                    .groups
                    .insert(
                        key,
                        Group {
                            origin: origin.clone(),
                            count,
                        },
                    )
                    .is_some()
                {
                    std::process::abort();
                }
            }
        }
        if shard
            .entries
            .insert(
                address,
                Entry {
                    origin_key: key,
                    bytes,
                },
            )
            .is_some()
        {
            std::process::abort();
        }
        Ok(())
    }

    pub(crate) fn origin(&self, address: usize) -> Option<Origin> {
        let shard = self.shard(address);
        let entry = shard.entries.get(&address)?;
        Some(
            shard
                .groups
                .get(&entry.origin_key)
                .unwrap_or_else(|| std::process::abort())
                .origin
                .clone(),
        )
    }

    // The sealed counter cannot allocate or invoke a runtime callback. The last
    // retained account moves out before releasing its Arc outside this loan.
    pub(crate) fn remove(&self, address: usize) -> Option<Origin> {
        let mut shard = self.shard(address);
        let entry = shard.entries.remove(&address)?;
        let group = shard
            .groups
            .get_mut(&entry.origin_key)
            .unwrap_or_else(|| std::process::abort());
        origin::released(Some(&group.origin), entry.bytes);
        group.count = group
            .count
            .checked_sub(1)
            .unwrap_or_else(|| std::process::abort());
        let retired = if group.count == 0 {
            Some(
                shard
                    .groups
                    .remove(&entry.origin_key)
                    .unwrap_or_else(|| std::process::abort())
                    .origin,
            )
        } else {
            None
        };
        drop(shard);
        retired
    }
}

#[cfg(test)]
thread_local! { static FAIL_RESERVATION: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) }; }
#[cfg(test)]
fn refuse_reservation() -> bool {
    FAIL_RESERVATION.with(|armed| match armed.get() {
        Some(0) => {
            armed.set(None);
            true
        }
        Some(left) => {
            armed.set(Some(left - 1));
            false
        }
        None => false,
    })
}
#[cfg(test)]
pub(crate) fn refuse_next_reservation() {
    FAIL_RESERVATION.with(|armed| armed.set(Some(0)));
}
#[cfg(test)]
pub(crate) fn refuse_next_group_reservation() {
    FAIL_RESERVATION.with(|armed| armed.set(Some(1)));
}
