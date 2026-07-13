//! Run-queue with four BEAM-compatible priority levels.
//!
//! BEAM defines four priority levels: max, high, normal, low. `Max` and
//! `High` are strict-priority: they always run before lower levels, in
//! both C BEAM and DREAM (`erl_process.c::pick_next_process` dequeues
//! `MAX_BIT`/`HIGH_BIT` without a fairness check). `Normal` and `Low`
//! share a single physical queue with a 1:8 fairness ratio.
//!
//! ## Normal/Low fairness (`check_requeue_process`)
//!
//! C BEAM places low-priority processes in the `PRIORITY_NORMAL` run
//! queue with `schedule_count = RESCHEDULE_LOW` (8); normal-priority
//! processes get `schedule_count = 1` (`erl_process.c:3953-3971`,
//! `enqueue_process`). When the scheduler picks from that queue,
//! `check_requeue_process` (`erl_process.c:4039-4054`) decrements the
//! front process's count; if it is still `> 0` and another process waits
//! behind it, the front rotates to the back and the scheduler retries.
//! A normal process (count 1) therefore runs on its first visit; a low
//! process runs only every ~8th time it reaches the front -- unless it is
//! the sole process in the queue, in which case it runs immediately
//! (`p == rpq->last`). This guarantees low processes are not starved by a
//! steady stream of normal-priority work.
//!
//! DREAM mirrors this: `max` and `high` are separate strict FIFO queues;
//! `normal` is a single FIFO carrying `(pid, schedule_count)` for both
//! normal- and low-priority processes.
//!
//! OTP citation: `erl_process.h:373` (`RESCHEDULE_LOW 8`),
//! `erl_process.h:1071` (`byte schedule_count`),
//! `erl_process.c:3953-3971` (`enqueue_process`),
//! `erl_process.c:4039-4054` (`check_requeue_process`).

use crossbeam_deque::{Stealer, Worker};

use erly_symbols::Pid as ErlPid;

/// Reschedule count for a low-priority process sharing the normal queue.
///
/// Mirrors `RESCHEDULE_LOW` (`erl_process.h:373`): a low process runs once
/// per 8 times it reaches the front of the normal/low queue.
const RESCHEDULE_LOW: u8 = 8;

// ---------------------------------------------------------------------------
// Priority
// ---------------------------------------------------------------------------

/// The BEAM-compatible four-level process priority.
///
/// Levels are ordered from highest to lowest: `Max > High > Normal > Low`.
/// At v0.2 only `Normal` and `High` are exercised; all four are defined for
/// API completeness.
///
/// OTP citation: `erl_process.h` lines for `PRIORITY_MAX`, `PRIORITY_HIGH`,
/// `PRIORITY_NORMAL`, `PRIORITY_LOW`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Maximum priority. Runs before all others. OTP: `PRIORITY_MAX`.
    Max,
    /// High priority. OTP: `PRIORITY_HIGH`.
    High,
    /// Normal priority (default). OTP: `PRIORITY_NORMAL`.
    Normal,
    /// Low priority. OTP: `PRIORITY_LOW`.
    Low,
}

impl Priority {
    /// Map a `dreamvm_process::ProcessPriority` to the scheduler's `Priority`.
    ///
    /// Used when a process's flag-priority should influence its run-queue
    /// placement.
    pub fn from_process_priority(p: dreamvm_process::ProcessPriority) -> Self {
        match p {
            dreamvm_process::ProcessPriority::Max => Priority::Max,
            dreamvm_process::ProcessPriority::High => Priority::High,
            dreamvm_process::ProcessPriority::Normal => Priority::Normal,
            dreamvm_process::ProcessPriority::Low => Priority::Low,
        }
    }
}

// ---------------------------------------------------------------------------
// Steal handles (multi-scheduler R3, dormant until R6)
// ---------------------------------------------------------------------------

/// The steal-end handles for one scheduler's run queue, one `Stealer` per
/// priority level.
///
/// A `Stealer` is `Send + Sync + Clone` (the steal end of a Chase-Lev deque).
/// At N=1 nothing steals -- the handles are created and held by the owning
/// `PriorityQueue` and cloned out via [`PriorityQueue::stealers`], but never
/// consulted. At R6 sibling schedulers clone these to pull work from an idle
/// scheduler's queue (steal-on-idle).
///
/// **Priority-aware stealing (R6 policy, not yet wired).** A thief should
/// prefer the victim's lower-priority work: steal `normal` before `high`
/// before `max`, so the victim keeps its urgent processes. The per-level
/// `Stealer`s here make that policy expressible; the policy itself lands at R6.
#[derive(Clone)]
pub struct StealHandles {
    /// Steal end of the `Max` lane.
    pub max: Stealer<ErlPid>,
    /// Steal end of the `High` lane.
    pub high: Stealer<ErlPid>,
    /// Steal end of the merged `Normal`/`Low` lane. The stolen item carries
    /// its `schedule_count`; a thief enqueues it on its own `normal` lane.
    pub normal: Stealer<(ErlPid, u8)>,
}

// ---------------------------------------------------------------------------
// PriorityQueue
// ---------------------------------------------------------------------------

/// A four-level priority run queue with BEAM's Normal/Low fairness.
///
/// `max` and `high` are strict FIFO queues, dequeued before anything
/// lower. `normal` is a single FIFO carrying both normal- and
/// low-priority PIDs together with their `schedule_count`, implementing
/// C BEAM's 1:8 fairness ratio (see the module doc).
///
/// ## Backing store (multi-scheduler R3)
///
/// Each level is backed by a `crossbeam_deque::Worker` (a Chase-Lev
/// work-stealing deque) rather than a `VecDeque`. Each `Worker` is created
/// `new_fifo`, which gives the **owner** exactly the `VecDeque` semantics this
/// queue relied on: `Worker::push` appends to the back (= `push_back`) and the
/// owner's `Worker::pop` takes from the front (= `pop_front`). The fairness
/// rotation is `pop` followed by `push` (the front entry moves to the back),
/// identical to the prior `pop_front` + `push_back`. So owner-side dequeue
/// order is byte-identical to the `VecDeque` implementation at N=1.
///
/// Two owner-side operations a Chase-Lev `Worker` cannot express natively --
/// front-insertion (`enqueue_front`) and mid-queue removal (`remove_by_pid`)
/// -- are implemented by draining the lane into a scratch `Vec` on the owner's
/// end, rewriting it, and re-pushing in order. Both are off the hot scheduling
/// path (spawn-intent drain and process exit respectively), so the O(n)
/// rebuild is acceptable, and it preserves exact ordering. The steal end never
/// observes a partial rebuild because all of it runs under the owning
/// scheduler's `&mut self`.
///
/// The per-level `Stealer` handles are held alongside the `Worker`s and
/// exposed via [`stealers`](PriorityQueue::stealers) for R6's steal-on-idle.
/// They are dormant at N=1 (created, held, never consulted).
pub struct PriorityQueue {
    max: Worker<ErlPid>,
    high: Worker<ErlPid>,
    /// Merged normal/low queue: `(pid, schedule_count)`. Normal processes
    /// enter with count 1, low processes with `RESCHEDULE_LOW`.
    normal: Worker<(ErlPid, u8)>,
    /// The steal ends of the three lanes, cloned out at R6 for sibling
    /// schedulers. Dormant at N=1.
    stealers: StealHandles,
}

impl PriorityQueue {
    /// Create an empty priority queue.
    pub fn new() -> Self {
        let max = Worker::new_fifo();
        let high = Worker::new_fifo();
        let normal = Worker::new_fifo();
        let stealers = StealHandles {
            max: max.stealer(),
            high: high.stealer(),
            normal: normal.stealer(),
        };
        Self {
            max,
            high,
            normal,
            stealers,
        }
    }

    /// Clone the per-level steal handles for this scheduler's run queue.
    ///
    /// Multi-scheduler R3: at N=1 nothing steals, so this is unused in
    /// production; R6 hands a sibling these handles for steal-on-idle. Each
    /// returned `Stealer` is `Send + Sync + Clone`.
    pub fn stealers(&self) -> StealHandles {
        self.stealers.clone()
    }

    /// Enqueue `pid` at the given priority.
    ///
    /// Normal- and low-priority processes share the `normal` queue; the
    /// low process carries `schedule_count = RESCHEDULE_LOW` so the
    /// fairness rotation in `dequeue` runs it roughly every 8th turn.
    pub fn enqueue(&mut self, pid: ErlPid, priority: Priority) {
        match priority {
            Priority::Max => self.max.push(pid),
            Priority::High => self.high.push(pid),
            Priority::Normal => self.normal.push((pid, 1)),
            Priority::Low => self.normal.push((pid, RESCHEDULE_LOW)),
        }
    }

    /// Enqueue `pid` at the **front** of its priority sub-queue.
    ///
    /// Semantics are identical to [`Self::enqueue`] except the PID is inserted at
    /// the front rather than the back of its priority sub-queue.  Used by
    /// `drain_spawn_intents` to give newly spawned processes priority over
    /// processes that were already runnable when the spawn was drained.
    ///
    /// OTP compatibility: on C BEAM a newly spawned process is placed on the
    /// run queue of its chosen scheduler thread and can begin executing
    /// immediately, before any single-threaded observer has a chance to
    /// call `whereis` on the name the child registers during `gen:register_name`.
    /// DREAM is single-threaded, so without this front-insertion a third
    /// process already on the run queue would run BEFORE the child's first
    /// slot, observing a missing name that has not yet been registered.
    /// Front-insertion closes that window: the child's first slot runs before
    /// any process that was already queued at the same priority, matching the
    /// effective OTP ordering.
    ///
    /// The Low-priority case uses `schedule_count = 1` (not `RESCHEDULE_LOW`)
    /// so the newly spawned low process is not immediately rotated away; it
    /// runs on its next turn at the front of the queue.
    pub fn enqueue_front(&mut self, pid: ErlPid, priority: Priority) {
        match priority {
            Priority::Max => push_front(&self.max, pid),
            Priority::High => push_front(&self.high, pid),
            // Both Normal and Low front-enqueue with schedule_count 1 (see the
            // doc-comment): a freshly spawned process runs on its next turn at
            // the front rather than being rotated away.
            Priority::Normal | Priority::Low => push_front(&self.normal, (pid, 1)),
        }
    }

    /// Dequeue the next runnable PID, respecting priority order and the
    /// Normal/Low fairness ratio.
    ///
    /// `Max` and `High` are strict: they are returned before any
    /// normal/low process. For the merged normal/low queue this follows
    /// C BEAM's `check_requeue_process` (`erl_process.c:4039-4054`):
    /// decrement the front process's `schedule_count`; if it is still
    /// `> 0` and another process waits behind it, rotate the front to the
    /// back and retry; otherwise dequeue and run it. A lone process in the
    /// queue always runs (the `p == rpq->last` short-circuit) so a single
    /// low process is never stuck.
    ///
    /// Returns `None` if all queues are empty.
    pub fn dequeue(&mut self) -> Option<ErlPid> {
        if let Some(pid) = self.max.pop() {
            return Some(pid);
        }
        if let Some(pid) = self.high.pop() {
            return Some(pid);
        }
        // Normal/Low fairness rotation. At most `normal.len()` rotations
        // happen before a process runs: a lone process runs immediately,
        // and any process whose count reaches 0 runs. The loop therefore
        // always terminates.
        //
        // A `Worker` has no peek; we `pop` the front to inspect it, then
        // either return it or `push` it back (rotate). For the owner this is
        // exactly the prior `pop_front` + (decrement) + optional `push_back`:
        // the only change is that the count check happens on the owned value
        // rather than via `front_mut`, and `more_behind` is read *after* the
        // pop (remaining `len > 0`) instead of *before* (`len > 1`) -- an
        // equivalent test.
        loop {
            let (pid, count) = self.normal.pop()?;
            let count = count.saturating_sub(1);
            let still_scheduled = count > 0;
            // `p != rpq->last`: another process waits behind the one we popped.
            let more_behind = !self.normal.is_empty();
            if still_scheduled && more_behind {
                // Rotate the decremented entry to the back and retry.
                self.normal.push((pid, count));
                continue;
            }
            return Some(pid);
        }
    }

    /// Remove all entries for `pid` from every priority sub-queue.
    ///
    /// Returns `true` if at least one entry was found and removed.
    ///
    /// Used by `Pool::remove_task` to scrub the run queue when a process exits,
    /// eliminating ghost-pid entries that would otherwise linger until the
    /// scheduler's skip-loop consumed them.  The skip-loop (in
    /// `Scheduler::run_one`) remains as a defensive fallback for any entry that
    /// races past this scrub (e.g. a `wake` that arrives after `remove_task`
    /// but before the slot runs), but under normal operation the queue is clean
    /// after this call.
    ///
    /// Complexity: O(n) where n is the total queue depth.  That is acceptable
    /// here because `remove_task` is called at process exit, not on the hot
    /// scheduling path, and ghost entries are uncommon (they arise only from
    /// multi-signal races at the boundary of concurrent exit + wakeup).
    pub fn remove_by_pid(&mut self, pid: &ErlPid) -> bool {
        let before = self.max.len() + self.high.len() + self.normal.len();
        retain(&self.max, |p| p != pid);
        retain(&self.high, |p| p != pid);
        retain(&self.normal, |(p, _)| p != pid);
        let after = self.max.len() + self.high.len() + self.normal.len();
        before != after
    }

    /// Total number of entries across all priority levels.
    #[allow(dead_code)] // used in unit tests
    pub fn len(&self) -> usize {
        self.max.len() + self.high.len() + self.normal.len()
    }

    /// Returns `true` if all queues are empty.
    #[allow(dead_code)] // used in unit tests
    pub fn is_empty(&self) -> bool {
        self.max.is_empty() && self.high.is_empty() && self.normal.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Owner-side Worker helpers
// ---------------------------------------------------------------------------
//
// `crossbeam_deque::Worker` (Chase-Lev) only exposes owner `push` (to the
// back) and `pop` (from the front, in `new_fifo` flavor). Two operations the
// run queue needs -- front-insertion and predicate-removal -- are not
// expressible directly, so they are implemented by draining the lane into a
// scratch `Vec` (owner end, front-to-back order), rewriting it, and re-pushing
// in the same order. Both callers (`enqueue_front` for spawn-intent drain,
// `retain` for process-exit scrub) are off the hot scheduling path, so the
// O(n) rebuild is acceptable, and the order is preserved exactly. All of this
// runs under the owning scheduler's `&mut self`, so the steal end never sees a
// partial rebuild.

/// Drain a `Worker` into a `Vec` in owner-dequeue order (front first).
fn drain_to_vec<T>(w: &Worker<T>) -> Vec<T> {
    let mut out = Vec::with_capacity(w.len());
    while let Some(item) = w.pop() {
        out.push(item);
    }
    out
}

/// Insert `item` at the front of `w` (ahead of every entry already present),
/// preserving the relative order of the existing entries.
fn push_front<T>(w: &Worker<T>, item: T) {
    let existing = drain_to_vec(w);
    w.push(item);
    for e in existing {
        w.push(e);
    }
}

/// Retain only the entries of `w` for which `keep` returns `true`, preserving
/// the relative order of the survivors.
fn retain<T, F: Fn(&T) -> bool>(w: &Worker<T>, keep: F) {
    let all = drain_to_vec(w);
    for e in all {
        if keep(&e) {
            w.push(e);
        }
    }
}

impl Default for PriorityQueue {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn make_pid(id: u32) -> ErlPid {
        let node = "nonode@nohost"
            .parse::<Atom>()
            .expect("static node name is valid");
        ErlPid::new(node, id, 0, 0)
    }

    #[test]
    fn empty_queue_dequeues_none() {
        let mut q = PriorityQueue::new();
        assert!(q.dequeue().is_none());
    }

    #[test]
    fn single_enqueue_dequeues_same_pid() {
        let mut q = PriorityQueue::new();
        let pid = make_pid(1);
        q.enqueue(pid.clone(), Priority::Normal);
        assert_eq!(q.dequeue(), Some(pid));
        assert!(q.dequeue().is_none());
    }

    #[test]
    fn fifo_within_same_priority() {
        let mut q = PriorityQueue::new();
        let p1 = make_pid(1);
        let p2 = make_pid(2);
        let p3 = make_pid(3);
        q.enqueue(p1.clone(), Priority::Normal);
        q.enqueue(p2.clone(), Priority::Normal);
        q.enqueue(p3.clone(), Priority::Normal);
        assert_eq!(q.dequeue(), Some(p1), "first in, first out");
        assert_eq!(q.dequeue(), Some(p2));
        assert_eq!(q.dequeue(), Some(p3));
    }

    #[test]
    fn high_priority_before_normal() {
        let mut q = PriorityQueue::new();
        let normal_pid = make_pid(1);
        let high_pid = make_pid(2);
        q.enqueue(normal_pid.clone(), Priority::Normal);
        q.enqueue(high_pid.clone(), Priority::High);
        // High runs first even though Normal was enqueued first.
        assert_eq!(q.dequeue(), Some(high_pid), "high before normal");
        assert_eq!(q.dequeue(), Some(normal_pid));
    }

    #[test]
    fn max_priority_before_high_and_normal() {
        let mut q = PriorityQueue::new();
        let low_pid = make_pid(1);
        let normal_pid = make_pid(2);
        let high_pid = make_pid(3);
        let max_pid = make_pid(4);
        q.enqueue(low_pid.clone(), Priority::Low);
        q.enqueue(normal_pid.clone(), Priority::Normal);
        q.enqueue(high_pid.clone(), Priority::High);
        q.enqueue(max_pid.clone(), Priority::Max);

        assert_eq!(q.dequeue(), Some(max_pid), "max before all");
        assert_eq!(q.dequeue(), Some(high_pid), "high before normal/low");
        assert_eq!(q.dequeue(), Some(normal_pid), "normal before low");
        assert_eq!(q.dequeue(), Some(low_pid));
    }

    #[test]
    fn len_tracks_total_count() {
        let mut q = PriorityQueue::new();
        assert_eq!(q.len(), 0);
        q.enqueue(make_pid(1), Priority::Normal);
        q.enqueue(make_pid(2), Priority::High);
        assert_eq!(q.len(), 2);
        q.dequeue();
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn is_empty_reflects_state() {
        let mut q = PriorityQueue::new();
        assert!(q.is_empty());
        q.enqueue(make_pid(1), Priority::Low);
        assert!(!q.is_empty());
        q.dequeue();
        assert!(q.is_empty());
    }

    // -----------------------------------------------------------------------
    // Normal/Low fairness ratio (erl_process.c check_requeue_process)
    // -----------------------------------------------------------------------

    /// A low-priority process is NOT starved while a normal-priority process
    /// keeps re-entering the queue. C BEAM's 1:8 ratio runs the low process
    /// roughly every 8th time it reaches the front. Strict-drain (the old
    /// behaviour) would never run the low process while any normal one is
    /// runnable.
    #[test]
    fn low_priority_not_starved_under_sustained_normal_load() {
        let mut q = PriorityQueue::new();
        let low = make_pid(1);
        // A normal process that "keeps running" is modelled by re-enqueueing
        // a fresh normal PID every time we run one. Drive until the low PID
        // is dequeued; cap iterations so a starvation regression fails fast.
        q.enqueue(low.clone(), Priority::Low);
        let mut ran_low = false;
        for round in 0..64 {
            // Keep a normal process waiting behind the low one.
            q.enqueue(make_pid(1000 + round), Priority::Normal);
            let next = q.dequeue().expect("queue is non-empty");
            if next == low {
                ran_low = true;
                break;
            }
        }
        assert!(
            ran_low,
            "low-priority process must run within a bounded number of rounds; \
             strict drain would starve it forever"
        );
    }

    /// Within the merged normal/low queue, a normal process at the front
    /// runs immediately (schedule_count 1), even when a low process was
    /// enqueued ahead of it.
    #[test]
    fn normal_runs_before_low_when_both_present() {
        let mut q = PriorityQueue::new();
        let low = make_pid(1);
        let normal = make_pid(2);
        q.enqueue(low.clone(), Priority::Low);
        q.enqueue(normal.clone(), Priority::Normal);
        assert_eq!(
            q.dequeue(),
            Some(normal),
            "normal (count 1) runs before low (count 8) when both are queued"
        );
    }

    /// A lone low-priority process runs immediately -- the `p == rpq->last`
    /// short-circuit prevents an isolated low process from being stuck.
    #[test]
    fn lone_low_priority_process_runs_immediately() {
        let mut q = PriorityQueue::new();
        let low = make_pid(1);
        q.enqueue(low.clone(), Priority::Low);
        assert_eq!(
            q.dequeue(),
            Some(low),
            "a low process alone in the queue must run on the first dequeue"
        );
    }

    // -----------------------------------------------------------------------
    // remove_by_pid: run-queue scrubbing at remove_task time
    // -----------------------------------------------------------------------

    /// Enqueue three Normal pids, remove the middle one, then drain the queue
    /// and assert that the removed pid is absent and the remaining two come
    /// out in FIFO order.
    #[test]
    fn remove_by_pid_scrubs_middle_entry() {
        let mut q = PriorityQueue::new();
        let p1 = make_pid(1);
        let p2 = make_pid(2);
        let p3 = make_pid(3);
        q.enqueue(p1.clone(), Priority::Normal);
        q.enqueue(p2.clone(), Priority::Normal);
        q.enqueue(p3.clone(), Priority::Normal);

        let found = q.remove_by_pid(&p2);
        assert!(
            found,
            "remove_by_pid must return true when the pid was present"
        );

        assert_eq!(q.len(), 2);
        assert_eq!(
            q.dequeue(),
            Some(p1),
            "p1 should be first after p2 is removed"
        );
        assert_eq!(
            q.dequeue(),
            Some(p3),
            "p3 should be second after p2 is removed"
        );
        assert!(q.dequeue().is_none(), "queue must be empty after draining");
    }

    /// Removing a pid that was never enqueued returns false and leaves the
    /// queue unchanged.
    #[test]
    fn remove_by_pid_absent_returns_false() {
        let mut q = PriorityQueue::new();
        let p1 = make_pid(1);
        let ghost = make_pid(99);
        q.enqueue(p1.clone(), Priority::Normal);

        let found = q.remove_by_pid(&ghost);
        assert!(!found, "remove_by_pid must return false for an absent pid");
        assert_eq!(q.len(), 1, "queue must be unchanged after a no-op remove");
        assert_eq!(q.dequeue(), Some(p1));
    }

    /// remove_by_pid works across all three sub-queues: a pid sitting in
    /// the `max` or `high` lane is also scrubbed.
    #[test]
    fn remove_by_pid_works_across_priority_lanes() {
        let mut q = PriorityQueue::new();
        let low = make_pid(1);
        let high = make_pid(2);
        let max = make_pid(3);
        q.enqueue(low.clone(), Priority::Low);
        q.enqueue(high.clone(), Priority::High);
        q.enqueue(max.clone(), Priority::Max);

        assert!(q.remove_by_pid(&high));
        assert!(q.remove_by_pid(&max));

        // Only the low pid should remain.
        assert_eq!(q.len(), 1);
        assert_eq!(q.dequeue(), Some(low));
    }

    // -----------------------------------------------------------------------
    // enqueue_front: spawn-intent child precedes already-runnable process
    // -----------------------------------------------------------------------

    /// `enqueue_front` places a pid at the front of its priority sub-queue so
    /// it dequeues before any process that was already queued at the same
    /// priority.
    ///
    /// This is the core property exploited by `drain_spawn_intents` to close
    /// the scheduler ordering gap: a child spawned via spawn_intent must run
    /// before any process that was already runnable when the intent was drained.
    /// Without front-insertion, an already-queued observer (Bandit) could call
    /// `whereis(shard_name)` before the child's first slot runs `register/2`.
    #[test]
    fn enqueue_front_places_pid_ahead_of_existing_normal_entry() {
        let mut q = PriorityQueue::new();
        let existing = make_pid(1); // was already in the queue
        let child = make_pid(2); // freshly spawned via drain_spawn_intents

        q.enqueue(existing.clone(), Priority::Normal);
        // Child arrives via enqueue_front -- simulates drain_spawn_intents.
        q.enqueue_front(child.clone(), Priority::Normal);

        assert_eq!(
            q.dequeue(),
            Some(child),
            "enqueue_front child must dequeue before the already-queued process"
        );
        assert_eq!(
            q.dequeue(),
            Some(existing),
            "existing process dequeues second"
        );
    }

    /// Multiple children enqueued via `enqueue_front` are ordered LIFO within
    /// themselves (last front-enqueue dequeues first) but all precede any
    /// process that was in the queue before the first front-enqueue.
    #[test]
    fn enqueue_front_multiple_children_precede_existing_entry() {
        let mut q = PriorityQueue::new();
        let existing = make_pid(1);
        let child_a = make_pid(2); // drained first
        let child_b = make_pid(3); // drained second

        q.enqueue(existing.clone(), Priority::Normal);
        q.enqueue_front(child_a.clone(), Priority::Normal);
        q.enqueue_front(child_b.clone(), Priority::Normal);

        // child_b was pushed to front last, so it is at the very front.
        assert_eq!(
            q.dequeue(),
            Some(child_b),
            "last front-enqueue is first out"
        );
        assert_eq!(q.dequeue(), Some(child_a));
        assert_eq!(
            q.dequeue(),
            Some(existing),
            "existing process comes after all front-enqueued children"
        );
    }

    /// `enqueue_front` on `High` priority places the pid at the front of the
    /// high sub-queue, before any high-priority process already there.
    #[test]
    fn enqueue_front_works_for_high_priority() {
        let mut q = PriorityQueue::new();
        let existing_high = make_pid(1);
        let child_high = make_pid(2);

        q.enqueue(existing_high.clone(), Priority::High);
        q.enqueue_front(child_high.clone(), Priority::High);

        assert_eq!(q.dequeue(), Some(child_high));
        assert_eq!(q.dequeue(), Some(existing_high));
    }

    // -----------------------------------------------------------------------
    // Backing-store swap (multi-scheduler R3): owner-side order equivalence
    // and the Worker/Stealer integration (steal end dormant at N=1).
    // -----------------------------------------------------------------------

    /// The `Worker::new_fifo` backing must reproduce the exact owner-dequeue
    /// order the prior `VecDeque` (push_back / pop_front) produced after a
    /// fairness rotation: a low process (count 8) sitting in front of a normal
    /// process (count 1) is rotated to the back so the normal runs first, then
    /// the low process runs on a later visit. This pins the FIFO choice -- a
    /// `new_lifo` backing would invert it and fail here.
    #[test]
    fn fifo_backing_preserves_rotation_order_low_behind_normal() {
        let mut q = PriorityQueue::new();
        let low = make_pid(1);
        let normal = make_pid(2);
        // Low enqueued first (front of the merged lane); normal behind it.
        q.enqueue(low.clone(), Priority::Low);
        q.enqueue(normal.clone(), Priority::Normal);

        // The low entry (count 8) rotates to the back; normal (count 1) runs.
        assert_eq!(q.dequeue(), Some(normal), "normal runs before rotated low");
        // Now low is alone; the `p == rpq->last` short-circuit runs it.
        assert_eq!(q.dequeue(), Some(low), "lone low runs next");
        assert!(q.dequeue().is_none());
    }

    /// `remove_by_pid` (a `retain` over a `Worker` via owner drain/rebuild)
    /// preserves the relative order of the survivors -- the same guarantee the
    /// prior `VecDeque::retain` gave. Three normal pids, remove the first and
    /// last, the middle survivor stays put.
    #[test]
    fn remove_by_pid_preserves_survivor_order_on_worker_backing() {
        let mut q = PriorityQueue::new();
        let p1 = make_pid(1);
        let p2 = make_pid(2);
        let p3 = make_pid(3);
        let p4 = make_pid(4);
        q.enqueue(p1.clone(), Priority::Normal);
        q.enqueue(p2.clone(), Priority::Normal);
        q.enqueue(p3.clone(), Priority::Normal);
        q.enqueue(p4.clone(), Priority::Normal);

        assert!(q.remove_by_pid(&p1));
        assert!(q.remove_by_pid(&p4));

        assert_eq!(q.dequeue(), Some(p2), "p2 keeps its place after rebuild");
        assert_eq!(q.dequeue(), Some(p3), "p3 keeps its place after rebuild");
        assert!(q.dequeue().is_none());
    }

    /// The per-level `Stealer` handles are clonable and `Send`/`Sync` (so R6
    /// can hand them to sibling threads), and -- being dormant at N=1 -- their
    /// presence does not perturb the owner's dequeue order. This asserts the
    /// handles exist and that holding them changes nothing for the owner.
    #[test]
    fn stealers_are_dormant_and_do_not_disturb_owner_order() {
        let mut q = PriorityQueue::new();
        let handles = q.stealers();
        // The handles are Send + Sync (compile-time witness for R6 threads).
        fn assert_send_sync<T: Send + Sync>(_: &T) {}
        assert_send_sync(&handles);
        let _cloned = handles.clone();

        let p1 = make_pid(1);
        let p2 = make_pid(2);
        q.enqueue(p1.clone(), Priority::Normal);
        q.enqueue(p2.clone(), Priority::Normal);
        // Owner order is FIFO, unchanged by the live (but unconsulted) handles.
        assert_eq!(q.dequeue(), Some(p1));
        assert_eq!(q.dequeue(), Some(p2));
    }

    /// Work-stealing deque integration (the R6 seam, exercised here with real
    /// threads since `dreamvm-sched` cannot build under `--cfg loom` -- it
    /// transitively depends on `tokio::net`, which is `#![cfg(not(loom))]`;
    /// crossbeam-deque ships its own loom suite for the deque internals). The
    /// owner pops from one end while a thief steals from the other; assert
    /// every pushed pid is observed exactly once across both, with no loss and
    /// no duplication, over many runs to shake out interleavings.
    #[test]
    fn worker_steal_vs_pop_loses_nothing_and_duplicates_nothing() {
        use std::collections::HashSet;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        const N: u32 = 2000;
        for _ in 0..16 {
            let mut q = PriorityQueue::new();
            for id in 0..N {
                q.enqueue(make_pid(id), Priority::Normal);
            }
            // The thief uses the cloned steal end of the normal lane.
            let thief_stealer = q.stealers().normal;
            let stop = Arc::new(AtomicBool::new(false));
            let stop_t = Arc::clone(&stop);

            let thief = std::thread::spawn(move || {
                let mut stolen: Vec<u32> = Vec::new();
                while !stop_t.load(Ordering::Relaxed) {
                    if let crossbeam_deque::Steal::Success((pid, _count)) = thief_stealer.steal() {
                        stolen.push(pid.id());
                    }
                }
                // Final drain after the owner signals done.
                while let crossbeam_deque::Steal::Success((pid, _count)) = thief_stealer.steal() {
                    stolen.push(pid.id());
                }
                stolen
            });

            // Owner drains via the fairness dequeue path.
            let mut popped: Vec<u32> = Vec::new();
            while let Some(pid) = q.dequeue() {
                popped.push(pid.id());
            }
            stop.store(true, Ordering::Relaxed);
            let stolen = thief.join().expect("thief thread panics");

            let mut seen: HashSet<u32> = HashSet::new();
            for id in popped.iter().chain(stolen.iter()) {
                assert!(seen.insert(*id), "pid {id} observed twice (duplication)");
            }
            assert_eq!(
                seen.len(),
                N as usize,
                "every pushed pid must be observed exactly once (no loss)"
            );
        }
    }
}
