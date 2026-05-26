//! Run-queue with four BEAM-compatible priority levels.
//!
//! BEAM defines four priority levels: max, high, normal, low. At v0.2
//! only `Normal` and `High` are exercised by tests; `Max` and `Low` are
//! structurally present and semantically correct per the BEAM model.
//!
//! Each level is a FIFO queue (`VecDeque`). The dequeue path tries levels
//! in descending order: `Max` before `High`, `High` before `Normal`,
//! `Normal` before `Low`. Within a level, processes run in the order they
//! were enqueued (FIFO).
//!
//! OTP citation: `erl_process.h` -- `PRIORITY_MAX`, `PRIORITY_HIGH`,
//! `PRIORITY_NORMAL`, `PRIORITY_LOW` and the run-queue selection in
//! `erl_process.c::pick_next_process`.

use std::collections::VecDeque;

use erly_symbols::Pid as ErlPid;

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

/// A four-level priority run queue.
///
/// Holds one `VecDeque<ErlPid>` per priority level. `dequeue()` yields
/// PIDs in `Max > High > Normal > Low` order; within a level the order is
/// FIFO (the order in which `enqueue` was called).
pub struct PriorityQueue {
    max: VecDeque<ErlPid>,
    high: VecDeque<ErlPid>,
    normal: VecDeque<ErlPid>,
    low: VecDeque<ErlPid>,
}

impl PriorityQueue {
    /// Create an empty priority queue.
    pub fn new() -> Self {
        Self {
            max: VecDeque::new(),
            high: VecDeque::new(),
            normal: VecDeque::new(),
            low: VecDeque::new(),
        }
    }

    /// Enqueue `pid` at the given priority.
    pub fn enqueue(&mut self, pid: ErlPid, priority: Priority) {
        match priority {
            Priority::Max => self.max.push_back(pid),
            Priority::High => self.high.push_back(pid),
            Priority::Normal => self.normal.push_back(pid),
            Priority::Low => self.low.push_back(pid),
        }
    }

    /// Dequeue the next runnable PID, respecting priority order.
    ///
    /// Returns `None` if all queues are empty.
    pub fn dequeue(&mut self) -> Option<ErlPid> {
        if let Some(pid) = self.max.pop_front() {
            return Some(pid);
        }
        if let Some(pid) = self.high.pop_front() {
            return Some(pid);
        }
        if let Some(pid) = self.normal.pop_front() {
            return Some(pid);
        }
        self.low.pop_front()
    }

    /// Total number of entries across all priority levels.
    #[allow(dead_code)] // used in unit tests
    pub fn len(&self) -> usize {
        self.max.len() + self.high.len() + self.normal.len() + self.low.len()
    }

    /// Returns `true` if all queues are empty.
    #[allow(dead_code)] // used in unit tests
    pub fn is_empty(&self) -> bool {
        self.max.is_empty() && self.high.is_empty() && self.normal.is_empty() && self.low.is_empty()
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
}
