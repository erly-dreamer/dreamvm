use crate::origin::{self, Origin};
use allocator_api2::alloc::System;
use hashbrown::HashMap;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{BuildHasherDefault, Hash, Hasher},
    sync::{Mutex, MutexGuard},
};

// Fixed qualification topology, with no runtime policy selector. These shards
// avoid a process-wide linear search; their overhead remains unqualified.
const SHARDS: usize = 16;
type Entries = HashMap<usize, Entry, BuildHasherDefault<DefaultHasher>, System>;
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

    fn shard(&self, address: usize) -> MutexGuard<'_, Entries> {
        let mut hasher = DefaultHasher::new();
        address.hash(&mut hasher);
        let index = (hasher.finish() as usize) % SHARDS;
        match self.shards[index].lock() {
            Ok(guard) => guard,
            Err(_) => std::process::abort(),
        }
    }

    // System is the map's explicit allocator, so reservation cannot recurse
    // through the global observer. The Origin is returned on every refusal,
    // then retired by the caller after this original guard has dropped.
    pub(crate) fn admit(&self, address: usize, origin: Origin, bytes: usize) -> Result<(), Origin> {
        let mut entries = self.shard(address);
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
        if entries.insert(address, Entry { origin, bytes }).is_some() {
            std::process::abort();
        }
        Ok(())
    }

    pub(crate) fn origin(&self, address: usize) -> Option<Origin> {
        self.shard(address)
            .get(&address)
            .map(|entry| entry.origin.clone())
    }

    pub(crate) fn remove(&self, address: usize) -> Option<Entry> {
        self.shard(address).remove(&address)
    }
}

#[cfg(test)]
thread_local! { static FAIL_RESERVATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(test)]
pub(crate) fn refuse_next_reservation() {
    FAIL_RESERVATION.with(|armed| armed.set(true));
}
