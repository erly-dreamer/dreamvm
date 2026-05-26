//! Restart strategy and intensity tracking for [`SupervisorHost`][crate::SupervisorHost].

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The restart strategy for a [`SupervisorHost`][crate::SupervisorHost].
///
/// Maps to OTP `supervisor:strategy()`:
/// `one_for_one | one_for_all | rest_for_one | simple_one_for_one`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartStrategy {
    /// Restart only the child that failed.
    ///
    /// Other children are left running.
    OneForOne,
    /// When one child fails, stop all other children and restart all.
    ///
    /// Children are stopped and restarted in reverse-then-forward insertion
    /// order, matching OTP's `one_for_all` strategy.
    OneForAll,
    /// When a child fails, stop all children defined after it (in insertion
    /// order) and restart them together with the failed child.
    ///
    /// Children defined before the failed child are left running.
    RestForOne,
    /// All children are started dynamically from a single shared spec.
    ///
    /// Each failed child is restarted independently (like `one_for_one`).
    /// Children are added via
    /// [`SupervisorHost::start_dynamic_child`][crate::SupervisorHost::start_dynamic_child]
    /// rather than [`SupervisorHost::start_child`][crate::SupervisorHost::start_child].
    SimpleOneForOne,
}

/// Sliding-window restart intensity tracker.
///
/// Mirrors OTP `supervisor`'s intensity / period parameters.
#[derive(Debug)]
pub(crate) struct IntensityTracker {
    max_restarts: u32,
    window: Duration,
    history: VecDeque<Instant>,
}

impl IntensityTracker {
    pub(crate) fn new(max_restarts: u32, max_seconds: u64) -> Self {
        Self {
            max_restarts,
            window: Duration::from_secs(max_seconds),
            history: VecDeque::new(),
        }
    }

    /// Record a restart and return whether intensity has been exceeded.
    pub(crate) fn record_restart(&mut self) -> bool {
        let now = Instant::now();
        while let Some(&oldest) = self.history.front() {
            if now.duration_since(oldest) > self.window {
                self.history.pop_front();
            } else {
                break;
            }
        }
        self.history.push_back(now);
        self.history.len() as u32 > self.max_restarts
    }

    pub(crate) fn max_restarts(&self) -> u32 {
        self.max_restarts
    }

    pub(crate) fn max_seconds(&self) -> u64 {
        self.window.as_secs()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intensity_not_exceeded_within_limit() {
        let mut tracker = IntensityTracker::new(3, 60);
        assert!(!tracker.record_restart());
        assert!(!tracker.record_restart());
        assert!(!tracker.record_restart());
        assert!(tracker.record_restart());
    }

    #[test]
    fn intensity_exceeded_on_n_plus_one() {
        let mut tracker = IntensityTracker::new(2, 60);
        assert!(!tracker.record_restart());
        assert!(!tracker.record_restart());
        assert!(tracker.record_restart());
    }

    #[test]
    fn intensity_tracker_accessors() {
        let tracker = IntensityTracker::new(5, 10);
        assert_eq!(tracker.max_restarts(), 5);
        assert_eq!(tracker.max_seconds(), 10);
    }
}
