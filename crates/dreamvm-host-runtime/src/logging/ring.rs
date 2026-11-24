#![forbid(unsafe_code)]
//! Bounded in-memory ring buffer of recent log events.
//!
//! Crashdump capture reads recent events from this buffer. Pushing past its
//! capacity drops the oldest event, so the buffer always holds the newest
//! `capacity` events.
//!
//! This is a DREAM-internal mechanism, not a BEAM-observable one, so it is
//! exercised by pure-Rust tests rather than a `.beam` fixture.

use std::collections::VecDeque;

use crate::logging::event::LogEvent;

/// Default ring-buffer capacity when configuration does not override it.
pub const DEFAULT_CAPACITY: usize = 1024;

/// A bounded FIFO of recent [`LogEvent`]s.
#[derive(Debug)]
pub struct RingBuffer {
    events: VecDeque<LogEvent>,
    capacity: usize,
}

impl RingBuffer {
    /// Create a ring buffer holding at most `capacity` events.
    ///
    /// A `capacity` of 0 is clamped to 1: a zero-capacity log buffer is never
    /// useful and would make `push` a silent no-op, which is a worse failure
    /// mode than keeping one event.
    ///
    /// Storage grows with the events pushed, so a large bound costs nothing
    /// until that many events arrive.
    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        RingBuffer {
            events: VecDeque::new(),
            capacity,
        }
    }

    /// Push an event, evicting the oldest if at capacity.
    pub fn push(&mut self, event: LogEvent) {
        if self.events.len() == self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// The configured capacity.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The number of events currently held.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether the buffer holds no events.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// A snapshot of the recent events, oldest-first.
    ///
    /// Returns owned clones so callers (the crashdump writer, the CLI) can read
    /// without holding the backend lock. The buffer is small and bounded, so
    /// cloning the snapshot is cheap relative to a fatal-fault dump.
    pub fn snapshot(&self) -> Vec<LogEvent> {
        self.events.iter().cloned().collect()
    }

    /// The most recent event, if any.
    pub fn last(&self) -> Option<&LogEvent> {
        self.events.back()
    }
}

impl Default for RingBuffer {
    fn default() -> Self {
        RingBuffer::with_capacity(DEFAULT_CAPACITY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::level::Level;

    fn ev(msg: &str) -> LogEvent {
        LogEvent::new(Level::Info, msg, Vec::new())
    }

    #[test]
    fn a_huge_capacity_does_not_reserve_storage_up_front() {
        let mut r = RingBuffer::with_capacity(usize::MAX);
        r.push(ev("a"));
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn pushes_and_reads_in_order() {
        let mut r = RingBuffer::with_capacity(4);
        r.push(ev("a"));
        r.push(ev("b"));
        assert_eq!(r.len(), 2);
        let snap = r.snapshot();
        assert_eq!(snap[0].message, "a");
        assert_eq!(snap[1].message, "b");
    }

    #[test]
    fn evicts_oldest_past_capacity() {
        let mut r = RingBuffer::with_capacity(2);
        r.push(ev("a"));
        r.push(ev("b"));
        r.push(ev("c"));
        assert_eq!(r.len(), 2);
        let snap = r.snapshot();
        assert_eq!(snap[0].message, "b");
        assert_eq!(snap[1].message, "c");
        assert_eq!(r.last().unwrap().message, "c");
    }

    #[test]
    fn zero_capacity_clamps_to_one() {
        let mut r = RingBuffer::with_capacity(0);
        assert_eq!(r.capacity(), 1);
        r.push(ev("only"));
        assert_eq!(r.len(), 1);
        r.push(ev("newer"));
        assert_eq!(r.snapshot()[0].message, "newer");
    }
}
