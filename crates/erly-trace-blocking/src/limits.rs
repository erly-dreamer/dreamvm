//! Bounded-session limit tracking.
//!
//! Pulled out of the session loop so the enforcement logic can be
//! unit-tested without standing up a full transport.

use std::time::{Duration, Instant};

use crate::recipe::Limits;

/// Drives the per-session limits. One instance per `TraceSession`.
///
/// Exposed (behind `#[doc(hidden)] _recipe_internals`) so the
/// `erly-trace-tokio` sibling can enforce the same `max_events` /
/// `max_duration` budget without duplicating the decision logic.
#[derive(Debug)]
pub struct LimitTracker {
    limits: Limits,
    started_at: Instant,
    events_seen: u64,
}

/// Outcome of a single `tick`/`record_event` decision.
#[derive(Debug, PartialEq, Eq)]
pub enum LimitDecision {
    /// Continue running.
    Continue,
    /// Stop because `max_events` was reached.
    StopMaxEvents,
    /// Stop because `max_duration` elapsed.
    StopMaxDuration,
}

impl LimitTracker {
    /// Start a fresh tracker for `limits`, anchoring the wall-clock
    /// budget at the current instant.
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            started_at: Instant::now(),
            events_seen: 0,
        }
    }

    pub(crate) fn events_seen(&self) -> u64 {
        self.events_seen
    }

    pub(crate) fn duration(&self) -> Duration {
        self.started_at.elapsed()
    }

    /// Account for one delivered trace event. Call after the event
    /// has been handed to the caller.
    pub fn record_event(&mut self) -> LimitDecision {
        self.events_seen += 1;
        if let Some(cap) = self.limits.max_events
            && self.events_seen >= cap
        {
            return LimitDecision::StopMaxEvents;
        }
        self.check_duration()
    }

    /// Check the wall-clock cap without recording an event. Used in
    /// the read-loop between blocking reads on a quiet stream.
    pub fn check_duration(&self) -> LimitDecision {
        if let Some(cap) = self.limits.max_duration
            && self.started_at.elapsed() >= cap
        {
            return LimitDecision::StopMaxDuration;
        }
        LimitDecision::Continue
    }

    /// Return the remaining wall-clock budget, or `None` if
    /// unbounded.
    pub(crate) fn remaining_duration(&self) -> Option<Duration> {
        let cap = self.limits.max_duration?;
        let elapsed = self.started_at.elapsed();
        if elapsed >= cap {
            Some(Duration::ZERO)
        } else {
            Some(cap - elapsed)
        }
    }

    /// The effective per-`next_event` read timeout, capped at the
    /// remaining duration when both are set.
    pub(crate) fn effective_read_timeout(&self) -> Option<Duration> {
        match (self.limits.read_timeout, self.remaining_duration()) {
            (Some(rt), Some(rem)) => Some(rt.min(rem)),
            (Some(rt), None) => Some(rt),
            (None, Some(rem)) => Some(rem),
            (None, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_event_stops_at_max_events() {
        let mut tracker = LimitTracker::new(Limits {
            max_events: Some(3),
            max_duration: None,
            read_timeout: None,
        });
        assert_eq!(tracker.record_event(), LimitDecision::Continue);
        assert_eq!(tracker.record_event(), LimitDecision::Continue);
        assert_eq!(tracker.record_event(), LimitDecision::StopMaxEvents);
        assert_eq!(tracker.events_seen(), 3);
    }

    #[test]
    fn check_duration_stops_after_cap() {
        let tracker = LimitTracker {
            limits: Limits {
                max_events: None,
                max_duration: Some(Duration::from_millis(1)),
                read_timeout: None,
            },
            started_at: Instant::now() - Duration::from_secs(10),
            events_seen: 0,
        };
        assert_eq!(tracker.check_duration(), LimitDecision::StopMaxDuration);
    }

    #[test]
    fn effective_read_timeout_caps_at_remaining() {
        let tracker = LimitTracker {
            limits: Limits {
                max_events: None,
                max_duration: Some(Duration::from_millis(50)),
                read_timeout: Some(Duration::from_secs(5)),
            },
            started_at: Instant::now(),
            events_seen: 0,
        };
        let rt = tracker.effective_read_timeout().unwrap();
        // Should be capped at the remaining wall-clock budget (~50 ms).
        assert!(rt <= Duration::from_millis(50));
    }

    #[test]
    fn unbounded_session_never_stops_on_duration() {
        let tracker = LimitTracker::new(Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        });
        assert_eq!(tracker.check_duration(), LimitDecision::Continue);
        assert!(tracker.effective_read_timeout().is_none());
    }
}
