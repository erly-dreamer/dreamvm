//! Per-process trace flag constants.
//!
//! Mirrors OTP's `F_TRACE_*` bitmask constants from `erl_process.h`.
//! These are stored in `ProcessFlags::trace_flags` (a `u32`) and tested
//! by the interpreter's call-event hook.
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

/// Silent tracing: while set, the process emits NO call/return/exception
/// trace messages. Toggled by the `{silent, Bool}` match-spec action.
///
/// OTP: `F_TRACE_SILENT = F_TRACE_FLAG(0)` = 1 << 3 (`erl_process.h`).
pub const TRACE_SILENT: u32 = 1 << 3;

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
        "arity" => Some(TRACE_ARITY_ONLY),
        "set_on_spawn" => Some(TRACE_SOS),
        "set_on_first_spawn" => Some(TRACE_SOS1),
        "set_on_link" => Some(TRACE_SOL),
        "set_on_first_link" => Some(TRACE_SOL1),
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
    out
}
