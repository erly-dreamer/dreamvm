//! Lock-striped local `GrainDirectory` residence cache (`{GrainType, GrainId} -> Residence`).

use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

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

#[derive(Debug, Default)]
struct StripeState {
    residences: HashMap<GrainKey, GrainResidence>,
    /// Keys an activation is provisioning with the stripe unlocked.
    provisioning: HashSet<GrainKey>,
}

#[derive(Debug, Default)]
struct DirectoryStripe {
    state: Mutex<StripeState>,
    provisioned: Condvar,
}

impl DirectoryStripe {
    fn lock(&self) -> MutexGuard<'_, StripeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reserves one key for the activation provisioning it, until dropped.
#[derive(Debug)]
pub(super) struct ProvisioningGuard<'a> {
    stripe: &'a DirectoryStripe,
    key: &'a GrainKey,
}

impl Drop for ProvisioningGuard<'_> {
    fn drop(&mut self) {
        self.stripe.lock().provisioning.remove(self.key);
        self.stripe.provisioned.notify_all();
    }
}

/// 64-way cache-line-padded local residence directory separating residence from ring authority.
#[derive(Debug)]
pub struct GrainDirectory {
    shards: Box<[CachePadded<DirectoryStripe>]>,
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
            .map(|_| CachePadded(DirectoryStripe::default()))
            .collect();
        Self {
            shards: shards.into_boxed_slice(),
        }
    }

    fn stripe_for(&self, key: &GrainKey) -> &DirectoryStripe {
        &self.shards[key.shard_index(DIRECTORY_SHARDS)].0
    }

    /// Look up the cached residence of `key`.
    #[must_use]
    pub fn lookup(&self, key: &GrainKey) -> Option<GrainResidence> {
        self.stripe_for(key).lock().residences.get(key).copied()
    }

    /// Look up `key`, or reserve it for the caller to provision with the stripe unlocked.
    /// Waits while another activation holds the reservation, so one residence wins.
    pub(super) fn lookup_or_reserve<'a>(
        &'a self,
        key: &'a GrainKey,
    ) -> Result<GrainResidence, ProvisioningGuard<'a>> {
        let stripe = self.stripe_for(key);
        let mut state = stripe.lock();
        loop {
            if let Some(residence) = state.residences.get(key).copied() {
                return Ok(residence);
            }
            if !state.provisioning.contains(key) {
                state.provisioning.insert(key.clone());
                return Err(ProvisioningGuard { stripe, key });
            }
            state = stripe
                .provisioned
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Insert `residence` if empty or strictly newer in [`GrainEpoch`].
    /// An equal or older epoch leaves the existing residence in place and returns it.
    pub fn insert_or_adopt(&self, key: GrainKey, residence: GrainResidence) -> GrainResidence {
        let residences = &mut self.stripe_for(&key).lock().residences;
        if let Some(existing) = residences.get(&key).copied()
            && existing.epoch >= residence.epoch
        {
            return existing;
        }
        residences.insert(key, residence);
        residence
    }

    /// Record `residence` if empty or strictly newer in [`GrainEpoch`], together with the
    /// activation that `publish` makes reachable. `publish` runs with `key`'s stripe locked,
    /// so no other residence of `key` lands between the two; it must not use this directory.
    ///
    /// Returns `false` and leaves the directory as it was when a residence at least as new
    /// is known, without running `publish`, or when `publish` returns `false`.
    pub fn publish_residence(
        &self,
        key: &GrainKey,
        residence: GrainResidence,
        publish: impl FnOnce() -> bool,
    ) -> bool {
        let residences = &mut self.stripe_for(key).lock().residences;
        let superseded = residences
            .get(key)
            .is_some_and(|known| known.epoch >= residence.epoch);
        if superseded || !publish() {
            return false;
        }
        residences.insert(key.clone(), residence);
        true
    }

    /// Remove `key` unconditionally from the local cache.
    pub fn invalidate(&self, key: &GrainKey) -> Option<GrainResidence> {
        self.stripe_for(key).lock().residences.remove(key)
    }

    /// Remove `key` only if cached epoch is `<= max_epoch`.
    pub fn invalidate_if_epoch_at_most(&self, key: &GrainKey, max_epoch: GrainEpoch) -> bool {
        let residences = &mut self.stripe_for(key).lock().residences;
        if let Some(existing) = residences.get(key)
            && existing.epoch <= max_epoch
        {
            residences.remove(key);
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
            let residences = &mut shard.0.lock().residences;
            let before = residences.len();
            residences.retain(|_, res| {
                if res.node_slot != node_slot {
                    return true;
                }
                match creation {
                    Some(c) => res.creation != c,
                    None => false,
                }
            });
            removed += before.saturating_sub(residences.len());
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
            .map(|s| s.0.lock().residences.len())
            .sum()
    }

    /// Returns `true` when no residences are cached; reads every stripe.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
