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

use std::collections::VecDeque;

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
// PriorityQueue
// ---------------------------------------------------------------------------

/// A four-level priority run queue with BEAM's Normal/Low fairness.
///
/// `max` and `high` are strict FIFO queues, dequeued before anything
/// lower. `normal` is a single FIFO carrying both normal- and
/// low-priority PIDs together with their `schedule_count`, implementing
/// C BEAM's 1:8 fairness ratio (see the module doc).
pub struct PriorityQueue {
    max: VecDeque<ErlPid>,
    high: VecDeque<ErlPid>,
    /// Merged normal/low queue: `(pid, schedule_count)`. Normal processes
    /// enter with count 1, low processes with `RESCHEDULE_LOW`.
    normal: VecDeque<(ErlPid, u8)>,
}

impl PriorityQueue {
    /// Create an empty priority queue.
    pub fn new() -> Self {
        Self {
            max: VecDeque::new(),
            high: VecDeque::new(),
            normal: VecDeque::new(),
        }
    }

    /// Enqueue `pid` at the given priority.
    ///
    /// Normal- and low-priority processes share the `normal` queue; the
    /// low process carries `schedule_count = RESCHEDULE_LOW` so the
    /// fairness rotation in `dequeue` runs it roughly every 8th turn.
    pub fn enqueue(&mut self, pid: ErlPid, priority: Priority) {
        match priority {
            Priority::Max => self.max.push_back(pid),
            Priority::High => self.high.push_back(pid),
            Priority::Normal => self.normal.push_back((pid, 1)),
            Priority::Low => self.normal.push_back((pid, RESCHEDULE_LOW)),
        }
    }

    /// Enqueue `pid` at the **front** of its priority sub-queue.
    ///
    /// Semantics are identical to [`enqueue`] except the PID is inserted at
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
            Priority::Max => self.max.push_front(pid),
            Priority::High => self.high.push_front(pid),
            Priority::Normal => self.normal.push_front((pid, 1)),
            Priority::Low => self.normal.push_front((pid, 1)),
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
        if let Some(pid) = self.max.pop_front() {
            return Some(pid);
        }
        if let Some(pid) = self.high.pop_front() {
            return Some(pid);
        }
        // Normal/Low fairness rotation. At most `normal.len()` rotations
        // happen before a process runs: a lone process runs immediately,
        // and any process whose count reaches 0 runs. The loop therefore
        // always terminates.
        loop {
            let (_, count) = self.normal.front_mut()?;
            *count = count.saturating_sub(1);
            let still_scheduled = *count > 0;
            // `p != rpq->last`: another process waits behind the front.
            let more_behind = self.normal.len() > 1;
            if still_scheduled && more_behind {
                // Rotate the front to the back and retry.
                let entry = self.normal.pop_front().expect("front exists");
                self.normal.push_back(entry);
                continue;
            }
            return self.normal.pop_front().map(|(pid, _)| pid);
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
        self.max.retain(|p| p != pid);
        self.high.retain(|p| p != pid);
        self.normal.retain(|(p, _)| p != pid);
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
}
