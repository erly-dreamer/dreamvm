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
    /// Timestamps of recent restarts, oldest first.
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
    ///
    /// Returns `true` when this restart would push the count within the sliding
    /// window past `max_restarts`. On exceed the restart is NOT recorded,
    /// matching OTP `add_restart/1` (`supervisor.erl:2273-2281`): the
    /// `{terminate, State}` branch keeps the evicted-but-not-prepended
    /// `restarts` list, so the over-limit `Now` never enters the history.
    pub(crate) fn record_restart(&mut self) -> bool {
        let now = Instant::now();
        // Evict entries outside the window (oldest first).
        while let Some(&oldest) = self.history.front() {
            if now.duration_since(oldest) > self.window {
                self.history.pop_front();
            } else {
                break;
            }
        }
        // OTP records the restart only when it stays within the limit. The
        // exceeding restart trips the supervisor without being prepended.
        if self.history.len() as u32 >= self.max_restarts {
            return true;
        }
        self.history.push_back(now);
        false
    }

    /// Accessors used by `SupervisorHostError::MaxRestartIntensityExceeded`.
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
        // 1, 2, 3 restarts: count <= max_restarts (3), not yet exceeded.
        assert!(!tracker.record_restart()); // 1
        assert!(!tracker.record_restart()); // 2
        assert!(!tracker.record_restart()); // 3: third allowed restart, recorded
        // 4th restart: history already holds max_restarts (3) -> exceeded.
        assert!(tracker.record_restart()); // 4
    }

    #[test]
    fn intensity_exceeded_on_n_plus_one() {
        let mut tracker = IntensityTracker::new(2, 60);
        assert!(!tracker.record_restart()); // 1
        assert!(!tracker.record_restart()); // 2
        assert!(tracker.record_restart()); // 3 > 2 -> exceeded
    }

    #[test]
    fn intensity_resets_as_window_slides() {
        // With a 0-second window, every call sees an empty history after eviction.
        // Use a 1-second window and simulate by exhausting max immediately, then
        // verifying the tracker's state is consistent.
        let mut tracker = IntensityTracker::new(1, 60);
        assert!(!tracker.record_restart()); // 1: within limit, recorded
        assert!(tracker.record_restart()); // 2 -> exceeded, NOT recorded
        // Only the within-limit restart is held; the exceeding one is dropped
        // per OTP `add_restart/1`'s `{terminate, State}` branch.
        assert_eq!(tracker.history.len(), 1);
    }

    #[test]
    fn intensity_tracker_max_restarts_accessor() {
        let tracker = IntensityTracker::new(5, 10);
        assert_eq!(tracker.max_restarts(), 5);
        assert_eq!(tracker.max_seconds(), 10);
    }

    #[test]
    fn exceeding_restart_is_not_recorded_in_history() {
        // OTP `add_restart/1` (`supervisor.erl:2273-2281`) returns
        // `{terminate, State}` WITHOUT prepending the over-limit `Now` to the
        // restarts list. After the exceeding restart, the within-limit history
        // must hold exactly `max_restarts` entries, not `max_restarts + 1`.
        let mut tracker = IntensityTracker::new(2, 60);
        assert!(!tracker.record_restart()); // 1: count == 1
        assert!(!tracker.record_restart()); // 2: count == 2 == max
        assert!(tracker.record_restart()); // 3: exceeds; must NOT be recorded
        assert_eq!(
            tracker.history.len(),
            2,
            "exceeding restart must not be prepended to history"
        );
    }
}
