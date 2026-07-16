//! Cross-table process migration and load-balancing policy.
//!
//! A migration moves one live process from a source scheduler to a destination
//! scheduler. The source owns two records for a BEAM process: a [`Task`] with
//! interpreter and scheduling state in its [`Pool`](crate::Pool), and a
//! [`dreamvm_process::Process`] with lifecycle state in its
//! [`ProcessTable`](dreamvm_process::ProcessTable). Both records must move
//! together before the destination can run the process.
//!
//! The move travels over the same cross-scheduler inbox the
//! [`CrossSchedSignal`](dreamvm_resources::cross_sched::CrossSchedSignal) surface
//! already uses. The source packs the records into a [`MigratableProcess`],
//! wraps it in the opaque [`MigrationPayload`] carried by the lower transport
//! layer, and enqueues `CrossSchedSignal::Migrate` for the destination. The
//! destination downcasts the payload and installs both records while it has
//! exclusive access to its scheduler state. See "Migration handoff" in
//! `docs/design/scheduler-migration.md`.
//!
//! # Why a concrete payload behind a `dyn` trait object
//!
//! `Process` (layer 6) and `Task` (layer 7) cannot be named by
//! `dreamvm-resources` (layer 5), where the inbox transport lives. The transport
//! therefore carries `Box<dyn MigrationPayload + Send>`, a marker trait defined
//! at layer 5 and implemented here by the concrete payload. The transport can
//! route the target pid without depending on either owned record; the scheduler
//! layer recovers the concrete type when it drains the handoff.

use std::sync::Arc;

use crossbeam_deque::Steal;
use erly_symbols::Pid as ErlPid;

use dreamvm_process::MigratingProcess as LifecycleProcess;
use dreamvm_resources::cross_sched::MigrationPayload;
use dreamvm_term::Pid;

use crate::Task;
use crate::queue::StealHandles;

/// The two owned records carried by a [`CrossSchedSignal::Migrate`] handoff.
///
/// The source removes the [`LifecycleProcess`] from its `ProcessTable` and the
/// [`Task`] from its `Pool`. The destination installs both under its own
/// exclusive scheduler access. Process identities and process-local terms do
/// not depend on a scheduler table slot, so pids, links, monitors, references,
/// mailbox contents, signals, and interpreter state remain intact. The install
/// path updates scheduler-local routing and timer state where needed.
/// The envelope deliberately cannot be cloned: duplicating it would duplicate
/// one live process identity and its arena ownership.
///
/// Construction and fields stay crate-private so safe callers cannot bypass
/// the scheduler's migratability check or separate a process from the task and
/// arena graph that make its transfer sound.
///
/// [`CrossSchedSignal::Migrate`]: dreamvm_resources::cross_sched::CrossSchedSignal::Migrate
pub(crate) struct MigratableProcess {
    /// The pid used for routing and the residency override.
    pub(crate) pid: Pid,
    /// The lifecycle record: heap, mailbox, signal queue, links, monitors,
    /// flags, and status.
    pub(crate) process: Box<LifecycleProcess>,
    /// The execution record: interpreter state, code generation, entry atom,
    /// priority, and scheduler bookkeeping. Moving the task also moves its
    /// `Arc<DreamModule>` handle; module bytes remain in shared immutable code.
    pub(crate) task: Box<Task<crate::LatencyPolicy>>,
    /// Whether the destination should enqueue the process after installation.
    ///
    /// Pull and push balancing select runnable processes. Offline-scheduler
    /// evacuation may also move an eligible parked process, which is installed
    /// without a run-queue entry.
    pub(crate) runnable: bool,
}

// SAFETY: a migration handoff removes both records from the source before the
// channel can publish them, and the destination installs the moved records before
// making the process runnable. No process-local term is accessed concurrently;
// its arena and every raw term that points into it move as one exclusive owner.
// `Process::is_migratable` excludes process state pinned to the source scheduler.
// `pack_and_route_migration` also rejects a task with a non-Send yielding-BIF
// continuation before packing either record, and `MigratableProcess::new`
// asserts that task invariant again at this unsafe boundary.
// Shared module data is lowered into process-independent storage before it is
// installed in an `Arc`. Migration routing moves the payload; `clone_box`
// panics rather than duplicating these records. This certification therefore
// applies to the single ownership transfer represented by `MigratableProcess`.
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
        // Process and Task are deliberately single-owner records. The transport
        // derives Clone for its other signal variants, but cloning this variant
        // would duplicate one live process identity and is an invariant failure.
        panic!(
            "MigratableProcess must never be cloned: a migration handoff moves \
             the single-owner records exactly once (clone would duplicate a \
             live process's identity)"
        );
    }
}

// ---------------------------------------------------------------------------
// Steal-on-idle policy
// ---------------------------------------------------------------------------
//
// Before an idle scheduler parks, it samples sibling run queues through their
// `Stealer` handles. It removes candidate queue tokens from the first qualifying
// lower-priority lane and sends one `MigrateRequest` per pid. The source scheduler
// still owns the records and either packs the handoff or restores a declined
// candidate's queue token. A one-scheduler set installs no `StealState`.

/// Minimum lane length below which a source is not selected for an idle steal.
///
/// A lane must contain more than this many entries before selection. This leaves
/// shallow lanes alone and reduces immediate back-and-forth movement between
/// schedulers.
pub(crate) const STEAL_MIN_VICTIM_LEN: usize = 2;

/// The number of the owning scheduler's slots a freshly-migrated process is
/// pinned by recency and cannot be migrated again.
///
/// A just-migrated task carries a `migrated_at_slot` stamp (set by
/// `Pool::install_migrated` from the destination's slot clock). The source's grant
/// predicate refuses a `MigrateRequest` for a task whose stamp is within this
/// window of the current slot. Once moved, it gets a few slots to make progress
/// on its new home before it is eligible to move again.
pub(crate) const STEAL_COOLDOWN_SLOTS: u64 = 16;

/// The maximum number of candidate pids selected from one lane by an idle steal.
///
/// OTP steals `ceil(victim_lane_len / 2)` capped at 100 (`erl_process.c:4528`).
/// DREAM caps lower: its handoff is a record *move*, not a pointer swap, so a
/// large batch is a large inbox payload because each candidate becomes a separate
/// `MigrateRequest`. Half-the-lane capped to this bounds source-side packing work
/// and migration traffic per attempt.
pub(crate) const STEAL_BATCH_CAP: usize = 8;

// ---------------------------------------------------------------------------
// Periodic push rebalancing
// ---------------------------------------------------------------------------
//
// Idle stealing cannot initiate a pull while every sibling remains busy. At a
// fixed slot cadence, a scheduler therefore compares its sampled queue depth
// with the shortest sampled sibling and may push a bounded batch toward it. The
// source owns the records, so this path can pack and route each handoff directly.
// Cadence, a depth watermark, the migration cooldown, and a batch cap limit how
// aggressively one snapshot can redistribute work.

/// The push-rebalance cadence: a scheduler attempts a push-rebalance once every
/// this many of its own slots.
///
/// OTP runs `check_balance` every `2000 * CONTEXT_REDS` reductions
/// (`ERTS_RUNQ_CHECK_BALANCE_REDS_PER_SCHED`, `erl_process.c:63`). DREAM counts in
/// slots rather than reductions (its deterministic per-scheduler tick): each slot
/// is one process run for up to `SLOT_BUDGET` reductions, so a slot-count cadence
/// is the natural DREAM analogue of OTP's reduction cadence. Rebalancing on a
/// cadence rather than every slot bounds how often a scheduler can initiate a
/// push. Each attempt still uses only the queue-depth snapshot observed at that
/// boundary; the policy does not retain an imbalance history.
pub(crate) const REBALANCE_INTERVAL_SLOTS: u64 = 512;

/// The run-queue depth margin (own minus shortest-sibling) above which a
/// push-rebalance fires.
///
/// A push only fires when this scheduler's run-queue depth exceeds the shortest
/// sibling's by more than this watermark, so a minor sampled imbalance does not
/// trigger a push.
/// This is OTP's `check_balance` "migrate toward the run queue with the fewest"
/// arithmetic reduced to a single watermark. Set above
/// [`STEAL_MIN_VICTIM_LEN`] so the push and the pull policies do not fight over a
/// shallow queue.
pub(crate) const PUSH_IMBALANCE_WATERMARK: usize = 4;

/// The maximum number of processes a single push-rebalance pass sheds toward the
/// shortest sibling.
///
/// Mirrors [`STEAL_BATCH_CAP`]'s role for the pull direction: each pushed process
/// is a record-move handoff, so a bounded batch keeps the per-pass pack cost and
/// the inbox payload bounded. A push pass moves at most this many, then waits for
/// the next cadence tick before sampling the queue depths again.
pub(crate) const PUSH_BATCH_CAP: usize = 8;

/// Per-scheduler load-balancing state.
///
/// Installed by [`SchedulerSet`](crate::SchedulerSet) at N>1 alongside the
/// cross-scheduler outbox: sibling run-queue [`StealHandles`], inbox notifies,
/// and this scheduler's home index. A one-scheduler set does not install it.
///
/// Each scheduler owns a rotating probe cursor. Seeding it from the home index
/// staggers the initial probe positions across the set.
pub struct StealState {
    /// This scheduler's own `0`-based home index (skipped when probing siblings).
    home: usize,
    /// One [`StealHandles`] per scheduler, index = home. `stealers[home]` is this
    /// scheduler's own (never probed). Cloned `Stealer`s are `Send + Sync`.
    stealers: Vec<StealHandles>,
    /// One inbox notify per scheduler, indexed by home. Migration paths use these
    /// for an explicit wake after routing control traffic.
    notifies: Vec<Arc<tokio::sync::Notify>>,
    /// Round-robin probe offset, advanced per probe attempt. Seeded from `home`.
    probe_cursor: usize,
}

impl StealState {
    /// Build the per-scheduler steal state. `home` is this scheduler's index;
    /// `stealers` / `notifies` are the full per-scheduler vectors (index = home).
    ///
    /// Debug builds assert that both vectors have the same length and contain
    /// `home`.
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

    /// Poke a destination scheduler's inbox notify after routing migration work.
    /// An out-of-range home is ignored.
    pub fn notify_home(&self, home: usize) {
        if let Some(notify) = self.notifies.get(home) {
            notify.notify_one();
        }
    }

    /// Probe sibling positions from the rotating cursor for stealable backlog.
    ///
    /// The method examines each of the `N - 1` siblings at most once; its own
    /// home does not consume the probe budget. It stops at the first sibling
    /// with a lane over [`STEAL_MIN_VICTIM_LEN`]. Candidate selection checks
    /// `normal`, then `high`, then `max`, and takes up to half of the first
    /// qualifying lane, capped by [`STEAL_BATCH_CAP`]. Queue lengths are
    /// concurrent snapshots;
    /// `Steal::Retry` or a lane that drains during selection ends that attempt.
    ///
    /// Stealing here removes only run-queue tokens. The source scheduler still
    /// owns the process and task records and decides each request at a slot
    /// boundary. A declined request restores the candidate's source queue token
    /// through `requeue_declined_steal`; a granted request moves both records.
    ///
    /// Returns `None` when the inspected positions yield no candidates.
    pub fn probe_for_victim(&mut self) -> Option<(usize, Vec<ErlPid>)> {
        let n = self.n();
        // Bounded probe budget: inspect each sibling at most once. The cursor
        // may point at home, but skipping self must not consume sibling budget.
        let sibling_budget = n.saturating_sub(1);
        let mut siblings_probed = 0;
        while siblings_probed < sibling_budget {
            let victim = self.probe_cursor % n;
            // Advance the cursor every probe so the next idle tick starts at the
            // following sibling (round-robin, staggered per scheduler).
            self.probe_cursor = self.probe_cursor.wrapping_add(1);
            if victim == self.home {
                continue; // never steal from self.
            }
            siblings_probed += 1;
            if let Some(candidates) = select_candidates(&self.stealers[victim]) {
                return Some((victim, candidates));
            }
        }
        None
    }

    /// Select a push-rebalance target and candidate batch from current queue
    /// snapshots.
    ///
    /// The pull probe inspects sibling queues; this method compares this
    /// scheduler's sampled depth with every sibling's sampled depth and picks the
    /// first shortest sibling. It selects work only when the sampled gap exceeds
    /// [`PUSH_IMBALANCE_WATERMARK`]. These observations are advisory: owners and
    /// other stealers may change a queue between the length reads and candidate
    /// selection.
    ///
    /// The candidates are drawn from this scheduler's lower-priority lane first
    /// (`normal` -> `high` -> `max`), mirroring the steal policy: a scheduler sheds
    /// its background work, keeping its urgent lanes to run. They are selected by
    /// popping this scheduler's own steal end (the owner may use its `Stealer`; the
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
        // Only push for a sampled imbalance wider than the watermark. A
        // `saturating_sub`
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
/// [`StealHandles`]. Each `Stealer::len` reads concurrent front and back indices;
/// the sum is a point-in-time heuristic for balancing, not a stable ownership
/// count.
fn lane_depth(handles: &StealHandles) -> usize {
    handles.normal.len() + handles.high.len() + handles.max.len()
}

/// Select push-rebalance candidates from this scheduler's own lanes, preferring
/// lower priority and capping the batch at [`PUSH_BATCH_CAP`].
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

/// Pop up to [`PUSH_BATCH_CAP`] candidate pids from one lane's
/// [`Stealer`](crossbeam_deque::Stealer) for push rebalancing.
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
/// [`STEAL_BATCH_CAP`].
///
/// Lane preference is `normal` -> `high` -> `max` (lowest priority first). A
/// lane qualifies only if its sampled length exceeds
/// [`STEAL_MIN_VICTIM_LEN`]. Returns `None` when no lane yields candidates.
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
/// to `min(ceil(len/2), STEAL_BATCH_CAP)` items. This removes only run-queue
/// tokens; the source scheduler still owns the process and task records.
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

#[cfg(test)]
mod tests {
    use erly_symbols::Atom;

    use super::*;
    use crate::queue::{Priority, PriorityQueue};

    fn make_pid(id: u32) -> ErlPid {
        ErlPid::new(
            "nonode@nohost"
                .parse::<Atom>()
                .expect("static node name is valid"),
            id,
            0,
            0,
        )
    }

    fn state_with_normal_backlog(
        home: usize,
        scheduler_count: usize,
        backlog_home: usize,
    ) -> (StealState, Vec<PriorityQueue>) {
        let mut queues: Vec<_> = (0..scheduler_count)
            .map(|_| PriorityQueue::new())
            .collect();
        for id in 1..=3 {
            queues[backlog_home].enqueue(make_pid(id), Priority::Normal);
        }
        let stealers = queues.iter().map(PriorityQueue::stealers).collect();
        let notifies = (0..scheduler_count)
            .map(|_| Arc::new(tokio::sync::Notify::new()))
            .collect();
        (StealState::new(home, stealers, notifies), queues)
    }

    #[test]
    fn two_scheduler_first_probe_considers_the_only_sibling() {
        let (mut state, _queues) = state_with_normal_backlog(0, 2, 1);

        let (victim, candidates) = state
            .probe_for_victim()
            .expect("the only sibling has stealable backlog");

        assert_eq!(victim, 1);
        assert!(!candidates.is_empty());
    }

    #[test]
    fn wrapped_probe_considers_every_sibling_without_charging_self() {
        // Home 2 starts at itself, then must wrap through 3 and 0 before it
        // reaches the only busy sibling at 1.
        let (mut state, _queues) = state_with_normal_backlog(2, 4, 1);

        let (victim, candidates) = state
            .probe_for_victim()
            .expect("a full sibling probe must reach home 1 after wrapping");

        assert_eq!(victim, 1);
        assert!(!candidates.is_empty());
    }
}
