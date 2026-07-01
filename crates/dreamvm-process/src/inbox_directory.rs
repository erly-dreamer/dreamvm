//! `InboxDirectory` -- the sharded `pid -> Arc<InboxProducer>` addressing map
//! (decoupled-delivery sub-chunk 2, ADR 0022).
//!
//! # What this is
//!
//! ADR 0022 makes each process's [`Inbox`](crate::inbox::Inbox) the single
//! delivery point, reachable by any sender on any scheduler. A cross-scheduler
//! send needs the receiver's [`InboxProducer`](crate::inbox::InboxProducer)
//! handle WITHOUT `&mut` on the owning scheduler's `ProcessTable` (which it
//! cannot reach). This directory is that addressing layer: a sharded, lock-
//! guarded `pid -> Arc<InboxProducer>` map, `Arc`-shared across all schedulers
//! (held by the scheduler `Environment`, the one place the N schedulers
//! coordinate -- the same place [`MigrationOverride`] lives).
//!
//! It is a deliberate MIRROR of
//! `dreamvm_resources::cross_sched::MigrationOverride`: the same
//! `SHARDS`-way `RwLock<HashMap>` structure, the same `is_empty()` atomic
//! fast-path guard, the same `pid.id() % SHARDS` indexing, and the same
//! exit-scrub lifecycle. The differences are the value type
//! (`Arc<InboxProducer>` vs a home index) and the population trigger (a producer
//! entry is published at SPAWN, not only at migration, because any live process
//! can receive a cross-scheduler message).
//!
//! # The N=1 fast path
//!
//! At a single scheduler nothing is ever sent cross-scheduler -- every send
//! resolves to the resident process and pushes straight into its `Inbox` under
//! `&mut`. So the directory is never consulted, and the wiring (sub-chunk 3)
//! gates population on `N > 1`: at `+S 1` no entry is ever written, `is_empty()`
//! stays `true`, and [`Self::get`] short-circuits on one relaxed atomic load
//! without taking a shard lock -- byte-identical to the pre-split delivery path.
//!
//! # Entry lifecycle (wired in sub-chunk 3)
//!
//! - **set** at spawn / `install_migrated`: publish `pid -> producer` so a racing
//!   cross-scheduler send can reach the process the instant it exists.
//! - **get** on the cross-scheduler send arm: clone the `Arc<InboxProducer>` out
//!   (a refcount bump), release the read lock, then stage into the producer --
//!   the directory lock is never held across the stage.
//! - **remove** at process exit (the same path that removes the `Process` from
//!   its table). The map size is bounded by the live-process count.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use erly_symbols::Pid as ErlPid;

use crate::inbox::InboxProducer;

/// Number of shards. A small power of two keeps the index (`pid.id() % SHARDS`)
/// a cheap mask and bounds lock contention. Mirrors `MigrationOverride`'s
/// `OVERRIDE_SHARDS`.
const DIRECTORY_SHARDS: usize = 16;

/// A directory entry: the process's `(home_scheduler_index, producer_handle)`.
/// The `home` is published synchronously with the producer (see [`InboxDirectory`]).
type DirectoryEntry = (usize, Arc<InboxProducer>);

/// The sharded `pid -> Arc<InboxProducer>` cross-scheduler addressing map.
///
/// `Arc`-shared across every sibling `ProcessTable` via the scheduler
/// `Environment`. See the module docs for the lifecycle and the N=1 fast path.
pub struct InboxDirectory {
    /// Per-shard `pid -> (home, producer)` maps. Empty until the first cross-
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
    shards: Vec<RwLock<HashMap<ErlPid, DirectoryEntry>>>,
    /// Total live entries across all shards. The `is_empty()` fast-path guard:
    /// [`Self::get`] reads this one atomic and skips the shard lock entirely when
    /// it is zero, so the no-cross-scheduler case pays one relaxed load, never a
    /// lock.
    len: AtomicUsize,
}

impl InboxDirectory {
    /// Create an empty directory (no entries; the resident fast path applies).
    pub fn new() -> Self {
        let mut shards = Vec::with_capacity(DIRECTORY_SHARDS);
        for _ in 0..DIRECTORY_SHARDS {
            shards.push(RwLock::new(HashMap::new()));
        }
        InboxDirectory {
            shards,
            len: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn shard_index(pid: &ErlPid) -> usize {
        (pid.id() as usize) % DIRECTORY_SHARDS
    }

    /// `true` when no producer entry exists -- the resident `&mut` delivery path
    /// is authoritative. One relaxed atomic load; no shard lock. This is the
    /// N=1-byte-identical fast-path guard.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len.load(Ordering::Acquire) == 0
    }

    /// Total live producer entries (diagnostics / tests).
    pub fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }

    /// The receiver's `(home, producer)`, or `None` when no entry exists (the
    /// resident path applies, or the pid is gone). Short-circuits on the
    /// `is_empty` guard so the no-cross-scheduler path never takes a shard lock.
    /// Clones the entry out so the caller stages + posts the `Wake` without
    /// holding the shard lock.
    #[inline]
    pub fn get(&self, pid: &ErlPid) -> Option<DirectoryEntry> {
        if self.is_empty() {
            return None;
        }
        let shard = &self.shards[Self::shard_index(pid)];
        let guard = shard.read().expect("inbox directory shard poisoned");
        guard.get(pid).cloned()
    }

    /// Publish `pid -> (home, producer)` (at spawn / `install_migrated`).
    /// Overwrites a prior entry; the producer handle is migration-stable, so a
    /// re-publish on migration re-inserts the SAME `Arc` and refreshes `home` to
    /// the new owning scheduler.
    pub fn set(&self, pid: ErlPid, home: usize, producer: Arc<InboxProducer>) {
        let shard = &self.shards[Self::shard_index(&pid)];
        let mut guard = shard.write().expect("inbox directory shard poisoned");
        if guard.insert(pid, (home, producer)).is_none() {
            self.len.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Scrub `pid`'s entry at process exit (the same path that removes the
    /// `Process` from its table). A no-op for a pid that was never published
    /// (e.g. every pid at `+S 1`).
    pub fn remove(&self, pid: &ErlPid) {
        // Fast path: nothing to scrub if no entry was ever published. Avoids a
        // write lock on every process exit at N=1.
        if self.is_empty() {
            return;
        }
        let shard = &self.shards[Self::shard_index(pid)];
        let mut guard = shard.write().expect("inbox directory shard poisoned");
        if guard.remove(pid).is_some() {
            self.len.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Default for InboxDirectory {
    fn default() -> Self {
        Self::new()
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
    use erly_symbols::Atom;

    fn pid(n: u32) -> ErlPid {
        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        ErlPid::new(node, n, 0, 0)
    }

    #[test]
    fn empty_directory_is_the_resident_fast_path() {
        let dir = InboxDirectory::new();
        assert!(dir.is_empty());
        // get short-circuits to None without ever touching a shard lock.
        assert!(dir.get(&pid(1)).is_none());
        assert_eq!(dir.len(), 0);
    }

    #[test]
    fn set_then_get_returns_the_same_producer_handle() {
        let dir = InboxDirectory::new();
        let inbox = crate::inbox::Inbox::new();
        let producer = inbox.producer();
        dir.set(pid(7), 0, Arc::clone(&producer));
        assert!(!dir.is_empty());
        assert_eq!(dir.len(), 1);
        let (home, got) = dir.get(&pid(7)).expect("entry present");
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
        let dir = InboxDirectory::new();
        let inbox = crate::inbox::Inbox::new();
        dir.set(pid(3), 0, inbox.producer());
        assert_eq!(dir.len(), 1);
        dir.remove(&pid(3));
        assert!(dir.is_empty(), "scrub restores the empty fast path");
        assert!(dir.get(&pid(3)).is_none());
    }

    #[test]
    fn re_set_same_pid_does_not_double_count() {
        let dir = InboxDirectory::new();
        let inbox = crate::inbox::Inbox::new();
        dir.set(pid(5), 0, inbox.producer());
        dir.set(pid(5), 1, inbox.producer()); // re-publish (e.g. migration install) refreshes home
        assert_eq!(dir.len(), 1, "overwrite does not bump the live count");
        dir.remove(&pid(5));
        assert_eq!(dir.len(), 0);
    }

    #[test]
    fn distinct_pids_route_to_their_own_producers() {
        let dir = InboxDirectory::new();
        let a = crate::inbox::Inbox::new();
        let b = crate::inbox::Inbox::new();
        dir.set(pid(1), 0, a.producer());
        dir.set(pid(2), 1, b.producer());
        assert_eq!(dir.len(), 2);
        // A message for pid(1) reaches a, not b.
        dir.get(&pid(1))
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
        let dir = InboxDirectory::new();
        let inbox = crate::inbox::Inbox::new();
        dir.set(pid(1), 0, inbox.producer());
        dir.remove(&pid(99)); // never published
        assert_eq!(dir.len(), 1, "scrubbing an absent pid leaves the count");
    }
}
