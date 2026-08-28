//! Trace-message construction: the timestamp builders, the
//! `{trace, ...}` to `{trace_ts, ..., Timestamp}` finishing step, the
//! per-call match-spec verdict, and the system-monitor snapshot type.
//!
//! These builders take their inputs explicitly and produce `Term`s; they do
//! not reach into a per-VM container. The session-walking emit helpers
//! (`emit_*_event`) live in `dreamvm-bif-erlang` and call into these.
//!
//! OTP analog: the `write_timestamp` and `erts_match_set_run_trace` routines
//! and the default tracer NIF's `trace` to `trace_ts` shape.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_term::Pid as ErlPid;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::flags;

static STRICT_MONO_UNIQUE: AtomicU64 = AtomicU64::new(1);

#[inline]
fn atom_named(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

/// Current monotonic time in native units (nanoseconds), backed by a process-
/// wide `Instant` epoch captured on first use.
///
/// DREAM's native time unit is nanosecond (1e9 Hz, matching OTP on a 64-bit
/// host); `monotonic_timestamp` therefore reports nanoseconds, exactly as
/// `erlang:monotonic_time/0` does. Backed by `Instant` so it is strictly non-
/// decreasing across calls (the time-warp guarantee).
fn trace_monotonic_ns() -> i64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as i64
}

/// Current wall-clock as the `{MegaSecs, Secs, MicroSecs}` triple `timestamp`
/// (the `erlang:now/0` shape).
///
/// OTP analog: the NOW case of `write_timestamp` builds `TUPLE3(ms, s, us)`
/// from the CPU time source.
fn trace_now_values() -> (i64, i64, i64) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0);
    let mega = us / 1_000_000_000_000;
    let rest = us % 1_000_000_000_000;
    let secs = rest / 1_000_000;
    let micros = rest % 1_000_000;
    (mega, secs, micros)
}

/// Heap-independent timestamp sampled for one selected trace event.
///
/// The selected process-exit path snapshots this value while the tracee PCB is
/// still live, then lets the tracer destination build the final message in its
/// own heap. No raw [`Term`] crosses that ownership boundary.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TraceTimestampSnapshot {
    /// No timestamp flag was active.
    None,
    /// Wall-clock `{MegaSecs, Secs, MicroSecs}` timestamp.
    Now {
        /// Complete millions-of-seconds groups.
        mega_seconds: i64,
        /// Seconds within the current group.
        seconds: i64,
        /// Microseconds within the current second.
        microseconds: i64,
    },
    /// Native monotonic time.
    Monotonic(i64),
    /// Native monotonic time paired with the process-wide unique sequence.
    StrictMonotonic { time: i64, unique: i64 },
}

/// Snapshot one timestamp form without constructing a VM term.
#[doc(hidden)]
pub fn snapshot_timestamp(ts_type: u32) -> TraceTimestampSnapshot {
    match ts_type {
        flags::TRACE_TS_NOW => {
            let (mega_seconds, seconds, microseconds) = trace_now_values();
            TraceTimestampSnapshot::Now {
                mega_seconds,
                seconds,
                microseconds,
            }
        }
        flags::TRACE_TS_MONOTONIC => TraceTimestampSnapshot::Monotonic(trace_monotonic_ns()),
        flags::TRACE_TS_STRICT_MONOTONIC => TraceTimestampSnapshot::StrictMonotonic {
            time: trace_monotonic_ns(),
            unique: STRICT_MONO_UNIQUE.fetch_add(1, Ordering::Relaxed) as i64,
        },
        _ => TraceTimestampSnapshot::None,
    }
}

/// Build the timestamp term for a given timestamp-type bit, or `None` when
/// `ts_type == 0` (no timestamp flag set).
///
/// The three forms (OTP `write_timestamp` and the default tracer NIF):
///   - [`flags::TRACE_TS_NOW`]               -> `{MS, S, US}` 3-tuple
///   - [`flags::TRACE_TS_MONOTONIC`]         -> `MonotonicTime` integer
///   - [`flags::TRACE_TS_STRICT_MONOTONIC`]  -> `{MonotonicTime, Unique}`
pub fn timestamp_term(ts_type: u32) -> Option<Term> {
    match snapshot_timestamp(ts_type) {
        TraceTimestampSnapshot::None => None,
        TraceTimestampSnapshot::Now {
            mega_seconds,
            seconds,
            microseconds,
        } => Some(Term::tuple(vec![
            Term::int(mega_seconds),
            Term::int(seconds),
            Term::int(microseconds),
        ])),
        TraceTimestampSnapshot::Monotonic(time) => Some(Term::int(time)),
        TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
            Some(Term::tuple(vec![Term::int(time), Term::int(unique)]))
        }
    }
}

/// Finish a trace message: given the base tuple elements (leading atom `trace`
/// at index 0) and the tracee's `ts_type`, append the timestamp and flip the
/// head atom to `trace_ts` when a timestamp flag is set, then box into a tuple.
///
/// This is the single chokepoint every emit helper routes through so the
/// `{trace, ...}` vs `{trace_ts, ..., Timestamp}` distinction is applied
/// uniformly. The timestamp is always the LAST element and the head atom flips
/// only when a timestamp is present, matching the default tracer NIF (append
/// the timestamp, then rewrite the head atom from `trace` to `trace_ts`).
///
/// # Panics
///
/// Panics if `ts_type` names a timestamp type and `elems` is empty, since the
/// head atom is read from index 0. Callers always pass a populated tuple whose
/// first element is the `trace` atom.
pub fn finish_trace_message(mut elems: Vec<Term>, ts_type: u32) -> Term {
    if let Some(ts) = timestamp_term(ts_type) {
        // Flip the leading `trace` atom to `trace_ts`. `seq_trace` events keep
        // their own head atom, but no emit helper here builds those, so a plain
        // `trace`-only check is sufficient and mirrors the NIF guard.
        if let ReprView::Atom(a) = elems[0].view()
            && a.atom().as_str() == "trace"
        {
            elems[0] = atom_named("trace_ts");
        }
        elems.push(ts);
    }
    Term::tuple(elems)
}

#[cfg(test)]
mod selected_timestamp_tests {
    use super::{TraceTimestampSnapshot, snapshot_timestamp};
    use crate::flags;

    #[test]
    fn selected_snapshot_preserves_each_timestamp_shape() {
        assert_eq!(snapshot_timestamp(0), TraceTimestampSnapshot::None);
        assert!(matches!(
            snapshot_timestamp(flags::TRACE_TS_NOW),
            TraceTimestampSnapshot::Now {
                seconds: 0..=999_999,
                microseconds: 0..=999_999,
                ..
            }
        ));
        assert!(matches!(
            snapshot_timestamp(flags::TRACE_TS_MONOTONIC),
            TraceTimestampSnapshot::Monotonic(_)
        ));
        let first = snapshot_timestamp(flags::TRACE_TS_STRICT_MONOTONIC);
        let second = snapshot_timestamp(flags::TRACE_TS_STRICT_MONOTONIC);
        let (
            TraceTimestampSnapshot::StrictMonotonic { unique: first, .. },
            TraceTimestampSnapshot::StrictMonotonic { unique: second, .. },
        ) = (first, second)
        else {
            panic!("strict monotonic snapshots retain the two-part shape")
        };
        assert_eq!(second, first + 1);
    }
}

/// The decision a trace match-spec yields for one traced call: whether to emit
/// the `call` message, what (if anything) to append as the `match_spec_result`
/// element, and the return-trace / silent actions.
///
/// Mirrors OTP's `erts_match_set_run_trace` outputs: a `pam_result` term plus
/// the `return_flags` bitmask. DREAM packages them into this struct so the
/// trace BIF layer can act on the match-spec evaluator's verdict without taking
/// a direct dependency on the evaluator crate.
#[derive(Debug, Clone, Default)]
pub struct CallTraceDecision {
    /// `true` when the trace `call` message should be emitted (OTP:
    /// `pam_result != am_false`). `false` suppresses the message for this
    /// session.
    pub emit: bool,
    /// Term to append to the trace tuple as `match_spec_result` (the
    /// `{message, X}` PAM action). `None` for the plain `true` / no-op case.
    pub message: Option<Term>,
    /// `{return_trace}` requested: the caller should arm a `return_from`
    /// trace on this call's return frame.
    pub return_trace: bool,
    /// `{exception_trace}` requested: arm `return_from` plus
    /// `exception_from`.
    pub exception_trace: bool,
    /// The breakpoint that emitted this call message was a `[local]`
    /// (`dbg:tpl`) pattern. OTP arms a `return_to` event for the call when the
    /// matched breakpoint is local AND the process carries the `return_to`
    /// flag (`local && (tracee_flags & F_TRACE_RETURN_TO)`). The process-flag
    /// half is checked by the interpreter at the call site; this field carries
    /// the `local` half the registry knows. `false` when no breakpoint
    /// matched, the match spec returned `false`, or the covering pattern is
    /// `global` (`dbg:tp`, which never arms `return_to`).
    pub return_to: bool,
    /// `{silent, Bool}` requested: toggle `F_TRACE_SILENT` on the tracee.
    pub silent: Option<bool>,
    /// `{enable_trace, _}` / `{disable_trace, _}` actions, in evaluation order:
    /// the caller applies each to the target process's `trace_flags`. The flag
    /// atom has already been resolved to a `trace_flags` bitmask (an
    /// unresolvable flag is dropped, mirroring OTP's `FAIL_TERM` no-op), so the
    /// caller applies them without flag-table knowledge.
    pub flag_ops: Vec<TraceFlagOp>,
}

/// One resolved `{enable_trace, _}` / `{disable_trace, _}` action: a set/clear of
/// a `trace_flags` bitmask on the calling process or a named target.
///
/// The flag atom is already resolved to bits (by the interpreter, which owns
/// the flag table); the target is `None` for the 2-arg self form or the
/// process-spec term (a pid) for the 3-arg form. OTP analog: the
/// `matchEnableTrace` / `matchDisableTrace` match-spec actions.
#[derive(Debug, Clone)]
pub struct TraceFlagOp {
    /// `true` sets the bits (`enable_trace`), `false` clears them
    /// (`disable_trace`).
    pub enable: bool,
    /// The `trace_flags` bitmask to set/clear (already resolved from the flag
    /// atom).
    pub flags: u32,
    /// The 3-arg form's target process spec (a pid), or `None` for the 2-arg
    /// form (the calling process).
    pub target: Option<Term>,
}

impl CallTraceDecision {
    /// The plain "emit unchanged" decision (no match-spec / `true` result).
    pub fn emit() -> Self {
        Self {
            emit: true,
            ..Default::default()
        }
    }

    /// The "suppress" decision (`pam_result == am_false` or head mismatch).
    pub fn suppress() -> Self {
        Self::default()
    }
}

/// A parsed snapshot of the active `erlang:system_monitor/2` settings.
///
/// Read by `dreamvm-sched` at GC trigger time (for `long_gc` / `large_heap`)
/// and after each dispatch slot (for `long_schedule`). The thresholds are
/// parsed once from the raw `Term` options list, avoiding per-event list
/// traversal. The parser (`get_system_monitor_snapshot`) lives in
/// `dreamvm-bif-erlang` next to the `monitor_store()` static it reads; this is
/// the shared value type both sides reference.
///
/// OTP: `erts_system_monitor_long_gc`, `erts_system_monitor_large_heap`,
/// `erts_system_monitor_long_schedule` are the global scalars read by the
/// GC and scheduler paths.
#[derive(Debug, Clone, Default)]
pub struct SystemMonitorSnapshot {
    /// Monitor destination PID. `None` when no system monitor is configured.
    pub pid: Option<ErlPid>,
    /// `{large_heap, N}` threshold in words. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_large_heap`.
    pub large_heap: usize,
    /// `{long_gc, N}` threshold in milliseconds. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_long_gc`.
    pub long_gc_ms: u64,
    /// `{long_schedule, N}` threshold in milliseconds. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_long_schedule`.
    pub long_schedule_ms: u64,

    /// `{long_message_queue, {Off, On}}` high (enable) watermark in messages.
    ///
    /// `0` means `long_message_queue` is not configured. When configured this is
    /// the `On` element of the `{Off, On}` tuple: a process whose mailbox length
    /// reaches or exceeds this value (while armed-HIGH) fires
    /// `{monitor, Pid, long_message_queue, true}`.
    ///
    /// OTP: `erts_system_monitor_long_msgq_on`.
    pub long_msgq_on: usize,

    /// `{long_message_queue, {Off, On}}` low (disable) watermark in messages.
    ///
    /// Only meaningful when `long_msgq_on > 0`. This is the `Off` element of the
    /// `{Off, On}` tuple: a process whose mailbox length falls to or below this
    /// value (while armed-LOW) fires `{monitor, Pid, long_message_queue, false}`.
    ///
    /// OTP: `erts_system_monitor_long_msgq_off`.
    pub long_msgq_off: usize,

    /// `busy_port` boolean flag.
    ///
    /// When set, a process suspended trying to send to a busy port fires
    /// `{monitor, SusPid, busy_port, Port}`. DREAM has no port output-queue
    /// back-pressure (no busy-queue watermark, no send-suspension), so the
    /// trigger condition does not arise; the flag is parsed and round-tripped
    /// for BEAM-compat of the option surface.
    ///
    /// OTP: `system_monitor.flags.busy_port`.
    pub busy_port: bool,

    /// `busy_dist_port` boolean flag.
    ///
    /// The distribution-port equivalent of [`Self::busy_port`]; same DREAM
    /// no-trigger rationale.
    ///
    /// OTP: `system_monitor.flags.busy_dist_port`.
    pub busy_dist_port: bool,
}
