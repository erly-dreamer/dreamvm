//! Per-process trace flag constants.
//!
//! These mirror the `F_TRACE_*` bitmask constants OTP stores in the
//! per-process trace-flag word. They live beside the trace registry and
//! message builders so every trace consumer tests the same bits. The
//! timestamp-type bits occupy bits 0-2; trace event flags start at bit 3.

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
/// OTP: `F_TRACE_SCHED_EXIT = F_TRACE_FLAG(21)` = 1 << 24.
pub const TRACE_SCHED_EXIT: u32 = 1 << 24;

/// Silent tracing: while set, the process emits NO call/return/exception
/// trace messages. Toggled by the `{silent, Bool}` match-spec action.
///
/// OTP: `F_TRACE_SILENT = F_TRACE_FLAG(14)` = 1 << 17.
pub const TRACE_SILENT: u32 = 1 << 17;

/// Port process events: spawn/exit/link/unlink/open/closed on ports. The port
/// equivalent of [`TRACE_PROCS`]. Accepted by `erlang:trace/3` as `ports`.
///
/// DREAM has no first-class port-as-scheduled-entity surface, so this flag is
/// stored and round-tripped through `trace_info(_, flags)` for option-surface
/// BEAM-compat; the port lifecycle events are emitted where DREAM models ports.
///
/// OTP: `F_TRACE_PORTS = F_TRACE_FLAG(19)` = 1 << 22.
pub const TRACE_PORTS: u32 = 1 << 22;

/// Virtual-scheduling trace of processes: `in`/`out` when a process is
/// scheduled in/out (the `running_procs` flag). Distinct from [`TRACE_SCHED`]
/// (`running`), which OTP keeps as a separate bit for back-compat even though
/// the two overlap for processes.
///
/// OTP: `F_TRACE_SCHED_PROCS = F_TRACE_FLAG(18)` = 1 << 21.
pub const TRACE_SCHED_PROCS: u32 = 1 << 21;

/// Virtual-scheduling trace of ports (the `running_ports` flag): `in`/`out`
/// when a port is scheduled in/out. Same DREAM port-surface bound as
/// [`TRACE_PORTS`].
///
/// OTP: `F_TRACE_SCHED_PORTS = F_TRACE_FLAG(17)` = 1 << 20.
pub const TRACE_SCHED_PORTS: u32 = 1 << 20;

/// Scheduler-id flag (`scheduler_id`): when set, scheduler in/out events carry
/// the scheduler number as an extra element. DREAM is single-scheduler, so the
/// reported id is always `1`; the flag is accepted and round-tripped.
///
/// OTP: `F_TRACE_SCHED_NO = F_TRACE_FLAG(20)` = 1 << 23.
pub const TRACE_SCHED_NO: u32 = 1 << 23;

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
/// [`TRACE_TS_STRICT_MONOTONIC`], or [`TRACE_TS_MONOTONIC`]. When more than
/// one bit is set (which `erlang:trace/3` does not produce, since the
/// timestamp atoms are mutually exclusive), the least-significant flag wins,
/// matching OTP's `patch_ts_size` rule.
#[inline]
pub fn ts_type(flags: u32) -> u32 {
    let bits = flags & TRACE_TS_TYPE_MASK;
    bits & bits.wrapping_neg()
}

/// Bitmask of all tracee-settable flags: the set `erlang:trace(_, _, [all])`
/// turns on. Includes the timestamp-type bits, so `[all]` reads back with all
/// three timestamp atoms present, matching OTP.
///
/// OTP: `TRACEE_FLAGS`.
pub const TRACEE_FLAGS: u32 = TRACE_PROCS
    | TRACE_CALLS
    | TRACE_SOS
    | TRACE_SOS1
    | TRACE_RECEIVE
    | TRACE_SOL
    | TRACE_SOL1
    | TRACE_SEND
    | TRACE_SCHED
    | TRACE_TS_TYPE_MASK
    | TRACE_GC
    | TRACE_ARITY_ONLY
    | TRACE_RETURN_TO
    | TRACE_SILENT
    | TRACE_SCHED_PROCS
    | TRACE_PORTS
    | TRACE_SCHED_PORTS
    | TRACE_SCHED_NO
    | TRACE_SCHED_EXIT;

/// Parse an atom name to the corresponding trace flag bitmask.
///
/// Returns `None` for unknown flag atoms. Used by `erlang:trace/3` to decode
/// the `FlagList` argument. The accepted atom set mirrors OTP's
/// `erts_trace_flag2bit`: atoms outside it return `None`, which the
/// `erlang:trace/3` flag-list parser turns into `badarg`. Note that `gc` is
/// rejected (the atom is `garbage_collection`) and `scheduler` is rejected
/// (the atom is `running`).
pub fn flag_from_atom(name: &str) -> Option<u32> {
    match name {
        "call" => Some(TRACE_CALLS),
        "return_to" => Some(TRACE_RETURN_TO),
        "send" => Some(TRACE_SEND),
        "receive" => Some(TRACE_RECEIVE),
        "procs" => Some(TRACE_PROCS),
        "ports" => Some(TRACE_PORTS),
        "garbage_collection" => Some(TRACE_GC),
        "running" => Some(TRACE_SCHED),
        "running_procs" => Some(TRACE_SCHED_PROCS),
        "running_ports" => Some(TRACE_SCHED_PORTS),
        "scheduler_id" => Some(TRACE_SCHED_NO),
        "exiting" => Some(TRACE_SCHED_EXIT),
        "arity" => Some(TRACE_ARITY_ONLY),
        "silent" => Some(TRACE_SILENT),
        "set_on_spawn" => Some(TRACE_SOS),
        "set_on_first_spawn" => Some(TRACE_SOS1),
        "set_on_link" => Some(TRACE_SOL),
        "set_on_first_link" => Some(TRACE_SOL1),
        // Timestamp-type flags occupy the low 3 bits (see `ts_type`). OTP
        // treats them as ordinary entries in the trace `FlagList`; setting one
        // turns every event tuple into the `{trace_ts, ..., Timestamp}` form.
        // `cpu_timestamp` is unsupported per ADR 0016 and is not decoded here,
        // so `erlang:trace(_, true, [cpu_timestamp])` raises `badarg`, the
        // loud-`notsup` stance the ADR records (OTP accepts it only with the
        // hardware CPU-timestamp capability; without it OTP also raises).
        "timestamp" => Some(TRACE_TS_NOW),
        "monotonic_timestamp" => Some(TRACE_TS_MONOTONIC),
        "strict_monotonic_timestamp" => Some(TRACE_TS_STRICT_MONOTONIC),
        "all" => Some(TRACEE_FLAGS),
        _ => None,
    }
}

/// Build the flag atom name list for `trace_info(..., flags)` read-back, in
/// OTP's exact emission order.
///
/// OTP's `build_trace_flags_term` CONSes each set flag onto the front of the
/// list in a fixed sequence, so the final list is the REVERSE of that
/// sequence. The `trace_info_pid_item` caller reverses this `Vec` when it
/// builds the cons list, so this `Vec` must follow OTP's `ERTS_TFLAG__`
/// ordering for the resulting list to be byte-identical to OTP.
///
/// Sequence (OTP `ERTS_TFLAG__` order): timestamp, strict_monotonic_timestamp,
/// monotonic_timestamp, send, receive, set_on_spawn, call, procs,
/// set_on_first_spawn, set_on_link, set_on_first_link, running, exiting,
/// garbage_collection, arity, return_to, silent, scheduler_id, ports,
/// running_ports, running_procs.
pub fn flags_to_atoms(flags: u32) -> Vec<&'static str> {
    flag_atoms(flags).collect()
}

/// Iterate the canonical OTP flag names in their trace-info order.
#[must_use]
pub fn flag_atoms(flags: u32) -> impl DoubleEndedIterator<Item = &'static str> {
    [
        (TRACE_TS_NOW, "timestamp"),
        (TRACE_TS_STRICT_MONOTONIC, "strict_monotonic_timestamp"),
        (TRACE_TS_MONOTONIC, "monotonic_timestamp"),
        (TRACE_SEND, "send"),
        (TRACE_RECEIVE, "receive"),
        (TRACE_SOS, "set_on_spawn"),
        (TRACE_CALLS, "call"),
        (TRACE_PROCS, "procs"),
        (TRACE_SOS1, "set_on_first_spawn"),
        (TRACE_SOL, "set_on_link"),
        (TRACE_SOL1, "set_on_first_link"),
        (TRACE_SCHED, "running"),
        (TRACE_SCHED_EXIT, "exiting"),
        (TRACE_GC, "garbage_collection"),
        (TRACE_ARITY_ONLY, "arity"),
        (TRACE_RETURN_TO, "return_to"),
        (TRACE_SILENT, "silent"),
        (TRACE_SCHED_NO, "scheduler_id"),
        (TRACE_PORTS, "ports"),
        (TRACE_SCHED_PORTS, "running_ports"),
        (TRACE_SCHED_PROCS, "running_procs"),
    ]
    .into_iter()
    .filter_map(move |(bit, name)| (flags & bit != 0).then_some(name))
}

/// OTP's flags shared by process and Port tracees.
/// Corresponds to ERTS_TRACEE_MODIFIER_FLAGS in erl_process.h.
pub const TRACEE_MODIFIER_FLAGS: u32 =
    TRACE_SILENT | TRACE_TS_TYPE_MASK | TRACE_SCHED_NO | TRACE_RECEIVE | TRACE_SEND;
/// OTP's complete Port tracee mask, including shared modifiers.
pub const PORT_TRACEE_FLAGS: u32 = TRACEE_MODIFIER_FLAGS | TRACE_PORTS | TRACE_SCHED_PORTS;
/// OTP's complete process tracee mask, excluding Port-only events.
pub const PROCESS_TRACEE_FLAGS: u32 = (TRACEE_FLAGS & !PORT_TRACEE_FLAGS) | TRACEE_MODIFIER_FLAGS;
