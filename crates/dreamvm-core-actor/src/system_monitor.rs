//! Where `erlang:system_monitor/2` events start: a collection's `long_gc` and
//! `large_heap` checks (`garbage_collect`, erl_gc.c) and a process's
//! `long_message_queue` crossings (`monitor_long_msgq_on` and
//! `monitor_long_msgq_off`, erl_trace.c).
//!
//! Neither source can reach the trace registry. A scheduler arms a turn's
//! collections with the published limits ([`arm_gc`]) and takes what they
//! recorded afterwards ([`disarm_gc`]); a mailbox keeps its own
//! [`MsgqWatch`] and records each crossing for the scheduler to report. The
//! scheduler then compares each event against every session's own limit and
//! sends `{monitor, Pid, Kind, Info}` to its receiver.

use std::cell::{Cell, RefCell};

use dreamvm_core_word::RawWord;

/// The limits a turn's collections are checked against; all `0` is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcWatch {
    /// The lowest monitored `long_gc` milliseconds.
    pub long_gc: u64,
    /// The lowest monitored `large_heap` words.
    pub large_heap: u64,
    /// `test_long_gc_sleep`: milliseconds a timed collection sleeps.
    pub test_sleep: u64,
}

/// The sizes `monitor_long_gc` and `monitor_large_heap` report, in their order:
/// `old_heap_block_size`, `heap_block_size`, `mbuf_size`, `stack_size`,
/// `old_heap_size`, `heap_size`.
pub type GcSizes = [u64; 6];

/// One collection past a monitored limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcEvent {
    pub pid: RawWord,
    /// The collection's milliseconds when it passed the `long_gc` limit.
    pub long_gc: Option<u64>,
    /// The heap and old heap block words when they reached the `large_heap` limit.
    pub large_heap: Option<u64>,
    pub sizes: GcSizes,
}

thread_local! {
    static GC_WATCH: Cell<GcWatch> = const { Cell::new(GcWatch { long_gc: 0, large_heap: 0, test_sleep: 0 }) };
    static GC_EVENTS: RefCell<Vec<GcEvent>> = const { RefCell::new(Vec::new()) };
}

/// Checks this thread's collections against `watch` until [`disarm_gc`].
pub fn arm_gc(watch: GcWatch) {
    GC_WATCH.with(|cell| cell.set(watch));
}

/// The limits this thread's collections are checked against.
#[inline]
pub fn gc_watch() -> GcWatch {
    GC_WATCH.with(Cell::get)
}

/// Records a collection past a limit.
pub fn record_gc(event: GcEvent) {
    GC_EVENTS.with(|events| events.borrow_mut().push(event));
}

/// Stops checking this thread's collections and returns what they recorded.
pub fn disarm_gc() -> Vec<GcEvent> {
    GC_WATCH.with(|cell| cell.set(GcWatch::default()));
    GC_EVENTS.with(|events| core::mem::take(&mut *events.borrow_mut()))
}

/// One receiver's `{long_message_queue, {Off, On}}` registration for a session,
/// as [`crate::trace_registry::TraceRegistry::long_message_queue_limits`]
/// publishes it. `registration` identifies the receiver's monitoring:
/// [`crate::trace_registry::SystemMonitorSpec::rebind_msgq`] gives a new
/// receiver, or monitoring restarted after it stopped, a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MsgqRegistration {
    pub session: Option<i64>,
    pub registration: u64,
    pub off: u64,
    pub on: u64,
}

/// One registration's limits on one process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MsgqLimit {
    limits: MsgqRegistration,
    /// The queue reached `on` and has not fallen to `off` since: OTP's
    /// `ERTS_PSD_SYSMON_MSGQ_LEN_LOW` entry for the session.
    long: bool,
}

/// A registration's `long_message_queue` state changed: `true` when the queue
/// reached its `On` length, `false` when it fell back to `Off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MsgqCrossing {
    pub session: Option<i64>,
    /// The registration that saw it, which alone may be told of it.
    pub registration: u64,
    pub long: bool,
}

/// A process's `long_message_queue` monitoring: the registrations it last read
/// and the crossings it has not reported yet. Every crossing names its
/// registration, so one that outlives its receiver is never credited to a
/// replacement, a session id a later registration reuses, or monitoring that
/// restarted.
#[derive(Clone, Debug, Default)]
pub struct MsgqWatch {
    /// The [`crate::trace_registry::MonitorFlags::generation`] it read its limits at.
    pub generation: u64,
    limits: Vec<MsgqLimit>,
    crossings: Vec<MsgqCrossing>,
}

impl MsgqWatch {
    /// Takes the current registrations. One that stays registered keeps its
    /// state, even with new limits (`erts_consolidate_all_msgq_low_sessions`);
    /// a pending crossing of a registration that is gone is retired.
    pub fn reread(&mut self, generation: u64, registrations: &[MsgqRegistration]) {
        let previous = core::mem::take(&mut self.limits);
        self.limits = registrations
            .iter()
            .map(|&limits| MsgqLimit {
                limits,
                long: previous.iter().any(|p| {
                    p.long
                        && p.limits.session == limits.session
                        && p.limits.registration == limits.registration
                }),
            })
            .collect();
        self.crossings.retain(|c| {
            registrations
                .iter()
                .any(|r| r.session == c.session && r.registration == c.registration)
        });
        self.generation = generation;
    }

    /// The queue grew to `len` (`monitor_long_msgq_on`).
    #[inline]
    pub(crate) fn grew(&mut self, len: u32) {
        let len = u64::from(len);
        for limit in self
            .limits
            .iter_mut()
            .filter(|l| !l.long && len >= l.limits.on)
        {
            limit.long = true;
            self.crossings.push(limit.crossing(true));
        }
    }

    /// The queue shrank to `len` (`monitor_long_msgq_off`).
    #[inline]
    pub(crate) fn shrank(&mut self, len: u32) {
        let len = u64::from(len);
        for limit in self
            .limits
            .iter_mut()
            .filter(|l| l.long && len <= l.limits.off)
        {
            limit.long = false;
            self.crossings.push(limit.crossing(false));
        }
    }

    /// The crossings not reported yet, oldest first.
    pub fn take_crossings(&mut self) -> Vec<MsgqCrossing> {
        core::mem::take(&mut self.crossings)
    }
}

impl MsgqLimit {
    fn crossing(&self, long: bool) -> MsgqCrossing {
        MsgqCrossing {
            session: self.limits.session,
            registration: self.limits.registration,
            long,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(session: Option<i64>, registration: u64, off: u64, on: u64) -> MsgqRegistration {
        MsgqRegistration {
            session,
            registration,
            off,
            on,
        }
    }

    fn crossing(session: Option<i64>, registration: u64, long: bool) -> MsgqCrossing {
        MsgqCrossing {
            session,
            registration,
            long,
        }
    }

    #[test]
    fn a_queue_reports_reaching_on_once_and_falling_to_off_once() {
        let mut watch = MsgqWatch::default();
        watch.reread(1, &[reg(None, 1, 3, 10)]);
        for len in 1..=12 {
            watch.grew(len);
        }
        for len in (2..12).rev() {
            watch.shrank(len);
        }
        assert_eq!(
            watch.take_crossings(),
            [crossing(None, 1, true), crossing(None, 1, false)]
        );
        watch.grew(9);
        assert!(watch.take_crossings().is_empty());
        watch.grew(10);
        assert_eq!(watch.take_crossings(), [crossing(None, 1, true)]);
    }

    #[test]
    fn rereading_keeps_a_registration_that_stays_monitored_long() {
        let mut watch = MsgqWatch::default();
        watch.reread(1, &[reg(None, 1, 3, 10), reg(Some(7), 2, 1, 5)]);
        watch.grew(6);
        assert_eq!(watch.take_crossings().len(), 1);
        watch.reread(2, &[reg(Some(7), 2, 2, 5)]);
        watch.grew(20);
        assert!(watch.take_crossings().is_empty());
        watch.shrank(2);
        assert_eq!(watch.take_crossings(), [crossing(Some(7), 2, false)]);
    }

    #[test]
    fn a_replacement_registration_starts_over() {
        let mut watch = MsgqWatch::default();
        watch.reread(1, &[reg(None, 1, 3, 10)]);
        watch.grew(10);
        assert_eq!(watch.take_crossings().len(), 1);
        // The legacy receiver was replaced while the queue stayed long.
        watch.reread(2, &[reg(None, 2, 3, 10)]);
        watch.grew(11);
        assert_eq!(watch.take_crossings(), [crossing(None, 2, true)]);
    }

    #[test]
    fn a_pending_crossing_of_a_replaced_registration_is_retired() {
        let mut watch = MsgqWatch::default();
        watch.reread(1, &[reg(Some(7), 1, 3, 10), reg(None, 2, 3, 10)]);
        watch.grew(10);
        // Session 7's receiver is replaced; the other session is untouched.
        watch.reread(2, &[reg(Some(7), 3, 3, 10), reg(None, 2, 3, 10)]);
        assert_eq!(watch.take_crossings(), [crossing(None, 2, true)]);
    }

    #[test]
    fn a_pending_crossing_survives_a_reread_of_its_registration() {
        let mut watch = MsgqWatch::default();
        watch.reread(1, &[reg(None, 1, 3, 10)]);
        watch.grew(10);
        watch.reread(2, &[reg(None, 1, 3, 10)]);
        assert_eq!(watch.take_crossings().len(), 1);
    }
}
