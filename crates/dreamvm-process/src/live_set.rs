//! Node-global live-pid view (`erlang:is_process_alive/1` cross-scheduler
//! liveness, K-A chunk 5f query-BIF follow-up).
//!
//! # Why this is node-global, not per-scheduler
//!
//! `erlang:is_process_alive(Pid)` answers a node-wide question: does this pid
//! name a process that exists and has not exited, anywhere on the node? In BEAM
//! the process table is conceptually one node-global structure, so the answer is
//! independent of which scheduler thread the caller runs on
//! (`erts/emulator/beam/erl_bif_info.c::is_process_alive_1`).
//!
//! DREAM runs N scheduler threads, each owning its own [`crate::ProcessTable`]
//! (the lifecycle record for the pids HOMED on that scheduler). A process homed
//! on -- or stolen onto -- scheduler B is absent from scheduler A's table, so the
//! bare `is_alive_observed` read on the caller's table reports `false` for a
//! genuinely-live sibling-owned process. That is the K-A chunk 5f bug: OTP's
//! `logger_h_common:log/2` asserts `true = is_process_alive(OlpPid)` on EVERY log
//! event; at the N=CPU default the OlpPid frequently lives on a sibling scheduler,
//! the assert fails `{badmatch,false}`, the logger handler removes itself
//! (`removed_failing_handler`), and logging dies mid-stream under load.
//!
//! Unlike a registered name (which has no home encoding), a pid DOES encode its
//! home scheduler, so signals route cross-scheduler. But `is_process_alive` is a
//! synchronous QUERY -- it needs an answer in the caller's BIF body, not a
//! fire-and-forget delivery. Routing it to the owning scheduler needs the dormant
//! cross-scheduler request/reply RESUME primitive (the "R6 pickup"). A node-global
//! live-pid SET serves the boolean answer with O(1) reads instead: the hot-path
//! usage is read-heavy (one read per log event), so cheap reads matter more than
//! cheap spawn/exit, and the set is the minimal structure that answers
//! "exists + not exited" cross-scheduler.
//!
//! # Lifecycle (insert at spawn, remove at exit)
//!
//! A pid is inserted when its `Process` record is CREATED (`spawn_impl`) and
//! removed when the process EXITS (the `exit_process` / `remove_process_halted`
//! reap paths, alongside the name/alias cleanup). MIGRATION does NOT touch the
//! set: a process moving from one scheduler's table to another is still alive, so
//! `pack_for_migration` / `install_migrated` leave the set entry in place.
//!
//! The set holds only LOCAL-node pids (every `spawn_impl` pid is local-node);
//! callers gate the consult on `pid.node() == local_node()`, so a remote-node pid
//! is never served from here -- remote liveness stays the distribution path,
//! untouched.
//!
//! The sibling `ProcessTable`s share ONE instance behind an `Arc<LiveSet>`
//! ([`SharedLiveSet`]) installed at sibling construction, exactly as they already
//! share the node-global name registry and alias table. At N=1 the single table
//! owns its own set and the answer is byte-identical (every local pid is
//! self-owned and present).
//!
//! # Sharded read path (the liveness-fast-path lever)
//!
//! The set is read once per cross-scheduler `is_process_alive/1` (the logger /
//! sys / monitor-setup hot path) and written only at spawn / exit. A single
//! node-global `RwLock<HashSet>` -- the pre-lever shape -- bounces ONE cache line
//! across every reader: under N concurrent probes each read-side atomic
//! increment/decrement serialises on that line, and the per-probe cost climbs
//! steeply with N (measured: ~33 ns at N=1, ~80 ns at N=4, ~145 ns at N=8,
//! ~97 ns at N=16 on a 32-CPU powersave host; see `benches/live_set_contains.rs`).
//!
//! The set is therefore sharded into [`NUM_SHARDS`] independent
//! `RwLock<HashSet<ErlPid>>` buckets, keyed by the low bits of the local pid
//! `id` (which the `PidGenerator` increments by one per spawn, so consecutive
//! pids round-robin across shards). A `contains` probe locks ONE shard; a
//! concurrent probe for a pid in a different shard takes a different lock and
//! does not bounce this probe's cache line. Writes (spawn insert, exit remove)
//! lock only the owning shard, so an exit on shard K does not block a probe on
//! shard J. The sharded per-probe cost stays flat at ~25-30 ns regardless of N
//! (measured parity with the legacy shape at N=1, so no single-scheduler
//! regression), while the legacy single-lock cost climbs with N.
//!
//! Sharding is the sound fit for a large mutable set: an `ArcSwap` copy-on-write
//! snapshot (the `SpawnDefaults` lever's mechanism) would be O(set size) per
//! spawn/exit, which is wrong for a set that can hold thousands of live pids
//! under supervision churn. A future lever could go fully lock-free (epoch-based
//! reclamation / a dense generation-indexed table); this lever removes the single
//! global lock from the hot path at low risk.
//!
//! # Correctness vs a concurrent exit (the race window)
//!
//! `is_process_alive/1` is a boolean query; OTP allows a just-exited process to
//! read alive-or-dead in a narrow window (`is_process_alive_1` traps through
//! `erts_internal:is_process_alive/1` to sync, but the observable boolean is
//! still eventually-consistent with the exit). DREAM's sharded set preserves the
//! SAME window the pre-lever single-lock set did: a `contains` that races a
//! `remove` on the same shard observes either the pre- or post-remove state,
//! because the shard's `RwLock` serialises the two. A `contains` on a DIFFERENT
//! shard than the exiting pid's is unaffected (it never could have seen that pid
//! anyway). Migration never touches the set, so a migrating process stays
//! observable-alive throughout. The boolean liveness contract is unchanged.

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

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
/// sharded into [`NUM_SHARDS`] independent `RwLock<HashSet<ErlPid>>` buckets.
#[derive(Debug)]
pub struct LiveSet {
    shards: [RwLock<HashSet<ErlPid>>; NUM_SHARDS],
}

impl LiveSet {
    /// Create a fresh, empty live-pid set.
    pub fn new() -> Self {
        Self {
            shards: core::array::from_fn(|_| RwLock::new(HashSet::new())),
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
