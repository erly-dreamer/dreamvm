//! Typed event shape for fprof trace files.
//!
//! Variants mirror the `trace_ts` tags consumed by
//! `fprof:trace_handler/4` (`fprof.erl:2345-2547`).

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid};
use rizer_trace_events::{ExceptionClass, Timestamp};

/// MFA in arity form. Source-compatible alias for [`rizer_symbols::Mfa`]
/// during the transition window per ADR 0019. Consumers can migrate to
/// `rizer_symbols::Mfa` directly; this alias will be removed once they do.
pub use rizer_symbols::Mfa as FprofMfa;

/// One event from an fprof trace file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofEvent {
    /// `{trace_ts, Pid, call, MFA, {cp, CP}, TS}`. Distinct
    /// from a plain trace-file call record by the `{cp, CP}`
    /// element (a 6-tuple instead of 5). `caller` is `None`
    /// when the trace shows the call was made from the top of
    /// the stack (`{cp, undefined}`).
    Call {
        /// The traced process.
        pid: Pid,
        /// The function being called.
        callee: FprofMfa,
        /// The call-stack return address (`{cp, CP}`). `None` when the trace
        /// shows the call was made from top-of-stack (`{cp, undefined}`).
        caller: Option<FprofMfa>,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, return_to, MFA | undefined, TS}`.
    /// `target == None` matches the `undefined` shape
    /// (return to top-of-stack).
    ReturnTo {
        /// The traced process.
        pid: Pid,
        /// The function being returned to, or `None` for top-of-stack.
        target: Option<FprofMfa>,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, in, MFA | 0, TS}`. The scheduler ran
    /// the process; `mfa == None` matches `0` (process
    /// scheduled at top-level).
    In {
        /// The traced process.
        pid: Pid,
        /// Function being scheduled in, or `None` for top-level scheduling.
        mfa: Option<FprofMfa>,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, out, MFA | 0, TS}`.
    Out {
        /// The traced process.
        pid: Pid,
        /// Function being scheduled out, or `None` for top-level scheduling.
        mfa: Option<FprofMfa>,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, gc_*_start, Info, TS}`. `Info` is the
    /// raw OTP-supplied descriptor (heap and stack sizes
    /// etc.); preserved verbatim.
    GcStart {
        /// The traced process.
        pid: Pid,
        /// Minor, major, or unspecified GC.
        kind: GcKind,
        /// Raw OTP-supplied GC descriptor (heap/stack sizes etc.).
        info: Term,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, gc_*_end, Info, TS}`.
    GcEnd {
        /// The traced process.
        pid: Pid,
        /// Minor, major, or unspecified GC.
        kind: GcKind,
        /// Raw OTP-supplied GC descriptor (heap/stack sizes etc.).
        info: Term,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, spawned, Parent, MFArgs, TS}` on
    /// OTP 19 and later, or `{trace_ts, Pid, spawn, Child,
    /// MFArgs, TS}` pre-OTP-19 (where the tracer pid is the
    /// parent and the `Child` slot is the new pid). Both
    /// shapes decode here: `pid` is the new process and
    /// `parent` is the spawning process.
    Spawned {
        /// The newly spawned process.
        pid: Pid,
        /// The spawning (parent) process.
        parent: Pid,
        /// Initial call MFA (arity or arg-list form depending on flags).
        init: FprofMfaArgs,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, exception_from, {M,F,A}, {Class,Value}, TS}`.
    /// The process raised an exception while executing `mfa`. `class`
    /// is one of `error`, `exit`, `throw` (or an unrecognised atom for
    /// forward-compatibility); `value` is the raw exception term.
    ///
    /// Routing to `FprofEvent::Unknown` before this variant existed
    /// silently corrupted aggregation engines: the function was never
    /// popped from the call stack, so all subsequent OWN/ACC
    /// accumulation on that process was wrong. The proper variant lets
    /// the engine pop the call stack on exception.
    ExceptionFrom {
        /// The traced process.
        pid: Pid,
        /// The function from which the exception was thrown.
        mfa: FprofMfa,
        /// Exception class (`error`, `exit`, `throw`, or unknown).
        class: ExceptionClass,
        /// Exception value (raw term).
        value: Term,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, exit, Reason, TS}`.
    Exit {
        /// The exiting process.
        pid: Pid,
        /// Exit reason (raw term).
        reason: Term,
        /// Event timestamp.
        timestamp: Timestamp,
    },

    /// Framing-level drop (op==1 frame) or in-band
    /// `{drop, N}` term: `N` trace messages were dropped
    /// under load. Surfaced as a typed variant so consumers
    /// can detect timing-invalidating gaps.
    Drop {
        /// Number of dropped trace messages.
        dropped: u32,
    },

    /// `trace_ts` event with an unrecognised tag, or any
    /// other term shape this crate does not model. Preserved
    /// verbatim. Forward-compatible with future OTP additions
    /// without forcing a `FprofError` on otherwise-decodable
    /// files.
    Unknown {
        /// The raw ETF term that was not recognised.
        term: Term,
    },
}

/// GC variant. fprof emits three name pairs across OTP
/// versions; this crate folds them into a single `kind` slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcKind {
    /// `gc_minor_start` / `gc_minor_end` (OTP >= 20).
    Minor,
    /// `gc_major_start` / `gc_major_end` (OTP >= 20).
    Major,
    /// `gc_start` / `gc_end` (OTP < 20, or non-generational
    /// runtimes).
    Unspecified,
}

/// MFA-or-MFArgs. fprof's recording flags include `arity`
/// (default-on for trace recording, default-off for spawn
/// records); both shapes appear, depending on the call site
/// and the recording flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofMfaArgs {
    /// `{Module, Function, Arity}`.
    Arity(FprofMfa),
    /// `{Module, Function, ArgList}`. The arg list is
    /// preserved as raw [`Term`]s; consumers wanting typed
    /// argument projection can walk it themselves.
    Args {
        /// Module atom.
        module: Atom,
        /// Function atom.
        function: Atom,
        /// Argument list as raw ETF terms.
        args: Vec<Term>,
    },
}
