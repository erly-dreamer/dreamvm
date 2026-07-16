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

use dreamvm_process::inbox_directory::InboxDirectory;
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
        Self::build_with_online(primary, n, n)
    }

    /// Build `total` scheduler workers with only `online` initially online.
    ///
    /// This implements startup `+S N:M`: all `N` workers and run queues exist,
    /// while workers `M+1..=N` are gated by `run_one_gated` until the online
    /// count is raised. `build(primary, N)` is the `M == N` convenience form.
    pub fn build_with_online(primary: Scheduler, total: usize, online: usize) -> Self {
        assert!(online >= 1, "online scheduler count must be >= 1");
        assert!(online <= total, "online schedulers cannot exceed total");
        // Production resolver: home = pid.id() % N (see the module doc + the
        // `home_index` rationale). Pairs with home-by-pid-id placement.
        //
        // `publish_residency = true`: the pure `pid.id() % N` resolver names a
        // pre-existing process's home by its pid id, which need NOT match where it
        // actually lives (the daemon boots its whole kernel/AC tree on the primary
        // BEFORE wiring, so a primary-resident pid whose `id % N != 0` must get a
        // residency override or a sibling send strands). The custom-resolver
        // builders pass `false` -- they own placement explicitly.
        Self::build_inner(
            primary,
            total,
            online,
            Arc::new(move |pid: &ErlPid| home_index(pid, total)),
            true,
            true,
        )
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
        // Custom resolver: the caller owns placement, so no automatic residency
        // override is published (the resolver already names each pid's true home).
        Self::build_inner(primary, n, n, home_of, true, false)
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
        // Custom resolver, no auto residency publish (see `build_with_home_of`).
        Self::build_inner(primary, n, n, home_of, false, false)
    }

    fn build_inner(
        primary: Scheduler,
        n: usize,
        online: usize,
        home_of: Arc<dyn Fn(&ErlPid) -> usize + Send + Sync>,
        enable_steal: bool,
        publish_residency: bool,
    ) -> Self {
        assert!(n >= 1, "scheduler count must be >= 1");
        assert!(online >= 1, "online scheduler count must be >= 1");
        assert!(online <= n, "online schedulers cannot exceed total");

        // The shared count drives system_info(schedulers / schedulers_online)
        // + smp_support + multi_scheduling across every scheduler (R5 seam).
        primary.set_scheduler_counts(n as u32, online as u32);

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

        let (notifies, stealers) = wire_schedulers(
            &mut schedulers,
            &home_of,
            enable_steal,
            publish_residency,
            n,
        );

        let set = SchedulerSet {
            schedulers,
            notifies,
            stealers,
        };
        set.install_run_queue_observer();
        set
    }

    /// Build the `n - 1` sibling schedulers for a BORROWED primary, wiring the
    /// full cross-scheduler registry across the primary + siblings, and return the
    /// siblings (index `i` carrying `SchedulerId(i + 2)`).
    ///
    /// This is the `&mut`-primary counterpart of [`build`](Self::build): the
    /// caller keeps ownership of the primary (it is still being driven on the
    /// caller's thread -- e.g. the daemon's synchronous `-eval` boot pump) and
    /// moves the returned siblings into their own threads. The cross-scheduler
    /// outbox + steal state are installed identically to `build`, so a process
    /// spawned on the primary routes/steals across the siblings exactly as in the
    /// owned-set path.
    ///
    /// `enable_steal` controls whether the steal-on-idle probe is wired (the
    /// daemon passes `true` so idle siblings pull runnable compute off the busy
    /// primary). The production `pid.id() % n` resolver is installed (same as
    /// [`Self::build`]). At `n <= 1` this returns an empty vec and installs nothing --
    /// byte-identical to the single-scheduler path.
    pub fn build_siblings_for(
        primary: &mut Scheduler,
        n: usize,
        enable_steal: bool,
    ) -> Vec<Scheduler> {
        Self::build_siblings_for_with_online(primary, n, n, enable_steal)
    }

    /// Borrowed-primary form of [`Self::build_with_online`].
    pub fn build_siblings_for_with_online(
        primary: &mut Scheduler,
        n: usize,
        online: usize,
        enable_steal: bool,
    ) -> Vec<Scheduler> {
        assert!(n >= 1, "scheduler count must be >= 1");
        assert!(online >= 1, "online scheduler count must be >= 1");
        assert!(online <= n, "online schedulers cannot exceed total");
        if n <= 1 {
            primary.set_scheduler_counts(1, 1);
            return Vec::new();
        }

        // Shared count drives system_info(schedulers) across every scheduler.
        primary.set_scheduler_counts(n as u32, online as u32);

        // Production resolver wrapped with the M1 migration-override directory --
        // identical to `build_inner`. Empty until the first migration, so routing
        // is the pure `id % n` until then.
        let pure: Arc<dyn Fn(&ErlPid) -> usize + Send + Sync> =
            Arc::new(move |pid: &ErlPid| home_index(pid, n));
        let override_dir = primary.migration_override();
        let home_of: Arc<dyn Fn(&ErlPid) -> usize + Send + Sync> =
            Arc::new(move |pid: &ErlPid| override_dir.get(pid).unwrap_or_else(|| pure(pid)));

        // Build the siblings (ids 2..=n) off the borrowed primary, then assemble a
        // unified `&mut` slice (primary at index 0) and run the SAME wiring.
        let mut siblings: Vec<Scheduler> = (1..n)
            .map(|i| primary.new_sibling(SchedulerId(i as u32 + 1)))
            .collect();
        {
            let mut all: Vec<&mut Scheduler> = Vec::with_capacity(n);
            all.push(primary);
            all.extend(siblings.iter_mut());
            // `publish_residency = true`: the daemon boots its kernel/AC tree on
            // the (borrowed) primary BEFORE this wiring, so pre-existing primary-
            // resident pids whose `id % n` names a sibling must get a residency
            // override or a sibling send strands. Pure `id % n` resolver.
            wire_scheduler_refs(
                &mut all,
                &home_of,
                enable_steal,
                /* publish_residency */ true,
                n,
            );
        }
        // Install the live run-queue observer over the assembled primary +
        // siblings (id order: primary = id 1, then siblings id 2..=n) so
        // `statistics(run_queue_lengths | active_tasks | total_* | run_queues)`
        // can snapshot every scheduler's queue depth + executing state.
        let mut rq_entries = Vec::with_capacity(n);
        rq_entries.push((primary.pool_stealers(), primary.async_bif_vm_state()));
        rq_entries.extend(
            siblings
                .iter()
                .map(|s| (s.pool_stealers(), s.async_bif_vm_state())),
        );
        primary.install_run_queue_observer(rq_entries);
        siblings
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

    /// Install the live per-scheduler run-queue observer for
    /// `statistics(run_queue_lengths | active_tasks | total_* | run_queues)`.
    ///
    /// Gathers one `(StealHandles, AsyncBifVmState)` pair per scheduler in
    /// scheduler-id order (index 0 = primary = id 1) and installs the closure
    /// into the shared `VmRegistries`. Called once at pool build. See
    /// [`Scheduler::install_run_queue_observer`].
    fn install_run_queue_observer(&self) {
        let entries = self
            .schedulers
            .iter()
            .map(|s| (s.pool_stealers(), s.async_bif_vm_state()))
            .collect();
        self.schedulers[0].install_run_queue_observer(entries);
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
    /// `SchedulerId(i + 1)`). Runtime owners spawn one thread per returned
    /// scheduler, moving each worker by value into its thread.
    pub fn into_schedulers(self) -> Vec<Scheduler> {
        self.schedulers
    }
}

/// Cross-wire an owned `&mut [Scheduler]` (index 0 = primary) and return the
/// collected `(notifies, stealers)` the [`SchedulerSet`] keeps. Thin owned-slice
/// adapter over [`wire_scheduler_refs`] so both `build_inner` (owned vec) and
/// `build_siblings_for` (borrowed primary + sibling vec) share one wiring body.
fn wire_schedulers(
    schedulers: &mut [Scheduler],
    home_of: &Arc<dyn Fn(&ErlPid) -> usize + Send + Sync>,
    enable_steal: bool,
    publish_residency: bool,
    n: usize,
) -> (Vec<Arc<tokio::sync::Notify>>, Vec<StealHandles>) {
    let mut refs: Vec<&mut Scheduler> = schedulers.iter_mut().collect();
    wire_scheduler_refs(&mut refs, home_of, enable_steal, publish_residency, n)
}

/// Install the cross-scheduler outbox + wakeup waker + (optionally) steal-on-idle
/// state across every scheduler in `scheds` (index = home), at `N > 1`.
///
/// This is the single wiring body shared by [`SchedulerSet::build`] (owned set)
/// and [`SchedulerSet::build_siblings_for`] (borrowed primary). It collects each
/// scheduler's inbox sender / notify / stealer handles, then installs the full
/// vectors onto every scheduler so any scheduler can route a signal to (and wake)
/// any other and -- when `enable_steal` -- probe any sibling's run queue. At
/// `len <= 1` it installs nothing (no sibling to route to / steal from), keeping
/// the single-scheduler path byte-identical.
fn wire_scheduler_refs(
    scheds: &mut [&mut Scheduler],
    home_of: &Arc<dyn Fn(&ErlPid) -> usize + Send + Sync>,
    enable_steal: bool,
    publish_residency: bool,
    n: usize,
) -> (Vec<Arc<tokio::sync::Notify>>, Vec<StealHandles>) {
    // Collect the per-scheduler inbox senders + notifies + stealers BEFORE
    // installing outboxes (each outbox needs the full sender vector).
    let senders: Vec<CrossSchedSender<CrossSchedSignal>> = scheds
        .iter()
        .map(|s| s.cross_sched_inbox_sender())
        .collect();
    let notifies: Vec<Arc<tokio::sync::Notify>> = scheds
        .iter()
        .map(|s| s.scheduler_inbox_notify())
        .collect();
    let query_senders: Vec<_> = scheds
        .iter()
        .map(|scheduler| scheduler.substrate_query_sender())
        .collect();
    let stealers: Vec<StealHandles> = scheds.iter().map(|s| s.pool_stealers()).collect();
    let host_op_senders: Vec<std::sync::mpsc::Sender<dreamvm_node_substrate::HostOp>> = scheds
        .iter()
        .map(|s| s.raw_host_op_sender())
        .collect();
    let quiescence_wakes: Vec<_> = scheds
        .iter()
        .map(|scheduler| scheduler.quiescence_wake_handle())
        .collect();
    let cross_sched_activity = Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Install the cross-scheduler outbox on every scheduler's table at N>1.
    // Each scheduler's own home index is its 0-based position; the shared
    // resolver maps every target pid to its home. At N=1 we install nothing
    // (no sibling to route to), so home_is_local stays the pure node check
    // and the inbox stays empty -- byte-identical to the pre-R6 scheduler.
    // Decoupled delivery (ADR 0022): ONE shared `InboxProducer` directory across
    // all siblings, so a sender on any scheduler resolves any receiver's
    // migration-stable producer without `&mut` on the owning table. Installed at
    // N>1 alongside the outbox; the delivery signals (Send/Exit/Link/Unlink/
    // UnlinkAck/Monitor/Demonitor/MonitorDown/GroupLeader) route through it, the
    // coordination signals keep the per-scheduler inbox. At N=1 it is never
    // created -- byte-identical.
    let inbox_directory = Arc::new(InboxDirectory::new());
    if scheds.len() > 1 {
        for (i, sched) in scheds.iter_mut().enumerate() {
            sched.install_substrate_query_router(i, query_senders.clone(), notifies.clone());
            sched.install_host_op_router(
                i,
                host_op_senders.clone(),
                notifies.clone(),
                Arc::clone(home_of),
                Arc::clone(&cross_sched_activity),
                quiescence_wakes.clone(),
            );
            let senders_for_i = senders.clone();
            let resolver = Arc::clone(home_of);
            sched.install_cross_sched_outbox(
                i,
                senders_for_i,
                Box::new(move |pid: &ErlPid| resolver(pid)),
            );
            sched
                .process_table_mut()
                .install_cross_sched_activity_generation(Arc::clone(&cross_sched_activity));
            // Install the shared producer directory + back-fill every process
            // ALREADY resident at wiring time. The spawn-time publish (Part A,
            // `spawn_impl`) only covers processes spawned AFTER a directory is
            // installed; the daemon boots its whole kernel/app tree BEFORE wiring
            // siblings, so those predate it and MUST be published here or a
            // cross-scheduler delivery to a pre-wiring process would find no
            // producer and wrongly drop it as a dead pid (the directory-absence
            // liveness oracle). Every live process is addressable (unlike the
            // residency override, which stays minimal): a delivery can target any
            // of them.
            sched
                .process_table_mut()
                .install_inbox_directory(Arc::clone(&inbox_directory));
            let existing_pids: Vec<ErlPid> = sched.process_table().iter_pids().collect();
            for pid in existing_pids {
                if let Some(proc) = sched.process_table().get(&pid) {
                    inbox_directory.set(pid, i, proc.inbox.producer());
                }
            }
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

            // Multi-scheduler residency coherence (M3): publish `pid -> i` for every
            // process that ALREADY lives in this scheduler's table at wiring time so
            // the pure `pid.id() % N` resolver agrees with actual residency. This
            // matters when the set is wired AFTER processes were placed (the daemon
            // boots its whole kernel/app tree on the primary, THEN wires siblings):
            // without it a sibling sending to a pre-existing primary-resident process
            // whose `pid.id() % N != i` would route to the wrong scheduler and strand
            // the message. New processes spawned after wiring publish their own
            // residency (`Scheduler::spawn` + `drain_spawn_intents`); this closes the
            // gap for the ones that predate the wiring.
            //
            // Only the PURE-resolver builders (`build`, `build_siblings_for`) opt in
            // (`publish_residency`): a custom-resolver caller owns placement and its
            // resolver already names each pid's true home, so an override would be
            // redundant. Within those, we publish ONLY when residency DIVERGES from
            // the pure resolver (`i != home_index(pid, n)`) -- exactly the
            // `pack_and_route_migration` principle (no entry when the pure resolver
            // already routes there), so the directory stays minimal / `is_empty()`
            // hot for the pids that happen to home where they live.
            if publish_residency {
                let override_dir = sched.migration_override();
                let existing: Vec<_> = sched.process_table().iter_pids().collect();
                for pid in existing {
                    if home_index(&pid, n) != i {
                        override_dir.set(pid, i);
                    }
                }
            }
        }
    }

    (notifies, stealers)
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
    fn n4_m2_set_builds_all_workers_but_starts_two_online() {
        let set = SchedulerSet::build_with_online(primary(), 4, 2);
        assert_eq!(set.len(), 4);
        assert_eq!(set.primary().scheduler_count(), 4);
        assert_eq!(set.primary().online_scheduler_count(), 2);
        let online: Vec<bool> = set.schedulers.iter().map(Scheduler::is_online).collect();
        assert_eq!(online, vec![true, true, false, false]);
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

    // K-A: the borrowed-primary `build_siblings_for` path wires the primary the
    // same way `build` does (count set, cross-scheduler outbox installed, routing
    // coherent), and returns the N-1 siblings with ids 2..=N. This is the path the
    // daemon uses to make the synchronous `-eval` shim scale at `+S N` without
    // moving the (still-being-driven) primary into a `SchedulerSet`.
    #[test]
    fn build_siblings_for_wires_borrowed_primary_like_build() {
        let mut prim = primary();
        let siblings = SchedulerSet::build_siblings_for(&mut prim, 4, /* enable_steal */ true);

        // N-1 siblings, ids 2..=4.
        assert_eq!(siblings.len(), 3, "n=4 yields 3 siblings");
        let ids: Vec<u32> = siblings.iter().map(|s| s.scheduler_id().get()).collect();
        assert_eq!(ids, vec![2, 3, 4], "sibling ids are 2..=N in order");

        // The shared count is set so system_info(schedulers) reports N.
        assert_eq!(prim.scheduler_count(), 4);

        // The primary's table got the cross-scheduler outbox installed, so a pid
        // it does not home is routed off-table (the cross-scheduler arm).
        assert!(
            prim.process_table().has_cross_sched_outbox(),
            "the borrowed primary gets the cross-scheduler outbox installed"
        );
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        let pid = ErlPid::new(node.clone(), 6, 0, 0); // 6 % 4 == 2 -> not home on the primary
        assert!(
            !prim.process_table().home_is_local(&pid),
            "primary does not own pid id 6 (homes on sibling index 2) after wiring"
        );
        // A pid the primary DOES home stays local (id 8 % 4 == 0).
        let local = ErlPid::new(node, 8, 0, 0);
        assert!(
            prim.process_table().home_is_local(&local),
            "primary owns pid id 8 (8 % 4 == 0)"
        );
    }

    // K-A: at n=1 the borrowed-primary path is inert -- no siblings, no outbox,
    // byte-identical to the single-scheduler runtime.
    #[test]
    fn build_siblings_for_is_inert_at_n1() {
        let mut prim = primary();
        let siblings = SchedulerSet::build_siblings_for(&mut prim, 1, true);
        assert!(siblings.is_empty(), "n=1 yields no siblings");
        assert!(
            !prim.process_table().has_cross_sched_outbox(),
            "n=1 installs no cross-scheduler outbox (single-scheduler byte-identical)"
        );
    }
}
