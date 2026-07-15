//! Cross-table process migration and load-balancing policy.
//!
//! A migration moves one live process `P` from a victim scheduler `V`'s tables
//! to a thief scheduler `T`'s tables. In DREAM a run-queue entry is only a pid;
//! the data the entry refers to -- the [`Task`] (interp state: registers, call
//! stack, IP, fcalls) in `V`'s [`Pool`](crate::Pool) and the
//! [`dreamvm_process::Process`] (lifecycle: heap, mailbox, links, monitors,
//! signal queue, flags, status) in `V`'s [`ProcessTable`](dreamvm_process::ProcessTable)
//! -- live **by value** in `V`'s owned, lock-free structures (ADR 0014). So a
//! coherent steal in DREAM is not a pointer swap (OTP's model) but a **physical
//! cross-thread move of two owned records**.
//!
//! The move travels over the same cross-scheduler inbox the
//! [`CrossSchedSignal`](dreamvm_resources::cross_sched::CrossSchedSignal) surface
//! already uses, as one heavier variant: the victim packs the two records into a
//! [`MigratableProcess`], wraps it in the opaque
//! [`MigrationPayload`] trait
//! object the layer-5 transport carries without inspecting, and enqueues a
//! `CrossSchedSignal::Migrate` onto the thief's inbox. The thief downcasts back
//! to `MigratableProcess` at its drain and installs the records under its own
//! `&mut`. See "Migration handoff" in `docs/design/scheduler-migration.md`.
//!
//! # Why a concrete payload behind a `dyn` trait object
//!
//! `Process` (layer 6) and `Task` (layer 7) cannot be named by
//! `dreamvm-resources` (layer 5), where the inbox transport lives. The transport
//! therefore carries `Box<dyn MigrationPayload + Send>` -- a marker trait defined
//! at layer 5 and implemented here by the concrete `MigratableProcess` that owns
//! both records. This reuses the one inbox notify/drain seam (the design's
//! decided default over a dedicated typed migration channel, which would double
//! the slot-boundary drain seams for a downcast performed only during migration).
//! The `dyn`-to-concrete downcast at the drain is one
//! `Box<dyn Any>::downcast` per handoff -- a rare event by construction.

use std::sync::Arc;

use crossbeam_deque::Steal;
use erly_symbols::Pid as ErlPid;

use dreamvm_process::Process as LifecycleProcess;
use dreamvm_resources::cross_sched::MigrationPayload;
use dreamvm_term::Pid;

use crate::Task;
use crate::queue::StealHandles;

/// The two owned records that travel in a [`CrossSchedSignal::Migrate`] handoff
/// (multi-scheduler M1).
///
/// Packed by the victim under its `&mut` (removing the [`LifecycleProcess`] from
/// its `ProcessTable` and the [`Task`] from its `Pool`), carried opaquely over
/// the inbox, and installed by the thief under its `&mut`. Everything a process
/// is -- mailbox, signal queue, links, monitors, flags, status, and its full
/// interp execution state -- lives *in* these two records, so it all follows the
/// process to its new home with zero rewriting (identities are
/// location-independent: a link/monitor names a pid/ref, not a table slot).
/// The envelope deliberately cannot be cloned: duplicating it would duplicate
/// one live process identity and its arena ownership.
///
/// Construction and fields stay crate-private so safe callers cannot bypass
/// the scheduler's migratability check or separate a process from the task and
/// arena graph that make its transfer sound.
///
/// [`CrossSchedSignal::Migrate`]: dreamvm_resources::cross_sched::CrossSchedSignal::Migrate
pub(crate) struct MigratableProcess {
    /// The pid being migrated -- the routing key and the override-directory key.
    pub(crate) pid: Pid,
    /// The lifecycle record (heap, mailbox, signal queue, links, monitors,
    /// flags, status). Boxed so the trait object stays a thin pointer and the
    /// `CrossSchedSignal` enum's other (pid-sized) variants are not bloated by a
    /// heavy inline `Process`.
    pub(crate) process: Box<LifecycleProcess>,
    /// The execution record (interp state + module + entry atom + priority). At
    /// v0.6 only `Task<LatencyPolicy>` exists, so the handoff carries the
    /// concrete `LatencyPolicy` task. The module is an `Arc<DreamModule>` --
    /// shared immutable code, OTP's absolute-code-pointer analogue -- so the
    /// `Task` move clones the `Arc` (cheap), not the module bytes.
    pub(crate) task: Box<Task<crate::LatencyPolicy>>,
    /// Whether `P` was on `V`'s run queue (steal only ever migrates runnable
    /// processes; a parked / `Waiting` / `TrapWaiting` process is never a steal
    /// candidate). `T` enqueues `P` iff `runnable`.
    pub(crate) runnable: bool,
}

// SAFETY: a migration handoff removes both records from the victim before the
// channel can publish them, and the thief installs the moved records before
// making the process runnable. No process-local term is accessed concurrently;
// its arena and every raw term that points into it move as one exclusive owner.
// `pack_and_route_migration` rejects tasks with a non-Send yielding-BIF
// continuation before packing either record, and `MigratableProcess::new`
// asserts that invariant again at this unsafe boundary.
// Shared module data is lowered into process-independent storage before it is
// installed in an `Arc`. The payload cannot be cloned in production (see
// `clone_box`), so this certification applies only to the single ownership
// transfer represented by `MigratableProcess`.
#[allow(unsafe_code)]
unsafe impl Send for MigratableProcess {}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<MigratableProcess>();
};

impl MigratableProcess {
    /// Pack the two records (and the runnable flag) into the migratable envelope.
    pub(crate) fn new(
        pid: Pid,
        process: LifecycleProcess,
        task: Task<crate::LatencyPolicy>,
        runnable: bool,
    ) -> Self {
        assert!(
            task.interp.yielding_bif.is_none(),
            "a task with a non-Send yielding BIF continuation must remain scheduler-pinned"
        );
        MigratableProcess {
            pid,
            process: Box::new(process),
            task: Box::new(task),
            runnable,
        }
    }
}

impl std::fmt::Debug for MigratableProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigratableProcess")
            .field("pid", &self.pid)
            .field("runnable", &self.runnable)
            .finish_non_exhaustive()
    }
}

impl MigrationPayload for MigratableProcess {
    fn target_pid(&self) -> &Pid {
        &self.pid
    }

    fn as_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }

    fn clone_box(&self) -> Box<dyn MigrationPayload + Send> {
        // Migration signals are never cloned in production (one handoff, moved
        // once). `Process` / `Task` are deliberately not `Clone` (a process is a
        // single-owner record; cloning one would duplicate identity). This impl
        // exists solely so `CrossSchedSignal`'s `#[derive(Clone)]` type-checks;
        // calling it is a contract violation, not a recoverable path.
        panic!(
            "MigratableProcess must never be cloned: a migration handoff moves \
             the single-owner records exactly once (clone would duplicate a \
             live process's identity)"
        );
    }
}

// ---------------------------------------------------------------------------
// Steal-on-idle policy + anti-thrash guards (multi-scheduler M2).
// ---------------------------------------------------------------------------
//
// M1 landed the handoff MECHANISM (the record-move over the inbox + the override
// directory + forward-on-miss). M2 FIRES it: at the `None`-from-dequeue arm in
// `run_one`, before parking, an idle scheduler probes its siblings' R3 `Stealer`s
// to find a victim with backlog, selects candidate pids from the victim's
// LOWER-priority lane (so the victim keeps its urgent work), and issues a
// `MigrateRequest` per candidate (the M1 grant consumes it). The three anti-thrash
// guards (`STEAL_MIN_VICTIM_LEN`, `STEAL_COOLDOWN_SLOTS`, the bounded probe budget)
// keep migration count bounded so a steal-only balancer cannot livelock.
//
// At N=1 there is no sibling to probe, so `StealState` is `None` and the trigger
// is inert -- the suite stays byte-identical.

/// Minimum victim run-queue length below which a victim is not probed for steals
/// (multi-scheduler M2 anti-thrash guard 1).
///
/// A scheduler with only one runnable process keeps it: stealing the *last*
/// runnable process off a barely-busy sibling is the classic ping-pong seed (it
/// goes idle, steals one back, the original goes idle, ...). Requiring the
/// victim's probed lane to hold more than this watermark before any steal means a
/// near-empty victim is left alone. OTP's analogue is implicit in its balance
/// cadence + bound flag; DREAM makes it an explicit lane-length watermark because
/// pull-only stealing has no global rebalance pass to dampen it at v0.6.
pub(crate) const STEAL_MIN_VICTIM_LEN: usize = 2;

/// The number of the owning scheduler's slots a freshly-migrated process is
/// pinned-by-recency and cannot be re-stolen (multi-scheduler M2 anti-thrash
/// guard 2).
///
/// A just-migrated task carries a `migrated_at_slot` stamp (set by
/// `Pool::install_migrated` from the thief's slot clock). The victim's grant
/// predicate refuses a `MigrateRequest` for a task whose stamp is within this
/// window of the current slot, so the A-steals-from-B-then-B-steals-back loop
/// cannot churn the same process: once moved, it gets a few slots to make
/// progress on its new home before it is eligible to move again.
pub(crate) const STEAL_COOLDOWN_SLOTS: u64 = 16;

/// The maximum number of candidate pids a single idle steal attempt pulls from
/// one victim in one pass (multi-scheduler M2 batch cap).
///
/// OTP steals `ceil(victim_lane_len / 2)` capped at 100 (`erl_process.c:4528`).
/// DREAM caps lower: its handoff is a record *move*, not a pointer swap, so a
/// large batch is a large inbox payload (each candidate is a separate
/// `MigrateRequest` the victim packs into the next handoff). Half-the-lane capped
/// to this keeps both the victim's pack cost and the inbox payload bounded; tuned
/// against the ring / spawn workloads (the design's open question 1, default 8).
pub(crate) const STEAL_BATCH_CAP: usize = 8;

// ---------------------------------------------------------------------------
// Periodic push-rebalance (multi-scheduler M5) -- the complement to M2's pull.
// ---------------------------------------------------------------------------
//
// M2's steal-on-idle is a PULL: an idle scheduler reaches across to a busy
// sibling and takes work. It fires only from the `None`-from-dequeue arm, so a
// scheduler that NEVER idles never pulls -- and a never-idle fast consumer leaves
// an over-full producer's backlog stuck (the M4 `fairness_producer_consumer`
// trigger). M5 closes that gap with OTP's `check_balance` PUSH (erl_process.c:4894):
// periodically, an OVER-FULL scheduler proactively shoves its tail toward the
// shortest sibling, so a backlog drains even when no sibling ever idles to steal.
//
// The push reuses the M1 handoff in the PUSH direction: the over-full scheduler
// is BOTH the selector (it picks its own tail) and the packer (it owns the
// records), so -- unlike pull, which needs a `MigrateRequest` round-trip to ask
// the victim to pack -- it packs directly under its own `&mut` and routes one
// `Migrate` handoff to the target. Same record-move, same override publish (the
// pushed pid moves AWAY from its pure-resolver home), different initiator.
//
// Three anti-thrash guards keep it from over-correcting:
//   1. REBALANCE_INTERVAL_SLOTS -- the balance cadence (don't rebalance every slot).
//   2. PUSH_IMBALANCE_WATERMARK -- only push when own_depth exceeds the shortest
//      sibling by this margin (a small imbalance is left for steal-on-idle).
//   3. The STEAL_COOLDOWN_SLOTS recency pin (shared with M2) -- a just-arrived
//      process is not immediately pushed back out -- plus the PUSH_BATCH_CAP on
//      how many move per pass, and the migration_count ceiling the oracle asserts.
//
// At N=1 there is no sibling, so `StealState` is `None` and the trigger is inert.

/// The push-rebalance cadence: a scheduler attempts a push-rebalance once every
/// this many of its own slots (multi-scheduler M5 anti-thrash guard 1).
///
/// OTP runs `check_balance` every `2000 * CONTEXT_REDS` reductions
/// (`ERTS_RUNQ_CHECK_BALANCE_REDS_PER_SCHED`, `erl_process.c:63`). DREAM counts in
/// SLOTS rather than reductions (its deterministic per-scheduler tick): each slot
/// is one process run for up to `SLOT_BUDGET` reductions, so a slot-count cadence
/// is the natural DREAM analogue of OTP's reduction cadence. Rebalancing on a
/// cadence (not every slot) is the primary anti-thrash bound: an over-full
/// scheduler gets many slots to drain naturally (via steal-on-idle siblings)
/// between push passes, so the push only fires for a PERSISTENT imbalance no pull
/// corrected. Small enough that a starving backlog drains promptly; large enough
/// that the push is rare relative to ordinary scheduling.
pub(crate) const REBALANCE_INTERVAL_SLOTS: u64 = 512;

/// The run-queue depth margin (own minus shortest-sibling) above which a
/// push-rebalance fires (multi-scheduler M5 anti-thrash guard 2).
///
/// A push only fires when this scheduler's run-queue depth exceeds the SHORTEST
/// sibling's by more than this watermark -- so a minor imbalance (which
/// steal-on-idle handles when a sibling next idles) does not trigger a push, and
/// a push never shoves work toward a sibling that is already nearly as loaded.
/// This is OTP's `check_balance` "migrate toward the run queue with the fewest"
/// arithmetic reduced to a single watermark: DREAM pushes only when the gap is
/// wide enough that the move is unambiguously corrective. Set above
/// [`STEAL_MIN_VICTIM_LEN`] so the push and the pull policies do not fight over a
/// shallow queue.
pub(crate) const PUSH_IMBALANCE_WATERMARK: usize = 4;

/// The maximum number of processes a single push-rebalance pass sheds toward the
/// shortest sibling (multi-scheduler M5 batch cap).
///
/// Mirrors [`STEAL_BATCH_CAP`]'s role for the pull direction: each pushed process
/// is a record-move handoff, so a bounded batch keeps the per-pass pack cost and
/// the inbox payload bounded. A push pass moves at most this many, then waits for
/// the next cadence tick -- so a large backlog drains over several passes rather
/// than one big lurch, which (with the watermark re-checked each pass) settles
/// toward balance without overshoot.
pub(crate) const PUSH_BATCH_CAP: usize = 8;

/// Per-scheduler steal-on-idle state (multi-scheduler M2).
///
/// Installed by [`SchedulerSet`](crate::SchedulerSet) at N>1 alongside the
/// cross-scheduler outbox: the sibling run-queue `Stealer` handles (the lock-free
/// candidate selector), the sibling inbox notifies (the wakeup poke target), and
/// this scheduler's own home index. `None` at N=1 -- no sibling, no steal.
///
/// The probe cursor is a per-scheduler round-robin offset advanced each probe so
/// N idle schedulers do not all hammer scheduler 0 (the thundering-herd avoidance
/// the design + ADR 0014's `wakeup_other` note flag). It is seeded from the home
/// index so the N schedulers start their probes at different siblings.
pub struct StealState {
    /// This scheduler's own `0`-based home index (skipped when probing siblings).
    home: usize,
    /// One [`StealHandles`] per scheduler, index = home. `stealers[home]` is this
    /// scheduler's own (never probed). Cloned `Stealer`s are `Send + Sync`.
    stealers: Vec<StealHandles>,
    /// One inbox notify per scheduler, index = home. After routing a
    /// `MigrateRequest` to a victim (or a `Migrate` handoff to a thief), the
    /// originator pokes the destination's notify so a parked destination wakes and
    /// drains within one loop trip instead of the full park interval.
    notifies: Vec<Arc<tokio::sync::Notify>>,
    /// Round-robin probe offset, advanced per probe attempt. Seeded from `home`.
    probe_cursor: usize,
}

impl StealState {
    /// Build the per-scheduler steal state. `home` is this scheduler's index;
    /// `stealers` / `notifies` are the full per-scheduler vectors (index = home).
    pub fn new(
        home: usize,
        stealers: Vec<StealHandles>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
    ) -> Self {
        debug_assert_eq!(stealers.len(), notifies.len());
        debug_assert!(home < stealers.len());
        StealState {
            home,
            stealers,
            notifies,
            // Seed the cursor from home so sibling probes start staggered.
            probe_cursor: home,
        }
    }

    /// The number of schedulers in the set (`N`).
    fn n(&self) -> usize {
        self.stealers.len()
    }

    /// Poke a destination scheduler's inbox notify so a parked destination wakes
    /// and drains a routed migration signal (the wakeup poke M1 left a stub).
    pub fn notify_home(&self, home: usize) {
        if let Some(notify) = self.notifies.get(home) {
            notify.notify_one();
        }
    }

    /// Probe siblings round-robin (from the rotating cursor) for a victim with
    /// stealable backlog, and return the candidate pids to request plus the
    /// victim's home index (multi-scheduler M2).
    ///
    /// Probe order is randomised-by-cursor so N idle schedulers do not all hammer
    /// scheduler 0. The probe budget is bounded to `N - 1` siblings (one sweep),
    /// stopping at the first sibling with a lane over the `STEAL_MIN_VICTIM_LEN`
    /// watermark. Candidate selection prefers the victim's LOWER-priority lane
    /// (`normal` before `high` before `max`) -- you take a busy sibling's
    /// *background* work, not the foreground work it is about to run -- and pulls a
    /// half-the-lane batch capped at `STEAL_BATCH_CAP`.
    ///
    /// The popped pids are the *candidates* only: the actual transfer is the
    /// request/handoff exchange (only the victim can lawfully remove the records
    /// from its `&mut` tables). A `Stealer::steal` here removes the run-queue
    /// *token*, but the records live in the victim's `Pool.tasks` + `ProcessTable`,
    /// not in the deque -- so the victim still packs them at grant time
    /// (`pack_task` removes by pid from the task map; the scrubbed token is a
    /// no-op). If the victim declines (ineligible / cooled-down / pinned), the
    /// candidate is simply not migrated and the thief re-probes next idle tick;
    /// the only consequence of a discarded token is the candidate runs one slot
    /// later on the victim, which is benign.
    ///
    /// Returns `None` when no sibling has stealable backlog (the thief parks).
    pub fn probe_for_victim(&mut self) -> Option<(usize, Vec<ErlPid>)> {
        let n = self.n();
        // Bounded probe budget: at most N-1 siblings, one sweep, then park.
        for _ in 0..n.saturating_sub(1) {
            let victim = self.probe_cursor % n;
            // Advance the cursor every probe so the next idle tick starts at the
            // following sibling (round-robin, staggered per scheduler).
            self.probe_cursor = self.probe_cursor.wrapping_add(1);
            if victim == self.home {
                continue; // never steal from self.
            }
            if let Some(candidates) = select_candidates(&self.stealers[victim]) {
                return Some((victim, candidates));
            }
        }
        None
    }

    /// Probe for a push-rebalance target (multi-scheduler M5): if THIS scheduler's
    /// run queue is over-full relative to its shortest sibling, return the sibling
    /// to push toward plus the candidate pids to shed from this scheduler's tail.
    ///
    /// This is the PUSH complement to [`Self::probe_for_victim`]'s pull. Where the
    /// pull probe inspects SIBLING queues for backlog to steal, the push probe
    /// inspects THIS scheduler's own queue (`stealers[home]`) for an over-full
    /// condition and, when found, picks the LEAST-loaded sibling as the push
    /// target. It fires only when `own_depth - shortest_sibling_depth` exceeds
    /// `PUSH_IMBALANCE_WATERMARK` -- a persistent imbalance steal-on-idle did not
    /// correct (because no sibling ever idled to steal).
    ///
    /// The candidates are drawn from this scheduler's LOWER-priority lane first
    /// (`normal` -> `high` -> `max`), mirroring the steal policy: a scheduler sheds
    /// its background work, keeping its urgent lanes to run. They are selected by
    /// popping this scheduler's OWN steal-end (the owner may use its `Stealer`; the
    /// caller packs each by pid via `pack_task`, which scrubs the deque, so the
    /// popped token and the record removal stay consistent -- a declined candidate
    /// is re-enqueued by `requeue_declined_steal`, exactly as on the pull path).
    ///
    /// Returns `None` when this scheduler is not over-full (no push needed) or has
    /// no sibling shorter than itself by the watermark (nowhere beneficial to push).
    pub fn probe_for_push_target(&mut self) -> Option<(usize, Vec<ErlPid>)> {
        let n = self.n();
        let own_depth = lane_depth(&self.stealers[self.home]);
        // Find the shortest sibling (the most beneficial push target).
        let mut shortest: Option<(usize, usize)> = None; // (home, depth)
        for sib in 0..n {
            if sib == self.home {
                continue;
            }
            let depth = lane_depth(&self.stealers[sib]);
            match shortest {
                Some((_, best)) if depth >= best => {}
                _ => shortest = Some((sib, depth)),
            }
        }
        let (target, target_depth) = shortest?;
        // Only push for a PERSISTENT imbalance wide enough that the move is
        // unambiguously corrective (the anti-thrash watermark). A `saturating_sub`
        // keeps it a no-op when the sibling is as loaded as us.
        if own_depth.saturating_sub(target_depth) <= PUSH_IMBALANCE_WATERMARK {
            return None;
        }
        // Shed our tail (lowest-priority lane first), a bounded batch.
        let candidates = select_push_candidates(&self.stealers[self.home])?;
        Some((target, candidates))
    }
}

/// Total run-queue depth across all three priority lanes of one scheduler's
/// [`StealHandles`] (multi-scheduler M5). The `Stealer::len` reads are a cheap
/// atomic load each; the sum is the scheduler's run-queue depth for the
/// imbalance comparison.
fn lane_depth(handles: &StealHandles) -> usize {
    handles.normal.len() + handles.high.len() + handles.max.len()
}

/// Select push-rebalance candidates from THIS scheduler's own lanes, shedding the
/// lower-priority tail first and capping at [`PUSH_BATCH_CAP`] (multi-scheduler M5).
///
/// Identical lane-preference to [`select_candidates`] (the pull selector) -- a
/// scheduler sheds its background work, keeping its urgent lanes -- but capped at
/// [`PUSH_BATCH_CAP`] and gated on the over-full condition the caller already
/// checked (so unlike the pull selector there is no per-lane min-backlog
/// watermark here: the whole-queue imbalance gate already qualified the push).
/// Returns `None` when every lane is empty (nothing to shed).
fn select_push_candidates(handles: &StealHandles) -> Option<Vec<ErlPid>> {
    if let Some(c) = take_push_batch(&handles.normal, |item| item.0.clone()) {
        return Some(c);
    }
    if let Some(c) = take_push_batch(&handles.high, |pid| pid.clone()) {
        return Some(c);
    }
    take_push_batch(&handles.max, |pid| pid.clone())
}

/// Pop up to [`PUSH_BATCH_CAP`] candidate pids off one lane's
/// [`Stealer`](crossbeam_deque::Stealer) for a push-rebalance (multi-scheduler M5).
///
/// `extract` maps the lane's item to the pid (the normal lane carries
/// `(ErlPid, schedule_count)`, the strict lanes a bare `ErlPid`). Returns `None`
/// when the lane yields nothing (empty or a transient deque race -- stop this pass
/// and re-check at the next cadence tick rather than spinning).
fn take_push_batch<T, F>(stealer: &crossbeam_deque::Stealer<T>, extract: F) -> Option<Vec<ErlPid>>
where
    F: Fn(&T) -> ErlPid,
{
    let mut candidates = Vec::new();
    for _ in 0..PUSH_BATCH_CAP {
        match stealer.steal() {
            Steal::Success(item) => candidates.push(extract(&item)),
            Steal::Empty | Steal::Retry => break,
        }
    }
    if candidates.is_empty() {
        None
    } else {
        Some(candidates)
    }
}

/// Select steal candidates from one victim's [`StealHandles`], preferring the
/// lower-priority lane and pulling a half-the-lane batch capped at
/// [`STEAL_BATCH_CAP`] (multi-scheduler M2).
///
/// Lane preference is `normal` -> `high` -> `max` (lowest priority first): the
/// victim keeps its urgent work. A lane qualifies only if its length exceeds the
/// [`STEAL_MIN_VICTIM_LEN`] watermark (the anti-thrash min-backlog guard), so the
/// last runnable process on a barely-busy sibling is never taken. Returns `None`
/// when no lane has stealable backlog.
fn select_candidates(handles: &StealHandles) -> Option<Vec<ErlPid>> {
    // Lower-priority-first: normal, then high, then max.
    if let Some(c) = steal_from_lane(&handles.normal, |item| item.0.clone()) {
        return Some(c);
    }
    if let Some(c) = steal_from_lane(&handles.high, |pid| pid.clone()) {
        return Some(c);
    }
    steal_from_lane(&handles.max, |pid| pid.clone())
}

/// Pull a watermark-gated, half-and-cap batch of candidate pids from one lane's
/// [`Stealer`](crossbeam_deque::Stealer).
///
/// `extract` maps the lane's item type to the pid (the normal lane carries
/// `(ErlPid, schedule_count)`, the strict lanes carry a bare `ErlPid`). Returns
/// `None` if the lane is at or below the min-backlog watermark; otherwise pops up
/// to `min(ceil(len/2), STEAL_BATCH_CAP)` items, discarding the run-queue token
/// (the records are requested via the M1 handoff, not installed from the steal).
fn steal_from_lane<T, F>(stealer: &crossbeam_deque::Stealer<T>, extract: F) -> Option<Vec<ErlPid>>
where
    F: Fn(&T) -> ErlPid,
{
    let len = stealer.len();
    if len <= STEAL_MIN_VICTIM_LEN {
        return None;
    }
    // Half the lane, capped -- OTP's steal-half policy, with a tighter cap because
    // DREAM's handoff is a record move (a large batch is a large inbox payload).
    let want = len.div_ceil(2).min(STEAL_BATCH_CAP);
    let mut candidates = Vec::with_capacity(want);
    for _ in 0..want {
        match stealer.steal() {
            Steal::Success(item) => candidates.push(extract(&item)),
            // Empty: the lane drained (the owner popped concurrently) -- stop.
            // Retry: a transient deque race -- stop this pass, re-probe next tick
            // rather than spinning (the bounded-budget posture).
            Steal::Empty | Steal::Retry => break,
        }
    }
    if candidates.is_empty() {
        None
    } else {
        Some(candidates)
    }
}
