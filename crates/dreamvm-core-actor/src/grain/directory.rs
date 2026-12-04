//! Lock-striped local `GrainDirectory` residence cache (`{GrainType, GrainId} -> Residence`).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use dreamvm_core_word::RawWord;

use super::store_mem::CachePadded;
use super::types::{GrainEpoch, GrainKey};

/// Number of cache-line-padded lock stripes in [`GrainDirectory`].
pub const DIRECTORY_SHARDS: usize = 64;

/// Cached cluster/local residence record for an active grain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrainResidence {
    pub pid: RawWord,
    pub node_slot: u32,
    pub creation: u32,
    pub epoch: GrainEpoch,
    pub schema: u32,
}

type DirectoryShard = CachePadded<Mutex<HashMap<GrainKey, GrainResidence>>>;

/// 64-way cache-line-padded local residence directory separating residence from ring authority.
#[derive(Debug)]
pub struct GrainDirectory {
    shards: Box<[DirectoryShard]>,
}

impl Default for GrainDirectory {
    fn default() -> Self {
        Self::new()
    }
}

impl GrainDirectory {
    /// Construct an empty lock-striped directory cache.
    #[must_use]
    pub fn new() -> Self {
        let shards: Vec<_> = (0..DIRECTORY_SHARDS)
            .map(|_| CachePadded(Mutex::new(HashMap::new())))
            .collect();
        Self {
            shards: shards.into_boxed_slice(),
        }
    }

    fn shard_for(&self, key: &GrainKey) -> &Mutex<HashMap<GrainKey, GrainResidence>> {
        &self.shards[key.shard_index(DIRECTORY_SHARDS)].0
    }

    /// Look up the cached residence of `key`.
    #[must_use]
    pub fn lookup(&self, key: &GrainKey) -> Option<GrainResidence> {
        let guard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.get(key).copied()
    }

    pub(super) fn locate_or_insert<T, E>(
        &self,
        key: &GrainKey,
        provision: impl FnOnce() -> Result<(GrainResidence, T), E>,
    ) -> Result<(GrainResidence, Option<T>), E> {
        let mut guard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(residence) = guard.get(key).copied() {
            return Ok((residence, None));
        }
        let (residence, loaded) = provision()?;
        guard.insert(key.clone(), residence);
        Ok((residence, Some(loaded)))
    }

    /// Insert `residence` if empty or strictly newer in [`GrainEpoch`].
    /// An equal or older epoch leaves the existing residence in place and returns it.
    pub fn insert_or_adopt(&self, key: GrainKey, residence: GrainResidence) -> GrainResidence {
        let mut guard = self
            .shard_for(&key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.get(&key).copied()
            && existing.epoch >= residence.epoch
        {
            return existing;
        }
        guard.insert(key, residence);
        residence
    }

    /// Remove `key` unconditionally from the local cache.
    pub fn invalidate(&self, key: &GrainKey) -> Option<GrainResidence> {
        let mut guard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.remove(key)
    }

    /// Remove `key` only if cached epoch is `<= max_epoch`.
    pub fn invalidate_if_epoch_at_most(&self, key: &GrainKey, max_epoch: GrainEpoch) -> bool {
        let mut guard = self
            .shard_for(key)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.get(key)
            && existing.epoch <= max_epoch
        {
            guard.remove(key);
            return true;
        }
        false
    }

    /// Remove the cached residences on `node_slot` (and optional `creation`) that
    /// are present when their stripe is walked. Stripes lock one at a time, so a
    /// residence inserted into a stripe after that stripe was visited survives
    /// this walk; single-key operations remain atomic per stripe.
    pub fn invalidate_node(&self, node_slot: u32, creation: Option<u32>) -> usize {
        let mut removed = 0usize;
        for shard in &self.shards {
            let mut guard = shard.0.lock().unwrap_or_else(PoisonError::into_inner);
            let before = guard.len();
            guard.retain(|_, res| {
                if res.node_slot != node_slot {
                    return true;
                }
                match creation {
                    Some(c) => res.creation != c,
                    None => false,
                }
            });
            removed += before.saturating_sub(guard.len());
        }
        removed
    }

    /// Total cached residence entries across all stripes. Each stripe is sampled
    /// under its own lock, so concurrent inserts can land in a stripe after an
    /// earlier one was read: a bulk walk is a per-stripe observation, not an
    /// atomic snapshot.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.0.lock().unwrap_or_else(PoisonError::into_inner).len())
            .sum()
    }

    /// Returns `true` when no residences are cached; reads every stripe.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
