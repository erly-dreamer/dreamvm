//! Restart strategy and intensity tracking for [`SupervisorHost`][crate::supervisor::SupervisorHost].

use std::collections::VecDeque;
use std::time::Duration;

/// The restart strategy for a [`SupervisorHost`][crate::supervisor::SupervisorHost].
///
/// Maps to OTP `supervisor:strategy()`:
/// `one_for_one | one_for_all | rest_for_one | simple_one_for_one`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartStrategy {
    /// Restart only the child that failed. Other children are left running.
    OneForOne,
    /// When one child fails, stop all other children and restart all.
    ///
    /// Children are stopped and restarted in reverse-then-forward insertion
    /// order, matching OTP's `one_for_all` strategy.
    OneForAll,
    /// When a child fails, stop all children defined after it (in insertion
    /// order) and restart them together with the failed child. Children
    /// defined before the failed child are left running.
    RestForOne,
    /// All children are started dynamically from a single shared spec. Each
    /// failed child is restarted independently (like `one_for_one`). Children
    /// are added via the bridge's `start_dynamic_child` rather than
    /// `start_child` (the core itself exposes
    /// [`register_dynamic_started_child`](crate::supervisor::SupervisorHost::register_dynamic_started_child)
    /// and [`register_started_child`](crate::supervisor::SupervisorHost::register_started_child)
    /// for the bridge to call after invoking the user closure).
    SimpleOneForOne,
}

/// The supervisor-level automatic-shutdown policy.
///
/// Maps to OTP `supervisor:auto_shutdown()`:
/// `never | any_significant | all_significant` (`supervisor.erl:340`),
/// introduced in OTP 24. When not [`AutoShutdown::Never`], the supervisor
/// terminates itself when significant children terminate (and are not
/// restarted), per `do_auto_shutdown/2` (`supervisor.erl:1446-1470`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutoShutdown {
    /// Never self-shut-down. The OTP default. Significant children are
    /// rejected under this policy (`supervisor.erl:2207-2208`).
    #[default]
    Never,
    /// Shut down when ANY significant child terminates without being
    /// restarted (`supervisor.erl:1450-1451`).
    AnySignificant,
    /// Shut down when the LAST active significant child terminates -- i.e. no
    /// significant child remains running (`supervisor.erl:1452-1470`).
    AllSignificant,
}

/// Sliding-window restart intensity tracker.
///
/// Mirrors OTP `supervisor`'s intensity / period parameters. A restart is
/// counted on each child (re-)start. If more than `max_restarts` restarts
/// occur within `max_seconds`, intensity is exceeded.
#[derive(Debug)]
pub(crate) struct IntensityTracker {
    max_restarts: u32,
    window: Duration,
    /// Monotonic nanosecond timestamps of recent restarts, oldest first.
    history: VecDeque<i64>,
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
    ///
    /// Returns `true` when this restart would push the count within the sliding
    /// window past `max_restarts`. On exceed the restart is NOT recorded,
    /// matching OTP `add_restart/1` (`supervisor.erl:2273-2281`): the
    /// `{terminate, State}` branch keeps the evicted-but-not-prepended
    /// `restarts` list, so the over-limit `Now` never enters the history.
    pub(crate) fn record_restart(&mut self) -> bool {
        let now = dreamvm_core_heap::clock::monotonic_time_ns();
        let window_ns = self.window.as_nanos();
        while let Some(&oldest) = self.history.front() {
            let elapsed_ns = (i128::from(now) - i128::from(oldest)).max(0) as u128;
            if elapsed_ns > window_ns {
                self.history.pop_front();
            } else {
                break;
            }
        }
        if self.history.len() as u32 >= self.max_restarts {
            return true;
        }
        self.history.push_back(now);
        false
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

    #[test]
    fn exceeding_restart_is_not_recorded_in_history() {
        let mut tracker = IntensityTracker::new(2, 60);
        assert!(!tracker.record_restart());
        assert!(!tracker.record_restart());
        assert!(tracker.record_restart());
        assert_eq!(tracker.history.len(), 2);
    }
}
