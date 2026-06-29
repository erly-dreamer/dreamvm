//! Trace-message construction primitives: the timestamp builders, the
//! `{trace, ...}` -> `{trace_ts, ..., Timestamp}` chokepoint, the per-call
//! match-spec decision, and the system-monitor snapshot type.
//!
//! These are the *pure* builders -- they take their inputs explicitly and
//! produce `Term`s; they do not reach into any per-VM container. The
//! `VmRegistries`-coupled emit helpers (the `emit_*_event` family that walks
//! the session map) stay in `dreamvm-bif-erlang` and call into these. Extracted
//! from `dreamvm-bif-erlang/src/trace.rs` (observability O8).
//!
//! OTP source: `erts/emulator/beam/erl_trace.c` (`write_timestamp`,
//! `erts_match_set_run_trace`) + `erts/emulator/nifs/common/erl_tracer_nif.c`
//! (the trace-vs-trace_ts shape).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_term::{ReprView, Term};
use erly_symbols::{Atom, Pid as ErlPid};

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
/// decreasing across calls (`erl_time_sup.c`; the time-warp guarantee).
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
/// OTP source: `erl_trace.c:207` (`write_timestamp`, NOW case) builds
/// `TUPLE3(ms, s, us)`; the components come from `erts_get_now_cpu`.
fn trace_now_triple() -> Term {
    use std::time::{SystemTime, UNIX_EPOCH};
    let us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0);
    let mega = us / 1_000_000_000_000;
    let rest = us % 1_000_000_000_000;
    let secs = rest / 1_000_000;
    let micros = rest % 1_000_000;
    Term::tuple(vec![Term::int(mega), Term::int(secs), Term::int(micros)])
}

/// Build the timestamp term for a given timestamp-type bit, or `None` when
/// `ts_type == 0` (no timestamp flag set).
///
/// The three forms (OTP `erl_trace.c:200-237` `write_timestamp` /
/// `erl_tracer_nif.c:214-235`):
///   - [`flags::TRACE_TS_NOW`]               -> `{MS, S, US}` 3-tuple
///   - [`flags::TRACE_TS_MONOTONIC`]         -> `MonotonicTime` integer
///   - [`flags::TRACE_TS_STRICT_MONOTONIC`]  -> `{MonotonicTime, Unique}`
pub fn timestamp_term(ts_type: u32) -> Option<Term> {
    match ts_type {
        flags::TRACE_TS_NOW => Some(trace_now_triple()),
        flags::TRACE_TS_MONOTONIC => Some(Term::int(trace_monotonic_ns())),
        flags::TRACE_TS_STRICT_MONOTONIC => {
            let mono = trace_monotonic_ns();
            let unique = STRICT_MONO_UNIQUE.fetch_add(1, Ordering::Relaxed) as i64;
            Some(Term::tuple(vec![Term::int(mono), Term::int(unique)]))
        }
        _ => None,
    }
}

/// Finish a trace message: given the base tuple elements (leading atom `trace`
/// at index 0) and the tracee's `ts_type`, append the timestamp and flip the
/// head atom to `trace_ts` when a timestamp flag is set, then box into a tuple.
///
/// This is the single chokepoint every emit helper routes through so the
/// `{trace, ...}` vs `{trace_ts, ..., Timestamp}` distinction is applied
/// uniformly. The timestamp is always the LAST element and the head atom flips
/// only when a timestamp is present -- matching the default tracer NIF
/// (`erl_tracer_nif.c:214-235`: append `ts`, then `if (tt[0] == atom_trace)
/// tt[0] = atom_trace_ts`).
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

/// The decision a trace match-spec yields for one traced call: whether to emit
/// the `call` message, what (if anything) to append as the `match_spec_result`
/// element, and the return-trace / silent actions.
///
/// Mirrors OTP's `erts_match_set_run_trace` outputs (`erl_trace.c:1266`): a
/// `pam_result` term plus the `return_flags` bitmask. DREAM packages them into
/// this struct so the L6 trace layer can act on the L7 ETS evaluator's verdict
/// without depending on `dreamvm-ets` (which sits ABOVE the BIF crate).
#[derive(Debug, Clone, Default)]
pub struct CallTraceDecision {
    /// `true` when the trace `call` message should be emitted (OTP:
    /// `pam_result != am_false`). `false` suppresses the message for this
    /// session.
    pub emit: bool,
    /// Term to append to the trace tuple as `match_spec_result` (the
    /// `{message, X}` PAM action). `None` for the plain `true` / no-op case.
    pub message: Option<Term>,
    /// `{return_trace}` requested -- the caller should arm a `return_from`
    /// trace on this call's return frame.
    pub return_trace: bool,
    /// `{exception_trace}` requested -- arm `return_from` + `exception_from`.
    pub exception_trace: bool,
    /// The breakpoint that emitted this call message was a `[local]`
    /// (`dbg:tpl`) pattern. OTP arms a `return_to` event for the call when the
    /// matched breakpoint is local AND the process carries the `return_to`
    /// flag (`erl_trace.c:1300` -- `local && (tracee_flags & F_TRACE_RETURN_TO)`).
    /// The process-flag half is checked by the interpreter at the call site;
    /// this field carries the `local` half the registry knows. `false` when no
    /// breakpoint matched, the match spec returned `false`, or the covering
    /// pattern is `global` (`dbg:tp`, which never arms `return_to`).
    pub return_to: bool,
    /// `{silent, Bool}` requested -- toggle `F_TRACE_SILENT` on the tracee.
    pub silent: Option<bool>,
    /// `{enable_trace, _}` / `{disable_trace, _}` actions, in evaluation order:
    /// the caller applies each to the target process's `trace_flags`. The flag
    /// atom has already been resolved to a `trace_flags` bitmask (an
    /// unresolvable flag is dropped, mirroring OTP's `FAIL_TERM` no-op), so the
    /// L6 trace layer applies them without flag-table knowledge.
    pub flag_ops: Vec<TraceFlagOp>,
}

/// One resolved `{enable_trace, _}` / `{disable_trace, _}` action: a set/clear of
/// a `trace_flags` bitmask on the calling process or a named target.
///
/// The flag atom is already resolved to bits (by the interpreter, which owns the
/// flag table); the target is `None` for the 2-arg self form or the process-spec
/// term (a pid) for the 3-arg form. OTP: `matchEnableTrace` / `matchDisableTrace`
/// (+ `2` variants), `erl_db_util.c:2824-2879`.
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
/// GC and scheduler paths in `erl_gc.c` and `beam_common.c`.
#[derive(Debug, Clone, Default)]
pub struct SystemMonitorSnapshot {
    /// Monitor destination PID. `None` when no system monitor is configured.
    pub pid: Option<ErlPid>,
    /// `{large_heap, N}` threshold in words. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_large_heap` (`erl_process.c:434`).
    pub large_heap: usize,
    /// `{long_gc, N}` threshold in milliseconds. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_long_gc` (`erl_process.c:432`).
    pub long_gc_ms: u64,
    /// `{long_schedule, N}` threshold in milliseconds. `0` means not configured.
    ///
    /// OTP: `erts_system_monitor_long_schedule` (`erl_process.c:433`).
    pub long_schedule_ms: u64,

    /// `{long_message_queue, {Off, On}}` high (enable) watermark in messages.
    ///
    /// `0` means `long_message_queue` is not configured. When configured this is
    /// the `On` element of the `{Off, On}` tuple: a process whose mailbox length
    /// reaches or exceeds this value (while armed-HIGH) fires
    /// `{monitor, Pid, long_message_queue, true}`.
    ///
    /// OTP: `erts_system_monitor_long_msgq_on` (`erl_process.c:435`).
    pub long_msgq_on: usize,

    /// `{long_message_queue, {Off, On}}` low (disable) watermark in messages.
    ///
    /// Only meaningful when `long_msgq_on > 0`. This is the `Off` element of the
    /// `{Off, On}` tuple: a process whose mailbox length falls to or below this
    /// value (while armed-LOW) fires `{monitor, Pid, long_message_queue, false}`.
    ///
    /// OTP: `erts_system_monitor_long_msgq_off` (`erl_process.c:438`).
    pub long_msgq_off: usize,

    /// `busy_port` boolean flag.
    ///
    /// When set, a process suspended trying to send to a busy port fires
    /// `{monitor, SusPid, busy_port, Port}`. DREAM has no port output-queue
    /// back-pressure (no busy-queue watermark, no send-suspension), so the
    /// trigger condition never arises today; the flag is parsed and round-tripped
    /// for BEAM-compat of the option surface and the emit helper is wired for the
    /// future port-back-pressure mechanism (`dreamvm-sched`'s
    /// `build_busy_port_monitor_msg`).
    ///
    /// OTP: `system_monitor.flags.busy_port` (`erl_bif_trace.c:166`).
    pub busy_port: bool,

    /// `busy_dist_port` boolean flag.
    ///
    /// The distribution-port equivalent of [`Self::busy_port`]; same DREAM
    /// no-trigger rationale.
    ///
    /// OTP: `system_monitor.flags.busy_dist_port` (`erl_bif_trace.c:167`).
    pub busy_dist_port: bool,
}
