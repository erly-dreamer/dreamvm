//! VM-wide live-pid view used by cross-scheduler liveness queries.
//!
//! Each scheduler owns only its resident process records, but
//! `erlang:is_process_alive/1` asks about the whole VM. Sibling
//! [`crate::ProcessTable`] values therefore share one [`LiveSet`]. A pid enters
//! the set when spawn publishes the process and leaves during exit cleanup.
//! Migration does not change membership because the process remains alive while
//! its owner changes.
//!
//! The workload is read-heavy, so the set is split across independent
//! `RwLock<HashSet<_>>` shards selected by local pid id. A lookup or lifecycle
//! update locks only one shard. A lookup racing exit observes either side of the
//! serialized update; callers must not use this boolean as a synchronization
//! barrier.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock, RwLock, Weak};

use erly_symbols::Pid as ErlPid;

/// Shard count for the node-global live-pid set.
///
/// Sixteen is a power of two (the shard index is a bitmask, no modulo) and
/// spreads a 32-CPU node's probes across enough independent locks that the
/// per-shard read-side atomic rarely bounces under the realistic any-pid probe
/// mix. The local-pid `id` counter increments by one per spawn, so `id & MASK`
/// distributes consecutive pids round-robin across the shards.
const NUM_SHARDS: usize = 16;
const SHARD_MASK: usize = NUM_SHARDS - 1;

/// Pick the shard that owns `pid`. Local pids have monotonically-increasing
/// `id` values (the `PidGenerator` issues `id = 1, 2, 3, ...`), so the low bits
/// spread them evenly across the shards.
fn shard_of(pid: &ErlPid) -> usize {
    (pid.id() as usize) & SHARD_MASK
}

/// The shared handle every sibling `ProcessTable` holds. Cloning it is a cheap
/// `Arc::clone`; all clones observe one another's writes through the per-shard
/// locks. There is NO outer lock -- reads and writes go straight to the owning
/// shard's `RwLock`.
pub type SharedLiveSet = Arc<LiveSet>;

/// Create a fresh, empty shared live-pid set.
///
/// `ProcessTable::new` / `with_arc_pid_gen` each call this for a standalone
/// table; `Scheduler::new_sibling` instead clones the primary's handle so all
/// N tables share one node-global live set.
pub fn new_shared() -> SharedLiveSet {
    Arc::new(LiveSet::new())
}

/// The node-global set of live (created, not-yet-exited) local-node pids,
/// sharded into `NUM_SHARDS` independent `RwLock<HashSet<ErlPid>>` buckets.
#[derive(Debug)]
pub struct LiveSet {
    shards: [RwLock<HashSet<ErlPid>>; NUM_SHARDS],
    native_resource_domain: OnceLock<Arc<dreamvm_resources::NativeResourceDomain>>,
}

impl LiveSet {
    /// Create a fresh, empty live-pid set.
    pub fn new() -> Self {
        Self {
            shards: core::array::from_fn(|_| RwLock::new(HashSet::new())),
            native_resource_domain: OnceLock::new(),
        }
    }

    /// Record that `pid` now names a live process. Called at spawn, BEFORE any
    /// BEAM code can observe the pid. Locks only `pid`'s shard.
    pub fn insert(&self, pid: ErlPid) {
        let idx = shard_of(&pid);
        self.shards[idx]
            .write()
            .expect("live set shard poisoned")
            .insert(pid);
    }

    /// Record that `pid` has exited. Called from the process-reap paths.
    /// Returns whether the pid was present (test/introspection helper). Locks
    /// only `pid`'s shard.
    pub fn remove(&self, pid: &ErlPid) -> bool {
        let removed = self.remove_membership(pid);
        if removed && let Some(domain) = self.native_resource_domain.get() {
            domain.process_exited(pid);
        }
        removed
    }

    /// Remove a pid during VM halt without dispatching resource callbacks.
    ///
    /// `erlang:halt` bypasses ordinary process-exit signaling. Resource-domain
    /// shutdown subsequently cancels the still-active monitors.
    pub(crate) fn remove_for_vm_halt(&self, pid: &ErlPid) -> bool {
        self.remove_membership(pid)
    }

    fn remove_membership(&self, pid: &ErlPid) -> bool {
        let idx = shard_of(pid);
        self.shards[idx]
            .write()
            .expect("live set shard poisoned")
            .remove(pid)
    }

    /// Whether `pid` names a live process on the node. Locks only `pid`'s shard
    /// (read), so concurrent probes for pids in different shards do not contend.
    pub fn contains(&self, pid: &ErlPid) -> bool {
        let idx = shard_of(pid);
        self.shards[idx]
            .read()
            .expect("live set shard poisoned")
            .contains(pid)
    }

    /// Take a consistent node-wide snapshot of the live pids.
    ///
    /// The read guards are acquired in shard order and held together while the
    /// set is copied. Spawn and exit update one shard at a time, so the result
    /// describes the set at the instant the final guard is acquired, matching
    /// OTP `processes/0`'s consistent-snapshot contract. A process may still
    /// spawn or exit after the copy; node-wide fan-out users such as old-code
    /// scans and `memsup` must tolerate that later lifecycle race. Migration
    /// does not affect membership.
    pub fn snapshot(&self) -> Vec<ErlPid> {
        let guards: Vec<_> = self
            .shards
            .iter()
            .map(|shard| shard.read().expect("live set shard poisoned"))
            .collect();
        let mut pids = Vec::with_capacity(guards.iter().map(|shard| shard.len()).sum());
        for shard in guards {
            pids.extend(shard.iter().cloned());
        }
        pids.sort_by_key(|pid| (pid.id(), pid.serial()));
        pids
    }

    /// Number of live pids tracked (test/introspection helper). Sums across all
    /// shards, locking each read-side in turn.
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.read().expect("live set shard poisoned").len())
            .sum()
    }

    /// Whether the set holds no live pids.
    pub fn is_empty(&self) -> bool {
        self.shards
            .iter()
            .all(|s| s.read().expect("live set shard poisoned").is_empty())
    }

    #[doc(hidden)]
    /// The shard count (test/introspection helper for the sharding invariant).
    pub const NUM_SHARDS: usize = NUM_SHARDS;
}

impl dreamvm_resources::NativeResourceProcessLiveness for LiveSet {
    fn is_process_alive(&self, pid: &ErlPid) -> bool {
        self.contains(pid)
    }

    fn bind_native_resource_domain(&self, domain: Weak<dreamvm_resources::NativeResourceDomain>) {
        let domain = domain
            .upgrade()
            .expect("a VM live set cannot bind a dropped native resource domain");
        if let Err(candidate) = self.native_resource_domain.set(domain) {
            let existing = self
                .native_resource_domain
                .get()
                .expect("a successfully bound VM live set must retain its resource domain");
            assert!(
                Arc::ptr_eq(existing, &candidate),
                "one VM live set cannot notify multiple native resource domains"
            );
        }
    }
}

impl Default for LiveSet {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn pid(id: u32) -> ErlPid {
        let node = Atom::known("nonode@nohost");
        ErlPid::new(node, id, 0, 0)
    }

    #[test]
    fn insert_remove_contains_round_trip() {
        let set = LiveSet::new();
        let p = pid(1);
        assert!(!set.contains(&p));
        set.insert(p.clone());
        assert!(set.contains(&p));
        assert!(set.remove(&p));
        assert!(!set.contains(&p));
    }

    #[test]
    fn snapshot_is_node_ordered_and_tracks_lifecycle() {
        let set = LiveSet::new();
        set.insert(pid(9));
        set.insert(pid(2));
        set.insert(pid(5));
        assert_eq!(set.snapshot(), vec![pid(2), pid(5), pid(9)]);
        assert!(set.remove(&pid(5)));
        assert_eq!(set.snapshot(), vec![pid(2), pid(9)]);
    }

    #[test]
    fn pids_distribute_across_shards_round_robin() {
        // Consecutive local pids (id = 1, 2, 3, ...) must spread across all
        // shards so no single shard becomes a hotspot under sequential spawn.
        let set = LiveSet::new();
        for id in 1..=(NUM_SHARDS as u32) {
            set.insert(pid(id));
        }
        for shard in &set.shards {
            assert_eq!(
                shard.read().unwrap().len(),
                1,
                "each shard must hold exactly one pid after one round of NUM_SHARDS spawns"
            );
        }
    }

    #[test]
    fn len_and_is_empty_track_inserts_and_removes_across_shards() {
        let set = LiveSet::new();
        assert!(set.is_empty());
        assert_eq!(set.len(), 0);
        for id in 1..=100 {
            set.insert(pid(id));
        }
        assert_eq!(set.len(), 100);
        assert!(!set.is_empty());
        for id in 1..=100 {
            assert!(set.remove(&pid(id)));
        }
        assert_eq!(set.len(), 0);
        assert!(set.is_empty());
    }

    #[test]
    fn snapshot_collects_every_shard_without_duplicates() {
        let set = LiveSet::new();
        let expected: HashSet<_> = (1..=100).map(pid).collect();
        for process in &expected {
            set.insert(process.clone());
        }

        let actual: HashSet<_> = set.snapshot().into_iter().collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn stale_serial_miss_does_not_match_live_id_in_same_shard() {
        // Two pids in the SAME shard (id differs by a multiple of NUM_SHARDS)
        // must be distinct set members -- the shard key is `id & MASK`, but the
        // stored key is the full pid, so a stale-serial pid does not collide.
        let set = LiveSet::new();
        let live = pid(1); // shard 1
        let stale = ErlPid::new(Atom::known("nonode@nohost"), 1, 7, 0); // same id, diff serial
        set.insert(live.clone());
        assert!(set.contains(&live));
        assert!(
            !set.contains(&stale),
            "a different-serial pid must not match a live id in the same shard"
        );
    }

    #[test]
    fn remove_returns_false_for_absent_pid() {
        let set = LiveSet::new();
        assert!(!set.remove(&pid(42)));
        set.insert(pid(42));
        assert!(set.remove(&pid(42)));
        assert!(!set.remove(&pid(42)));
    }

    /// A concurrent-probes-vs-exit stress: many reader threads probe a pid that
    /// one writer thread removes mid-stream. Every read must observe either
    /// `true` (pre-remove) or `false` (post-remove) -- never panic, never a torn
    /// read. The liveness contract allows either answer in the race window; this
    /// test asserts only that the read stays well-defined under contention.
    #[test]
    fn concurrent_contains_vs_remove_stays_defined() {
        let set = Arc::new(LiveSet::new());
        let target = pid(1);
        set.insert(target.clone());

        let n_readers = 8;
        let barrier = Arc::new(std::sync::Barrier::new(n_readers + 1));
        let mut handles = Vec::new();
        for _ in 0..n_readers {
            let set = Arc::clone(&set);
            let barrier = Arc::clone(&barrier);
            let target = target.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut saw_alive = false;
                let mut saw_dead = false;
                for _ in 0..200_000 {
                    if set.contains(&target) {
                        saw_alive = true;
                    } else {
                        saw_dead = true;
                    }
                }
                (saw_alive, saw_dead)
            }));
        }
        barrier.wait(); // release readers
        std::thread::sleep(std::time::Duration::from_millis(2));
        set.remove(&target); // exit mid-stream
        let mut any_alive = false;
        let mut any_dead = false;
        for h in handles {
            let (saw_alive, saw_dead) = h.join().unwrap();
            any_alive |= saw_alive;
            any_dead |= saw_dead;
        }
        // The readers collectively observed both sides of the race (alive before
        // the remove, dead after). Both answers are valid per OTP's window.
        assert!(any_alive, "at least one reader must have seen the live pid");
        assert!(any_dead, "at least one reader must have seen the dead pid");
    }

    /// A multi-scheduler churn stress: N threads interleave `insert` (spawn),
    /// `remove` (exit), and `contains` (is_process_alive) across pids spanning
    /// every shard. This is the production concurrency shape -- every scheduler
    /// shares one `Arc<LiveSet>` and may probe, spawn, or reap any pid. The
    /// contract: `contains` after `remove` for a given pid MUST read `false`
    /// (the shard `RwLock` serialises the two on the same shard), and no
    /// operation may panic or tear. There is no fixed liveness answer mid-race
    /// (OTP allows the window), only the post-remove consistency bound.
    #[test]
    fn multi_thread_spawn_exit_probe_churn_across_all_shards() {
        let set = Arc::new(LiveSet::new());
        let n_threads = 8;
        let pids_per_shard = 32u32;
        // Seed every shard so probes have live targets to race against.
        for s in 0..NUM_SHARDS as u32 {
            for k in 0..pids_per_shard {
                let id = (k * NUM_SHARDS as u32) + s;
                set.insert(pid(id));
            }
        }

        let barrier = Arc::new(std::sync::Barrier::new(n_threads + 1));
        let mut handles = Vec::new();
        for tid in 0..n_threads {
            let set = Arc::clone(&set);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                // Each thread walks a disjoint id band but the shard keys wrap
                // around the whole shard space, so cross-thread / cross-shard
                // races are exercised on every iteration.
                let mut state = (tid as u64)
                    .wrapping_mul(0x9E3779B97F4A7C15)
                    .wrapping_add(1);
                for _ in 0..100_000 {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    let id = (state as u32) % (pids_per_shard * NUM_SHARDS as u32);
                    let p = pid(id);
                    match id % 3 {
                        0 => {
                            set.insert(p);
                        }
                        1 => {
                            set.remove(&p);
                        }
                        _ => {
                            // Probe: defined boolean, no panic.
                            let _ = std::hint::black_box(set.contains(&p));
                        }
                    }
                }
            }));
        }
        barrier.wait();
        for h in handles {
            h.join().expect("worker panicked");
        }
        // Post-churn invariant: a `contains` after a `remove` of a pid the
        // owning thread just removed reads false (same-shard serialisation).
        let probe = pid(NUM_SHARDS as u32); // shard 0
        set.insert(probe.clone());
        assert!(set.contains(&probe));
        assert!(set.remove(&probe));
        assert!(!set.contains(&probe));
    }
}
