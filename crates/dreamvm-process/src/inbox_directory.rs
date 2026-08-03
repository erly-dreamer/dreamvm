//! Cross-scheduler process addressing.
//!
//! Each live process publishes its owning scheduler and cloneable
//! [`InboxProducer`] here. A sender on another scheduler can clone the producer
//! without borrowing the owner's `ProcessTable`, release the shard lock, and
//! stage the delivery directly into the process inbox.
//!
//! Entries are published synchronously at spawn and migration installation,
//! updated when ownership moves, and removed at process exit. The map is
//! sharded by pid. A single-scheduler VM does not install the directory, so it
//! never pays a lookup or shard-lock cost.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use dreamvm_term::{Pid, VmIdentityDomain};

use crate::inbox::InboxProducer;

/// Number of shards. A small power of two keeps the index (`pid.id() % SHARDS`)
/// a cheap mask and bounds lock contention. Mirrors `MigrationOverride`'s
/// `OVERRIDE_SHARDS`.
const DIRECTORY_SHARDS: usize = 16;

/// A directory entry: the process's `(home_scheduler_index, producer_handle)`.
/// The `home` is published synchronously with the producer (see [`InboxDirectory`]).
type DirectoryEntry = (usize, Arc<InboxProducer>);

/// The sharded local-pid identity -> `Arc<InboxProducer>` cross-scheduler map.
///
/// `Arc`-shared across every sibling `ProcessTable` via the scheduler
/// `Environment`. See the module docs for the lifecycle and the N=1 fast path.
pub struct InboxDirectory {
    domain: VmIdentityDomain,
    /// Per-shard `(id, serial) -> (home, producer)` maps. Empty until the first cross-
    /// scheduler-reachable process is published (never, at `+S 1`).
    ///
    /// The `home` is the 0-based owning-scheduler index of the process, published
    /// SYNCHRONOUSLY with the producer (at spawn and at migration-install), so it
    /// is authoritative the instant the process exists -- UNLIKE the pure-resolver
    /// `home_of` + the `MigrationOverride`, whose spawn-residency entry lags until
    /// the slot-tail `drain_spawn_intents`. Decoupled delivery posts a `Wake` to
    /// THIS home so the hint reaches the scheduler the process is actually resident
    /// on, closing the spawn-window race (a message to a just-spawned child whose
    /// pure home is a different scheduler would otherwise wake the wrong one and
    /// strand the parked child).
    // This directory contains local processes only, so the key deliberately
    // matches the VM's internal-pid identity: `(id, serial)`. A local pid that
    // crossed distribution may carry a wire node alias and live creation, but
    // OTP decodes it back to the same internal pid. Keeping node/creation out
    // of this local-only index preserves that identity across the wire seam.
    shards: Vec<RwLock<HashMap<u64, DirectoryEntry>>>,
    /// Total live entries across all shards, used for diagnostics and the
    /// removal fast path. Lookup always consults its shard because insertion
    /// publishes the map entry immediately before incrementing this count.
    len: AtomicUsize,
}

impl InboxDirectory {
    /// Compile-time ownership contract for cross-scheduler inbox addressing.
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self {
            domain,
            shards,
            len,
        } = self;
        let _: &VmIdentityDomain = domain;
        let _: &Vec<RwLock<HashMap<u64, DirectoryEntry>>> = shards;
        let _: &AtomicUsize = len;
        let _: fn(&InboxProducer) = InboxProducer::assert_detached_root_contract;
    }

    /// Create an empty directory (no entries; the resident fast path applies).
    pub fn new(domain: VmIdentityDomain) -> Self {
        let mut shards = Vec::with_capacity(DIRECTORY_SHARDS);
        for _ in 0..DIRECTORY_SHARDS {
            shards.push(RwLock::new(HashMap::new()));
        }
        InboxDirectory {
            domain,
            shards,
            len: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn shard_index(pid: &Pid) -> usize {
        (pid.id() as usize) % DIRECTORY_SHARDS
    }

    #[inline]
    fn local_key(&self, pid: &Pid) -> Option<u64> {
        let (id, serial) = pid.local_parts(&self.domain)?;
        Some((id as u64) | ((serial as u64) << 32))
    }

    /// `true` when the aggregate entry count is zero.
    ///
    /// This is diagnostic and supports the owner-serialized removal fast path;
    /// callers must not use it as a concurrent lookup publication barrier.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len.load(Ordering::Acquire) == 0
    }

    /// Total live producer entries (diagnostics / tests).
    pub fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }

    /// The receiver's `(home, producer)`, or `None` when no entry exists (the
    /// resident path applies, or the pid is gone). Clones the entry out so the
    /// caller stages + posts the `Wake` without holding the shard lock.
    ///
    /// This deliberately does not speculate from [`Self::is_empty`]. A setter
    /// inserts under the shard write lock before incrementing the diagnostic
    /// count, so the shard lock is the publication boundary.
    #[inline]
    pub fn get(&self, pid: &Pid) -> Option<DirectoryEntry> {
        let key = self.local_key(pid)?;
        let shard = &self.shards[Self::shard_index(pid)];
        let guard = shard
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&key).cloned()
    }

    /// Publish the local pid's `(id, serial) -> (home, producer)` entry (at
    /// spawn / `install_migrated`).
    /// Overwrites a prior entry; the producer handle is migration-stable, so a
    /// re-publish on migration re-inserts the SAME `Arc` and refreshes `home` to
    /// the new owning scheduler.
    ///
    /// # Panics
    ///
    /// Panics if `pid` carries local parts from a different VM identity
    /// domain than the one this directory is bound to. Every pid published
    /// here is a spawn or migration target of this VM, so a foreign-domain
    /// pid indicates a caller bug upstream, not a reachable runtime
    /// condition.
    pub fn set(&self, pid: &Pid, home: usize, producer: Arc<InboxProducer>) {
        let key = self
            .local_key(pid)
            .expect("an inbox directory only accepts its VM's exact local pids");
        let shard = &self.shards[Self::shard_index(pid)];
        let mut guard = shard
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.insert(key, (home, producer)).is_none() {
            self.len.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Scrub `pid`'s entry at process exit (the same path that removes the
    /// `Process` from its table). A no-op for a pid that was never published
    /// (e.g. every pid at `+S 1`).
    pub fn remove(&self, pid: &Pid) {
        // Fast path: nothing to scrub if no entry was ever published. Avoids a
        // write lock on every process exit at N=1.
        if self.is_empty() {
            return;
        }
        let Some(key) = self.local_key(pid) else {
            return;
        };
        let shard = &self.shards[Self::shard_index(pid)];
        let mut guard = shard
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.remove(&key).is_some() {
            self.len.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl std::fmt::Debug for InboxDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboxDirectory")
            .field("entries", &self.len.load(Ordering::Acquire))
            .field("shards", &self.shards.len())
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Term;

    fn pid(domain: &VmIdentityDomain, n: u32) -> Pid {
        domain.mint_pid(n, 0).expect("valid local test pid")
    }

    /// A contained panic that unwound while holding a shard lock must not make
    /// the directory unusable for every later caller.
    ///
    /// The directory is on the cross-scheduler delivery path, so the next
    /// acquisition is a scheduler thread outside any `catch_unwind`. Its
    /// critical sections are plain map operations, which is why recovery is
    /// correct rather than a guess; see the "Mutex poisoning" section of
    /// `docs/stewardship/resilience.md`.
    #[test]
    fn a_poisoned_shard_still_publishes_and_resolves_entries() {
        let domain = VmIdentityDomain::new();
        let dir = Arc::new(InboxDirectory::new(domain.clone()));
        let target = pid(&domain, 3);
        dir.set(&target, 0, crate::inbox::Inbox::new().producer());

        let poisoner = Arc::clone(&dir);
        let poisoned = pid(&domain, 3);
        let panicked = std::thread::spawn(move || {
            let _guard = poisoner.shards[InboxDirectory::shard_index(&poisoned)]
                .write()
                .unwrap();
            panic!("contained panic while holding an inbox directory shard");
        })
        .join();
        assert!(panicked.is_err(), "the helper thread must have panicked");

        assert!(dir.get(&target).is_some());
        dir.set(&pid(&domain, 4), 1, crate::inbox::Inbox::new().producer());
        assert_eq!(dir.len(), 2);
        dir.remove(&target);
        assert!(dir.get(&target).is_none());
        assert_eq!(dir.len(), 1);
    }

    #[test]
    fn empty_directory_is_the_resident_fast_path() {
        let domain = VmIdentityDomain::new();
        let dir = InboxDirectory::new(domain.clone());
        assert!(dir.is_empty());
        assert!(dir.get(&pid(&domain, 1)).is_none());
        assert_eq!(dir.len(), 0);
    }

    #[test]
    fn lookup_does_not_treat_the_entry_count_as_a_publication_barrier() {
        let domain = VmIdentityDomain::new();
        let dir = InboxDirectory::new(domain.clone());
        let target = pid(&domain, 17);
        let key = dir.local_key(&target).expect("local pid");
        let shard = &dir.shards[InboxDirectory::shard_index(&target)];
        let producer = crate::inbox::Inbox::new().producer();

        // Reproduce set's short window after the map insert and before the
        // diagnostic count increment. A lookup must consult the shard rather
        // than incorrectly reporting the published target absent.
        shard
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, (3, Arc::clone(&producer)));
        assert_eq!(dir.len(), 0, "the simulated setter has not counted yet");
        let (home, found) = dir.get(&target).expect("map entry is authoritative");
        assert_eq!(home, 3);
        assert!(Arc::ptr_eq(&found, &producer));
    }

    #[test]
    fn set_then_get_returns_the_same_producer_handle() {
        let domain = VmIdentityDomain::new();
        let dir = InboxDirectory::new(domain.clone());
        let inbox = crate::inbox::Inbox::new();
        let producer = inbox.producer();
        dir.set(&pid(&domain, 7), 0, Arc::clone(&producer));
        assert!(!dir.is_empty());
        assert_eq!(dir.len(), 1);
        let (home, got) = dir.get(&pid(&domain, 7)).expect("entry present");
        assert_eq!(home, 0, "the published home is returned");
        assert!(
            Arc::ptr_eq(&got, &producer),
            "the directory hands back the same producer Arc",
        );
        // Staging through the fetched handle reaches the owning inbox.
        got.stage_message(Term::int(42), None);
        let mut inbox = inbox;
        inbox.ingest();
        assert_eq!(inbox.message_len(), 1);
    }

    #[test]
    fn remove_scrubs_and_restores_the_fast_path() {
        let domain = VmIdentityDomain::new();
        let dir = InboxDirectory::new(domain.clone());
        let inbox = crate::inbox::Inbox::new();
        dir.set(&pid(&domain, 3), 0, inbox.producer());
        assert_eq!(dir.len(), 1);
        dir.remove(&pid(&domain, 3));
        assert!(dir.is_empty(), "scrub restores the empty fast path");
        assert!(dir.get(&pid(&domain, 3)).is_none());
    }

    #[test]
    fn re_set_same_pid_does_not_double_count() {
        let domain = VmIdentityDomain::new();
        let dir = InboxDirectory::new(domain.clone());
        let inbox = crate::inbox::Inbox::new();
        dir.set(&pid(&domain, 5), 0, inbox.producer());
        dir.set(&pid(&domain, 5), 1, inbox.producer()); // re-publish (e.g. migration install) refreshes home
        assert_eq!(dir.len(), 1, "overwrite does not bump the live count");
        dir.remove(&pid(&domain, 5));
        assert_eq!(dir.len(), 0);
    }

    #[test]
    fn exact_current_source_erased_pid_uses_the_same_directory_entry() {
        let domain = VmIdentityDomain::new();
        let dir = InboxDirectory::new(domain.clone());
        let inbox = crate::inbox::Inbox::new();
        let internal = pid(&domain, 9);
        dir.set(&internal, 2, inbox.producer());

        let source_erased = domain
            .classify_pid(internal.to_erly(), None)
            .expect("exact-current source-erased pid");
        assert_eq!(
            dir.get(&source_erased).map(|(home, _)| home),
            Some(2),
            "VM-bound classification recovers the existing local directory key"
        );
        dir.remove(&source_erased);
        assert!(dir.is_empty());
    }

    #[test]
    fn distinct_pids_route_to_their_own_producers() {
        let domain = VmIdentityDomain::new();
        let dir = InboxDirectory::new(domain.clone());
        let a = crate::inbox::Inbox::new();
        let b = crate::inbox::Inbox::new();
        dir.set(&pid(&domain, 1), 0, a.producer());
        dir.set(&pid(&domain, 2), 1, b.producer());
        assert_eq!(dir.len(), 2);
        // A message for pid(1) reaches a, not b.
        dir.get(&pid(&domain, 1))
            .expect("a")
            .1
            .stage_message(Term::int(1), None);
        let (mut a, mut b) = (a, b);
        a.ingest();
        b.ingest();
        assert_eq!(a.message_len(), 1);
        assert_eq!(b.message_len(), 0);
    }

    #[test]
    fn remove_of_unpublished_pid_is_a_noop() {
        let domain = VmIdentityDomain::new();
        let dir = InboxDirectory::new(domain.clone());
        let inbox = crate::inbox::Inbox::new();
        dir.set(&pid(&domain, 1), 0, inbox.producer());
        dir.remove(&pid(&domain, 99)); // never published
        assert_eq!(dir.len(), 1, "scrubbing an absent pid leaves the count");
    }
}
