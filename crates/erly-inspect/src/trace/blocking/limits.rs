//! Bounded-session limit tracking.
//!
//! Pulled out of the session loop so the enforcement logic can be
//! unit-tested without standing up a full transport.

use std::time::{Duration, Instant};

use crate::trace::blocking::recipe::Limits;

/// Drives the per-session limits. One instance per `TraceSession`.
///
/// Exposed (behind `#[doc(hidden)] _recipe_internals`) so the
/// `erly_inspect::trace::tokio` sibling can enforce the same `max_events` /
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

    /// Start an independent event counter with the same limits and
    /// wall-clock origin.
    ///
    /// The Tokio sibling uses one fork for read-side limit enforcement
    /// while retaining the original tracker for delivered-event metrics.
    pub fn fork(&self) -> Self {
        Self {
            limits: self.limits,
            started_at: self.started_at,
            events_seen: 0,
        }
    }

    /// Number of events recorded by this tracker.
    pub fn events_seen(&self) -> u64 {
        self.events_seen
    }

    /// Wall-clock time elapsed since this tracker was created.
    pub fn duration(&self) -> Duration {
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

    /// Return the remaining wall-clock budget, or `None` when unbounded.
    fn remaining_duration(&self) -> Option<Duration> {
        let cap = self.limits.max_duration?;
        Some(cap.saturating_sub(self.started_at.elapsed()))
    }

    /// Return the timeout for the next blocking read.
    ///
    /// The configured per-read timeout is tightened to the remaining
    /// wall-clock budget so a quiet stream cannot overrun `max_duration`.
    pub fn effective_read_timeout(&self) -> Option<Duration> {
        match (self.limits.read_timeout, self.remaining_duration()) {
            (Some(read), Some(remaining)) => Some(read.min(remaining)),
            (Some(read), None) => Some(read),
            (None, Some(remaining)) => Some(remaining),
            (None, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::blocking::recipe::Limits;

    #[test]
    fn validate_rejects_zero_max_events() {
        // The reader delivers an event and then honors the stop decision,
        // so a zero cap would still admit one event; reject it at
        // validation instead.
        let limits = Limits {
            max_events: Some(0),
            max_duration: None,
            read_timeout: None,
        };
        assert!(
            limits.validate().is_err(),
            "zero max_events must be rejected"
        );
        assert!(
            Limits {
                max_events: Some(1),
                max_duration: None,
                read_timeout: None,
            }
            .validate()
            .is_ok(),
            "positive max_events must be accepted"
        );
    }

    #[test]
    fn validate_rejects_zero_read_timeout() {
        // std's TcpStream::set_read_timeout rejects a zero duration, so a
        // `Some(zero)` limit would surface as a confusing stream error
        // during setup instead of a recipe error. `None` stays unbounded.
        let zero = Limits {
            max_events: None,
            max_duration: None,
            read_timeout: Some(Duration::ZERO),
        };
        assert!(
            zero.validate().is_err(),
            "zero read_timeout must be rejected"
        );
        assert!(
            Limits {
                max_events: None,
                max_duration: None,
                read_timeout: None,
            }
            .validate()
            .is_ok(),
            "unbounded read_timeout must be accepted"
        );
    }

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
    fn effective_read_timeout_tightens_to_remaining_budget() {
        let tracker = LimitTracker {
            limits: Limits {
                max_events: None,
                max_duration: Some(Duration::from_secs(10)),
                read_timeout: Some(Duration::from_secs(5)),
            },
            started_at: Instant::now() - Duration::from_secs(6),
            events_seen: 0,
        };

        let timeout = tracker.effective_read_timeout().unwrap();
        assert!(timeout <= Duration::from_secs(4));
        assert!(timeout > Duration::from_secs(3));
    }

    #[test]
    fn effective_read_timeout_uses_each_independent_limit() {
        let read_only = LimitTracker::new(Limits {
            max_events: None,
            max_duration: None,
            read_timeout: Some(Duration::from_secs(2)),
        });
        assert_eq!(
            read_only.effective_read_timeout(),
            Some(Duration::from_secs(2))
        );

        let duration_only = LimitTracker::new(Limits {
            max_events: None,
            max_duration: Some(Duration::from_secs(2)),
            read_timeout: None,
        });
        let timeout = duration_only.effective_read_timeout().unwrap();
        assert!(timeout <= Duration::from_secs(2));
        assert!(timeout > Duration::from_secs(1));
    }

    #[test]
    fn unbounded_session_never_stops_on_duration() {
        let tracker = LimitTracker::new(Limits {
            max_events: None,
            max_duration: None,
            read_timeout: None,
        });
        assert_eq!(tracker.check_duration(), LimitDecision::Continue);
        assert_eq!(tracker.effective_read_timeout(), None);
    }

    #[test]
    fn fork_preserves_budget_origin_with_an_independent_count() {
        let mut tracker = LimitTracker::new(Limits {
            max_events: Some(2),
            max_duration: Some(Duration::from_secs(1)),
            read_timeout: None,
        });
        assert_eq!(tracker.record_event(), LimitDecision::Continue);

        let fork = tracker.fork();

        assert_eq!(tracker.events_seen(), 1);
        assert_eq!(fork.events_seen(), 0);
        assert_eq!(fork.started_at, tracker.started_at);
    }
}
