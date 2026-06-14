//! `SchedulerSet` -- the N-scheduler cardinality flip (multi-scheduler R6).
//!
//! This is the consumer of every seam R1-R5 built. It constructs `N` sibling
//! [`Scheduler`]s over one shared `Arc<Environment>` (decomposition chunk 8 +
//! [`Scheduler::new_sibling`]), each owning a distinct `ProcessTable` / `Pool` /
//! `SchedulerIo` and a distinct [`SchedulerId`] (`1..=N`), and cross-wires them:
//!
//! - Every scheduler's cross-scheduler inbox `Sender` is collected into a flat
//!   `Vec` (indexed by `home` = `id - 1`), and each scheduler's `ProcessTable`
//!   gets that vector installed via `install_cross_sched_outbox` together with
//!   the home resolver and a `notify` so a routed signal wakes the parked
//!   target sibling (R2's transport, made load-bearing here).
//! - The runtime scheduler count is set to `N` (R5's `set_scheduler_count`), so
//!   `erlang:system_info(schedulers / schedulers_online)` reports `N`.
//!   `smp_support` is OTP-truth (unconditionally `true`, even at `+S 1`, since
//!   OTP 21 made SMP mandatory) and `multi_scheduling` reports `enabled` -- both
//!   set at the R6 cardinality flip (see `run_loop`'s `SchedulerInfo`).
//! - Each scheduler's per-priority `Stealer` handles (R3) are collected so the
//!   steal-on-idle probe can reach siblings' run queues.
//!
//! # Routing: home-by-pid-id (the v0.6 R6 resolver)
//!
//! A pid resolves to its home scheduler by `pid.id() % N` (0-based home index).
//! This is the same routing function the `DistInboxRouter` sharding documents
//! (`pid.id() % shards.len()`, `dist_inbox.rs`); it needs no pid-layout change
//! (the reserved home-in-pid-bits encoding stays reserved) and no shared
//! migration directory (there is no migration at v0.6 -- see below). It is a
//! pure function of the existing pid id, so any scheduler resolves any pid's
//! home with zero shared state.
//!
//! For routing to be *coherent*, a process must actually live in the table of
//! its home scheduler. The shared `Arc<PidGenerator>` mints globally-unique
//! pids across the N tables. A process placed on scheduler `k` is owned by `k`;
//! the home resolver reports `k` iff `pid.id() % N == k`. The daemon + the
//! stress harness seed independent process trees onto specific schedulers via
//! [`Scheduler::spawn`], and `home_is_local` is consulted with the same `id % N`
//! resolver, so a send to a sibling-owned pid routes onto that sibling's inbox
//! and is delivered under the sibling's `&mut` -- the cross-thread keystone.
//!
//! **BEAM-initiated `spawn` placement is local at R6.** A BEAM process calling
//! `spawn/1,3` creates its child on its *own* scheduler (the child's `Process`
//! is inserted into the running scheduler's table inside `try_spawn`, before the
//! spawn-intent drain). Re-homing that child onto a sibling whose index matches
//! `child.id() % N` would mean moving a freshly-created `Process` record across
//! tables -- the same cross-table migration the steal path defers (OTP's proxy /
//! `check_balance`). So at R6 a spawn-burst from one BEAM process stays on that
//! process's scheduler; multi-core distribution comes from independent trees
//! seeded across schedulers (the daemon's root-process placement + the stress
//! harness). Re-homing BEAM spawns is the migration follow-on, with the same
//! trigger as steal-on-idle (ADR 0014 "After R6").
//!
//! # Work-stealing / migration scope at R6
//!
//! Steal-on-idle's run-queue probe seam (R3 `Stealer`s) is wired and reachable
//! ([`SchedulerSet::sibling_stealers`]), but **cross-table process migration is
//! the documented post-R6 follow-on** (ADR 0014 "After R6"; the design's
//! negative-consequences list). A stolen run-queue entry is only a pid; the
//! process's `Task` (interp state) + `Process` (heap/mailbox) live in the
//! victim scheduler's table, so a coherent steal must *migrate the records*,
//! which is OTP's `check_balance` / proxy subsystem -- large, subtle, and gated
//! on a fairness oracle. R6 distributes load at **spawn time** (home-by-pid-id
//! placement spreads children across the N tables), which covers the named
//! ring / spawn / list-compute workloads without migration. The steal probe is
//! held dormant (the seam exists; pulling work across tables is the follow-on).

use std::sync::Arc;

use crate::queue::StealHandles;
use crate::{Scheduler, SchedulerId};

use dreamvm_resources::cross_sched::{CrossSchedSignal, Sender as CrossSchedSender};
use erly_symbols::Pid as ErlPid;

/// Resolve a pid to its 0-based home-scheduler index for an `N`-scheduler VM.
///
/// `pid.id() % N`. This is the production resolver installed into every
/// scheduler's `ProcessTable` outbox at R6 and the function spawn placement
/// uses to decide whether a child stays local or routes to a sibling.
///
/// At `N == 1` this is always `0` (every pid is self-owned) -- the no-op path
/// that keeps the single-scheduler suite byte-identical.
#[inline]
pub fn home_index(pid: &ErlPid, n: usize) -> usize {
    debug_assert!(n >= 1, "scheduler count must be >= 1");
    (pid.id() as usize) % n
}

/// The N-scheduler runtime: the owned set of sibling [`Scheduler`]s plus the
/// cross-scheduler wakeup registry (multi-scheduler R6).
///
/// The daemon spawns one OS thread per scheduler in the set; each thread takes
/// its `Scheduler` by value (it is `Send`) and runs the existing `run_one` slot
/// state machine. The set is constructed single-threaded at VM start, fully
/// wired (outboxes + count + notifies), then [`SchedulerSet::into_schedulers`]
/// hands ownership of each `Scheduler` out to its thread.
pub struct SchedulerSet {
    /// The N schedulers, index `i` carrying `SchedulerId(i + 1)`. `schedulers[0]`
    /// is the primary (it holds the live AC + boot fixtures); `1..N` are siblings
    /// over the shared `Arc<Environment>`.
    schedulers: Vec<Scheduler>,
    /// Per-scheduler cross-scheduler inbox wake signals, index `i` = scheduler
    /// `i`'s notify. A scheduler that routes a signal to sibling `j` signals
    /// `notifies[j]` so a parked `j` wakes and drains. Held here so the daemon
    /// can clone the relevant notify into each thread's routing closure.
    notifies: Vec<Arc<tokio::sync::Notify>>,
    /// Per-scheduler steal handles (R3), index `i` = scheduler `i`'s run-queue
    /// `Stealer`s. The steal-on-idle probe (dormant at R6 pending migration)
    /// reads a sibling's handles from here.
    stealers: Vec<StealHandles>,
}

impl SchedulerSet {
    /// Build an `N`-scheduler set over `primary`'s shared `Arc<Environment>`.
    ///
    /// `primary` is a fully-constructed `Scheduler` (the daemon builds it the
    /// usual way: node identity, code path, boot fixtures, AC). `n` is the `+S`
    /// scheduler count (`>= 1`). At `n == 1` the set holds just the primary,
    /// installs no outbox, and leaves the runtime count at 1 -- byte-identical to
    /// the pre-R6 single scheduler. At `n > 1` it builds `n - 1` siblings, wires
    /// the full cross-scheduler registry, and sets the runtime count to `n`.
    pub fn build(primary: Scheduler, n: usize) -> Self {
        // Production resolver: home = pid.id() % N (see the module doc + the
        // `home_index` rationale). Pairs with home-by-pid-id placement.
        Self::build_with_home_of(primary, n, Arc::new(move |pid: &ErlPid| home_index(pid, n)))
    }

    /// Build an `N`-scheduler set with an explicit pid-home resolver
    /// (multi-scheduler R6).
    ///
    /// Identical to [`build`](Self::build) except the caller supplies
    /// `home_of`, the function mapping a target pid to its 0-based home index.
    /// `build` installs the production `pid.id() % N` resolver; this variant lets
    /// a caller that places processes by an explicit policy (the real-thread
    /// stress test, or a future placement layer that tracks ownership directly)
    /// install a matching resolver, so `home_is_local` / `try_route_cross_sched`
    /// agree with where processes actually live. The resolver is shared (`Arc`)
    /// and cloned into each scheduler's outbox.
    pub fn build_with_home_of(
        primary: Scheduler,
        n: usize,
        home_of: Arc<dyn Fn(&ErlPid) -> usize + Send + Sync>,
    ) -> Self {
        Self::build_inner(primary, n, home_of, true)
    }

    /// Build an `N`-scheduler set with an explicit resolver and steal-on-idle
    /// DISABLED (multi-scheduler M2).
    ///
    /// Identical to [`build_with_home_of`](Self::build_with_home_of) except the M2
    /// steal trigger is not installed, so no process ever migrates. This is for
    /// tests that isolate the cross-scheduler *transport* (the R6 send/signal
    /// routing) and rely on a *fixed* process placement -- a process spawned on
    /// scheduler `k` stays on `k`, so a send from a sibling always takes the
    /// cross-scheduler arm. With steal active a woken receiver could migrate to the
    /// sender's scheduler and make that send local, defeating the transport
    /// isolation. M2's redistribution is proven by its own dedicated test
    /// (`steal_on_idle.rs`), not by the transport test.
    pub fn build_with_home_of_no_steal(
        primary: Scheduler,
        n: usize,
        home_of: Arc<dyn Fn(&ErlPid) -> usize + Send + Sync>,
    ) -> Self {
        Self::build_inner(primary, n, home_of, false)
    }

    fn build_inner(
        primary: Scheduler,
        n: usize,
        home_of: Arc<dyn Fn(&ErlPid) -> usize + Send + Sync>,
        enable_steal: bool,
    ) -> Self {
        assert!(n >= 1, "scheduler count must be >= 1");

        // The shared count drives system_info(schedulers / schedulers_online)
        // + smp_support + multi_scheduling across every scheduler (R5 seam).
        primary.set_scheduler_count(n as u32);

        // M1: wrap the pure resolver with the post-migration override directory.
        // `home_of(pid) = override.get(pid).unwrap_or_else(|| pure(pid))`. The
        // override is the shared `Arc<MigrationOverride>` on the `Environment`,
        // empty until the first migration -- so at N=1 (and for every un-migrated
        // pid at N>1) the `is_empty` guard short-circuits to the pure resolver and
        // routing is byte-identical. The victim publishes `pid -> thief_home` into
        // this directory when it packs a process; this wrapped resolver then
        // routes subsequent sends to the new home.
        let override_dir = primary.migration_override();
        let pure_resolver = Arc::clone(&home_of);
        let home_of: Arc<dyn Fn(&ErlPid) -> usize + Send + Sync> = Arc::new(move |pid: &ErlPid| {
            override_dir.get(pid).unwrap_or_else(|| pure_resolver(pid))
        });

        let mut schedulers = Vec::with_capacity(n);
        schedulers.push(primary);
        for i in 1..n {
            let sibling = schedulers[0].new_sibling(SchedulerId(i as u32 + 1));
            schedulers.push(sibling);
        }

        // Collect the per-scheduler inbox senders + notifies + stealers BEFORE
        // installing outboxes (each outbox needs the full sender vector).
        let senders: Vec<CrossSchedSender<CrossSchedSignal>> = schedulers
            .iter()
            .map(|s| s.cross_sched_inbox_sender())
            .collect();
        let notifies: Vec<Arc<tokio::sync::Notify>> = schedulers
            .iter()
            .map(|s| s.cross_sched_inbox_notify())
            .collect();
        let stealers: Vec<StealHandles> = schedulers.iter().map(|s| s.pool_stealers()).collect();

        // Install the cross-scheduler outbox on every scheduler's table at N>1.
        // Each scheduler's own home index is its 0-based position; the shared
        // resolver maps every target pid to its home. At N=1 we install nothing
        // (no sibling to route to), so home_is_local stays the pure node check
        // and the inbox stays empty -- byte-identical to the pre-R6 scheduler.
        if n > 1 {
            for (i, sched) in schedulers.iter_mut().enumerate() {
                let senders_for_i = senders.clone();
                let resolver = Arc::clone(&home_of);
                sched.install_cross_sched_outbox(
                    i,
                    senders_for_i,
                    Box::new(move |pid: &ErlPid| resolver(pid)),
                );
                // R6 wakeup: poke the destination sibling's inbox notify after a
                // cross-scheduler route, so a parked sibling drains the signal
                // within the same loop trip instead of waiting out its bounded
                // `park_for_io` interval. Without this the serving-IO chain (an
                // acceptor handing a connection to a handler on a sibling) stalls
                // under load -- the multi-scheduler inbound-IO bug (ADR 0014).
                let notifies_for_i = notifies.clone();
                sched
                    .process_table_mut()
                    .set_cross_sched_waker(Box::new(move |home: usize| {
                        if let Some(n) = notifies_for_i.get(home) {
                            n.notify_one();
                        }
                    }));
                // Install the steal-on-idle state (multi-scheduler M2): the full
                // sibling stealer + notify vectors (index = home), so scheduler `i`'s
                // idle-arm probe can reach any sibling's run queue and poke any
                // sibling's inbox. The steal probe skips its own slot (`home == i`).
                // Skipped when `enable_steal` is false (transport-isolation tests
                // that rely on fixed placement).
                if enable_steal {
                    sched.install_steal_state(i, stealers.clone(), notifies.clone());
                }
            }
        }

        SchedulerSet {
            schedulers,
            notifies,
            stealers,
        }
    }

    /// The number of schedulers in the set (`N`).
    pub fn len(&self) -> usize {
        self.schedulers.len()
    }

    /// Whether the set is empty (never true: `build` requires `n >= 1`).
    pub fn is_empty(&self) -> bool {
        self.schedulers.is_empty()
    }

    /// The wake signal for scheduler `i`'s cross-scheduler inbox. A routing
    /// thread clones this to poke a parked sibling after enqueuing a signal.
    pub fn notify(&self, i: usize) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.notifies[i])
    }

    /// The steal handles for every scheduler (index = scheduler home). The
    /// steal-on-idle probe reads a sibling's handles from this; dormant at R6
    /// pending cross-table migration (see the module doc).
    pub fn sibling_stealers(&self) -> &[StealHandles] {
        &self.stealers
    }

    /// Borrow the primary scheduler (`SchedulerId(1)`), the one that holds the
    /// live application controller + boot fixtures. The daemon boot path
    /// (`run_boot_script`, `run_start_apps`) drives the primary before the N
    /// threads spawn.
    pub fn primary(&self) -> &Scheduler {
        &self.schedulers[0]
    }

    /// Mutably borrow the primary scheduler for the boot path.
    pub fn primary_mut(&mut self) -> &mut Scheduler {
        &mut self.schedulers[0]
    }

    /// Consume the set, returning the N owned `Scheduler`s (index `i` =
    /// `SchedulerId(i + 1)`). The daemon spawns one thread per returned
    /// scheduler, moving each by value into its thread.
    pub fn into_schedulers(self) -> Vec<Scheduler> {
        self.schedulers
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;

    fn primary() -> Scheduler {
        Scheduler::new(AtomTable::default(), BifTable::new())
    }

    #[test]
    fn home_index_is_pid_id_modulo_n() {
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        let p = ErlPid::new(node, 7, 0, 0);
        assert_eq!(home_index(&p, 1), 0, "N=1: every pid homes on scheduler 0");
        assert_eq!(home_index(&p, 4), 3, "7 % 4 == 3");
        assert_eq!(home_index(&p, 3), 1, "7 % 3 == 1");
    }

    #[test]
    fn n1_set_holds_only_primary_and_leaves_count_at_one() {
        let set = SchedulerSet::build(primary(), 1);
        assert_eq!(set.len(), 1);
        // N=1: no outbox installed, so every local pid is self-owned.
        assert_eq!(
            set.primary().scheduler_count(),
            1,
            "the runtime scheduler count stays 1 at N=1"
        );
    }

    #[test]
    fn n4_set_builds_four_siblings_with_distinct_ids() {
        let set = SchedulerSet::build(primary(), 4);
        assert_eq!(set.len(), 4);
        let ids: Vec<u32> = set
            .schedulers
            .iter()
            .map(|s| s.scheduler_id().get())
            .collect();
        assert_eq!(ids, vec![1, 2, 3, 4], "ids are 1..=N in order");
        // The runtime count is N, so system_info reports 4 + smp_support flips.
        assert_eq!(set.primary().scheduler_count(), 4);
    }

    #[test]
    fn n4_set_routes_a_sibling_owned_send_off_the_local_table() {
        // After wiring, a pid whose id % 4 != home reports home_is_local == false
        // on the schedulers that do not own it -- the cross-scheduler arm.
        let set = SchedulerSet::build(primary(), 4);
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        // id 6 homes on scheduler index 2 (6 % 4 == 2).
        let pid = ErlPid::new(node, 6, 0, 0);
        assert!(
            !set.schedulers[0].process_table().home_is_local(&pid),
            "scheduler 0 does not own pid id 6 (homes on 2)"
        );
        assert!(
            set.schedulers[2].process_table().home_is_local(&pid),
            "scheduler 2 owns pid id 6 (6 % 4 == 2)"
        );
    }
}
