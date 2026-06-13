//! Per-process trace flag constants.
//!
//! Mirrors OTP's `F_TRACE_*` bitmask constants from `erl_process.h`.
//! These are stored in `dreamvm_process::ProcessFlags::trace_flags` (a `u32`)
//! and tested by the interpreter's call-event hook. Extracted from
//! `dreamvm-process/src/trace_flags.rs` into `dreamvm-trace` (observability
//! O8) so the flag types share a home with the registry + message builders.
//!
//! OTP source: `erts/emulator/beam/erl_process.h` lines 1731-1762.
//!
//! The timestamp-type bits occupy bits 0-2 (ERTS_TRACE_TS_TYPE_BITS = 3);
//! trace flags start at bit 3 via `F_TRACE_FLAG(N) = 1 << (3 + N)`.

/// Call tracing: emit `{trace, Pid, call, {M,F,A}}` when MFA is entered.
///
/// OTP: `F_TRACE_CALLS = F_TRACE_FLAG(7)` = 1 << 10.
pub const TRACE_CALLS: u32 = 1 << 10;

/// Return-to tracing: emit when a traced call returns to the caller.
///
/// OTP: `F_TRACE_RETURN_TO = F_TRACE_FLAG(13)` = 1 << 16.
pub const TRACE_RETURN_TO: u32 = 1 << 16;

/// Send tracing: emit `{trace, Pid, send, Msg, To}` on every send.
///
/// OTP: `F_TRACE_SEND = F_TRACE_FLAG(1)` = 1 << 4.
pub const TRACE_SEND: u32 = 1 << 4;

/// Receive tracing: emit `{trace, Pid, 'receive', Msg}` on receive.
///
/// OTP: `F_TRACE_RECEIVE = F_TRACE_FLAG(2)` = 1 << 5.
pub const TRACE_RECEIVE: u32 = 1 << 5;

/// Process events: spawn, exit, link, unlink, getting_linked, etc.
///
/// OTP: `F_TRACE_PROCS = F_TRACE_FLAG(8)` = 1 << 11.
pub const TRACE_PROCS: u32 = 1 << 11;

/// GC tracing: emit `{trace, Pid, gc_start/gc_end, Info}`.
///
/// OTP: `F_TRACE_GC = F_TRACE_FLAG(11)` = 1 << 14.
pub const TRACE_GC: u32 = 1 << 14;

/// Scheduler tracing: emit `{trace, Pid, in/out, {M,F,A}}`.
///
/// OTP: `F_TRACE_SCHED = F_TRACE_FLAG(10)` = 1 << 13.
pub const TRACE_SCHED: u32 = 1 << 13;

/// Arity-only flag: `call` events carry only `{M, F, A}` not full args.
///
/// OTP: `F_TRACE_ARITY_ONLY = F_TRACE_FLAG(12)` = 1 << 15.
pub const TRACE_ARITY_ONLY: u32 = 1 << 15;

/// Set-on-spawn: newly spawned children inherit the trace flags.
///
/// OTP: `F_TRACE_SOS = F_TRACE_FLAG(3)` = 1 << 6.
pub const TRACE_SOS: u32 = 1 << 6;

/// Set-on-first-spawn: inherit trace on first spawn only.
///
/// OTP: `F_TRACE_SOS1 = F_TRACE_FLAG(4)` = 1 << 7.
pub const TRACE_SOS1: u32 = 1 << 7;

/// Set-on-link: inherit trace when linked.
///
/// OTP: `F_TRACE_SOL = F_TRACE_FLAG(5)` = 1 << 8.
pub const TRACE_SOL: u32 = 1 << 8;

/// Set-on-first-link: inherit on first link only.
///
/// OTP: `F_TRACE_SOL1 = F_TRACE_FLAG(6)` = 1 << 9.
pub const TRACE_SOL1: u32 = 1 << 9;

/// Scheduler-exit tracing: emit `{trace, Pid, in_exiting | out_exiting |
/// out_exited, MFA}` while an exiting process is scheduled in/out.
///
/// OTP: `F_TRACE_SCHED_EXIT = F_TRACE_FLAG(15)` = 1 << 18.
pub const TRACE_SCHED_EXIT: u32 = 1 << 18;

/// Silent tracing: while set, the process emits NO call/return/exception
/// trace messages. Toggled by the `{silent, Bool}` match-spec action.
///
/// OTP: `F_TRACE_SILENT = F_TRACE_FLAG(0)` = 1 << 3 (`erl_process.h`).
pub const TRACE_SILENT: u32 = 1 << 3;

// ---------------------------------------------------------------------------
// Timestamp-type bits (bits 0-2)
// ---------------------------------------------------------------------------
//
// OTP packs the trace timestamp TYPE into the low 3 bits of the same flags
// word (`ERTS_TRACE_TS_TYPE_BITS = 3`); the trace flags above start at bit 3
// via `F_TRACE_FLAG(N) = 1 << (3 + N)`. DREAM mirrors this exactly so the TS
// type can ride in `trace_flags` next to the event flags without a second
// field. The three types are mutually exclusive single-bit values; the
// timestamp form a trace message carries is decided by whichever of these is
// set when the message is built.
//
// OTP source: `erts/emulator/beam/erl_trace.h:32-43`
// (`ERTS_TRACE_FLG_*_TIMESTAMP`, `ERTS_TRACE_TS_TYPE_MASK`).

/// `timestamp` flag: events become `{trace_ts, ..., {MS, S, US}}` (the
/// `erlang:now/0`-shaped 3-tuple). OTP: `ERTS_TRACE_FLG_NOW_TIMESTAMP`.
pub const TRACE_TS_NOW: u32 = 1 << 0;

/// `strict_monotonic_timestamp` flag: events become `{trace_ts, ...,
/// {MonotonicTime, UniqueInteger}}`. OTP:
/// `ERTS_TRACE_FLG_STRICT_MONOTONIC_TIMESTAMP`.
pub const TRACE_TS_STRICT_MONOTONIC: u32 = 1 << 1;

/// `monotonic_timestamp` flag: events become `{trace_ts, ..., MonotonicTime}`
/// (a bare integer). OTP: `ERTS_TRACE_FLG_MONOTONIC_TIMESTAMP`.
pub const TRACE_TS_MONOTONIC: u32 = 1 << 2;

/// Mask covering the three timestamp-type bits.
///
/// OTP: `ERTS_TRACE_TS_TYPE_MASK = (1 << ERTS_TRACE_TS_TYPE_BITS) - 1`.
pub const TRACE_TS_TYPE_MASK: u32 = TRACE_TS_NOW | TRACE_TS_STRICT_MONOTONIC | TRACE_TS_MONOTONIC;

/// Extract the timestamp-type bits from a flags word.
///
/// Returns one of `0` (no timestamp), [`TRACE_TS_NOW`],
/// [`TRACE_TS_STRICT_MONOTONIC`], or [`TRACE_TS_MONOTONIC`]. When more than one
/// bit is set (which `erlang:trace/3` does not produce -- the timestamp atoms
/// are mutually exclusive), the least-significant flag wins, matching OTP's
/// `ts_type & -ts_type` "least significant flag" rule in `patch_ts_size`
/// (`erl_trace.c:243`).
#[inline]
pub fn ts_type(flags: u32) -> u32 {
    let bits = flags & TRACE_TS_TYPE_MASK;
    bits & bits.wrapping_neg()
}

/// Bitmask of all tracee-settable flags.
///
/// OTP: `TRACEE_FLAGS` from `erl_process.h`.
pub const TRACEE_FLAGS: u32 = TRACE_PROCS
    | TRACE_CALLS
    | TRACE_SOS
    | TRACE_SOS1
    | TRACE_RECEIVE
    | TRACE_SOL
    | TRACE_SOL1
    | TRACE_SEND
    | TRACE_SCHED
    | TRACE_SCHED_EXIT
    | TRACE_GC
    | TRACE_ARITY_ONLY
    | TRACE_RETURN_TO;

/// Parse an atom name to the corresponding trace flag constant.
///
/// Returns `None` for unknown flag atoms. Used by `erlang:trace/3` to
/// decode the `FlagList` argument.
pub fn flag_from_atom(name: &str) -> Option<u32> {
    match name {
        "call" => Some(TRACE_CALLS),
        "return_to" => Some(TRACE_RETURN_TO),
        "send" => Some(TRACE_SEND),
        "receive" => Some(TRACE_RECEIVE),
        "procs" => Some(TRACE_PROCS),
        "gc" => Some(TRACE_GC),
        "running" | "scheduler" => Some(TRACE_SCHED),
        "exiting" => Some(TRACE_SCHED_EXIT),
        "arity" => Some(TRACE_ARITY_ONLY),
        "set_on_spawn" => Some(TRACE_SOS),
        "set_on_first_spawn" => Some(TRACE_SOS1),
        "set_on_link" => Some(TRACE_SOL),
        "set_on_first_link" => Some(TRACE_SOL1),
        // Timestamp-type flags occupy the low 3 bits (see `ts_type`). OTP
        // treats them as ordinary entries in the trace `FlagList`; setting one
        // turns every event tuple into the `{trace_ts, ..., Timestamp}` form.
        // `cpu_timestamp` is v0.6-OUT per ADR 0016 -- it is NOT decoded here,
        // so `erlang:trace(_, true, [cpu_timestamp])` leaves the TS bits clear
        // (no timestamp), the loud-`notsup` stance the ADR records.
        "timestamp" => Some(TRACE_TS_NOW),
        "monotonic_timestamp" => Some(TRACE_TS_MONOTONIC),
        "strict_monotonic_timestamp" => Some(TRACE_TS_STRICT_MONOTONIC),
        // Ignore known but unsupported modifier-only atoms gracefully.
        "silent" => None,
        "all" => Some(TRACEE_FLAGS),
        _ => None,
    }
}

/// Build the flag atom name list for `trace_info(..., flags)` read-back.
///
/// Returns the sorted set of flag names that are currently set in `flags`.
pub fn flags_to_atoms(flags: u32) -> Vec<&'static str> {
    let mut out = Vec::new();
    if flags & TRACE_CALLS != 0 {
        out.push("call");
    }
    if flags & TRACE_RETURN_TO != 0 {
        out.push("return_to");
    }
    if flags & TRACE_SEND != 0 {
        out.push("send");
    }
    if flags & TRACE_RECEIVE != 0 {
        out.push("receive");
    }
    if flags & TRACE_PROCS != 0 {
        out.push("procs");
    }
    if flags & TRACE_GC != 0 {
        out.push("gc");
    }
    if flags & TRACE_SCHED != 0 {
        out.push("running");
    }
    if flags & TRACE_SCHED_EXIT != 0 {
        out.push("exiting");
    }
    if flags & TRACE_ARITY_ONLY != 0 {
        out.push("arity");
    }
    if flags & TRACE_SOS != 0 {
        out.push("set_on_spawn");
    }
    if flags & TRACE_SOS1 != 0 {
        out.push("set_on_first_spawn");
    }
    if flags & TRACE_SOL != 0 {
        out.push("set_on_link");
    }
    if flags & TRACE_SOL1 != 0 {
        out.push("set_on_first_link");
    }
    // Timestamp-type flags read back as their atoms (the low 3 bits).
    if flags & TRACE_TS_NOW != 0 {
        out.push("timestamp");
    }
    if flags & TRACE_TS_STRICT_MONOTONIC != 0 {
        out.push("strict_monotonic_timestamp");
    }
    if flags & TRACE_TS_MONOTONIC != 0 {
        out.push("monotonic_timestamp");
    }
    out
}
