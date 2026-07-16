//! `erlang:system_profile/2` message emission.
//!
//! `erlang:system_profile(ProfilerPid, Options)` registers a profiler process
//! that receives `{profile, ...}` messages when the requested activities occur.
//! The config store + the `system_profile/0,2` BIFs live in [`crate::trace`];
//! this module is the *emitter* -- it reads the registered target via
//! [`crate::trace::system_profile_target`] and delivers the profile messages to
//! the profiler process. The scheduler (`dreamvm-sched`) calls these emit
//! helpers at the process- and scheduler-activity transition points.
//!
//! ## Message shapes (OTP, pinned to 29.0.1)
//!
//! `runnable_procs` (`erts/emulator/beam/erl_trace.c::profile_runnable_proc`,
//! `TUPLE5`):
//!
//! ```text
//! {profile, Pid, Activity, {Module, Function, Arity} | 0, Ts}
//! ```
//!
//! `Activity` is `active` (a previously-inactive process became runnable /
//! scheduled in) or `inactive` (a running process was scheduled out and is no
//! longer runnable). The 4th element is the process's current `{M,F,A}` or the
//! integer `0` when no current MFA is known.
//!
//! `scheduler` (`erts/emulator/beam/erl_trace.c::profile_scheduler`, `TUPLE6`):
//!
//! ```text
//! {profile, scheduler, SchedulerId, Activity, NoOfActiveSchedulers, Ts}
//! ```
//!
//! `Ts` is the timestamp in the configured form (default `{MegaSecs, Secs,
//! MicroSecs}` -- OTP's `erts_system_profile_ts_type` defaults to
//! `ERTS_TRACE_FLG_NOW_TIMESTAMP`, `erl_process.c:450`). `monotonic_timestamp`
//! and `strict_monotonic_timestamp` options select the integer / `{Mono,
//! Unique}` forms, reusing the same timestamp builder as the trace surface.
//!
//! ## Timestamp is mandatory in the profile tuple
//!
//! Unlike trace messages (where the timestamp element only appears when a `*_ts`
//! flag is set), the `{profile, ...}` tuple *always* carries a timestamp slot
//! (`profile_runnable_proc` / `profile_scheduler` always write element N). When
//! no timestamp option was given, OTP still uses the default NOW form. So the
//! emitter always appends a timestamp, defaulting to `TRACE_TS_NOW`.

use dreamvm_process::ProcessTable;
use dreamvm_term::{Pid as DreamPid, ReprView, Term};
use dreamvm_trace::flags as trace_flags;
use dreamvm_trace::message::timestamp_term;
use erly_symbols::{Atom, Pid as ErlPid};

use crate::vm_registries::VmRegistries;

/// Intern a named atom term.
fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static profile atom"))
}

/// Resolve the timestamp-type bit selected by the `system_profile/2` option
/// list. OTP defaults to the NOW (`{MS,S,US}`) form when no timestamp option is
/// present; `monotonic_timestamp` / `strict_monotonic_timestamp` select the
/// alternate forms (`erl_bif_trace.c:3843-3850`).
fn ts_type_from_options(options: &Term) -> u32 {
    let mut cur = options.clone();
    while let ReprView::Cons(head, cell_t) = cur.view() {
        if let ReprView::Atom(a) = head.view() {
            match a.atom().as_str() {
                "monotonic_timestamp" => return trace_flags::TRACE_TS_MONOTONIC,
                "strict_monotonic_timestamp" => return trace_flags::TRACE_TS_STRICT_MONOTONIC,
                "timestamp" => return trace_flags::TRACE_TS_NOW,
                _ => {}
            }
        }
        let tail = cell_t.clone();
        cur = tail;
    }
    // Default: the NOW triple form (OTP `erts_system_profile_ts_type` default).
    trace_flags::TRACE_TS_NOW
}

/// True if `options` requests the given activity atom (e.g. `runnable_procs`,
/// `scheduler`). The option list is a flat list of atoms.
fn options_request(options: &Term, activity: &str) -> bool {
    let mut cur = options.clone();
    while let ReprView::Cons(head, cell_t) = cur.view() {
        if let ReprView::Atom(a) = head.view()
            && a.atom().as_str() == activity
        {
            return true;
        }
        let tail = cell_t.clone();
        cur = tail;
    }
    false
}

/// Build the timestamp term for a profile message. Always present (the profile
/// tuple has a dedicated timestamp slot), defaulting to the NOW form.
fn profile_timestamp(ts_type: u32) -> Term {
    timestamp_term(ts_type).unwrap_or_else(|| {
        // `ts_type` is always one of the three valid forms here, so this branch
        // is unreachable in practice; fall back to NOW defensively.
        timestamp_term(trace_flags::TRACE_TS_NOW).expect("NOW timestamp form is always buildable")
    })
}

/// `true` if a profiler is registered with `runnable_procs` requested. The
/// scheduler checks this before building the (possibly non-trivial) `{M,F,A}`
/// `where` term, so the hot path pays nothing when no profiler is attached.
pub fn runnable_procs_active(vm: &VmRegistries) -> bool {
    // Cheap gate first: the common case (no profiler attached) pays one relaxed
    // atomic load instead of an RwLock read + two clones. Called per schedule
    // event, so this is the hot one.
    if !crate::trace::system_profile_is_active_on(vm) {
        return false;
    }
    crate::trace::system_profile_target_on(vm)
        .map(|(_, opts)| options_request(&opts, "runnable_procs"))
        .unwrap_or(false)
}

/// Emit a `runnable_procs` profile message:
/// `{profile, Pid, Activity, Where, Ts}`.
///
/// `activity` is `"active"` or `"inactive"`. `where_term` is the process's
/// current `{M, F, A}` tuple, or the integer `0` when no current MFA is
/// resolvable (OTP's `am_undefined` -> `make_small(0)` fallback). The caller
/// builds `where_term`; passing the `undefined` atom is normalised to `0` here
/// so a scheduler that has only `mfa_term_at_ip` (which yields `undefined`) gets
/// the OTP-faithful `0`.
///
/// No-op unless a profiler is registered and `runnable_procs` was requested.
///
/// OTP: `erts/emulator/beam/erl_trace.c::profile_runnable_proc`.
pub fn emit_runnable_proc(
    vm: &VmRegistries,
    table: &mut ProcessTable,
    pid: &ErlPid,
    activity: &str,
    where_term: Term,
) {
    if !crate::trace::system_profile_is_active_on(vm) {
        return;
    }
    let Some((profiler, options)) = crate::trace::system_profile_target_on(vm) else {
        return;
    };
    if !options_request(&options, "runnable_procs") {
        return;
    }
    // Normalise the `undefined` atom to the integer 0 (OTP's no-MFA form).
    let where_term = match where_term.view() {
        ReprView::Atom(a) if a.atom().as_str() == "undefined" => Term::int(0),
        _ => where_term,
    };
    let ts = profile_timestamp(ts_type_from_options(&options));
    let msg = Term::tuple(vec![
        atom("profile"),
        Term::pid(DreamPid::new(pid.clone())),
        atom(activity),
        where_term,
        ts,
    ]);
    // The profiler is VM-wide and may live on a sibling scheduler. Routed
    // delivery also wakes it when it is parked on `receive`.
    table.deliver_routed(&profiler, msg);
}

/// Emit a `scheduler` profile message:
/// `{profile, scheduler, SchedulerId, Activity, ActiveCount, Ts}`.
///
/// `activity` is `"active"` or `"inactive"`. `active_count` is the number of
/// schedulers currently active after this transition.
///
/// No-op unless a profiler is registered and `scheduler` was requested.
///
/// OTP: `erts/emulator/beam/erl_trace.c::profile_scheduler`.
pub fn emit_scheduler(
    vm: &VmRegistries,
    table: &mut ProcessTable,
    scheduler_id: u32,
    activity: &str,
    active_count: u32,
) {
    if !crate::trace::system_profile_is_active_on(vm) {
        return;
    }
    let Some((profiler, options)) = crate::trace::system_profile_target_on(vm) else {
        return;
    };
    if !options_request(&options, "scheduler") {
        return;
    }
    let ts = profile_timestamp(ts_type_from_options(&options));
    let msg = Term::tuple(vec![
        atom("profile"),
        atom("scheduler"),
        Term::int(scheduler_id as i64),
        atom(activity),
        Term::int(active_count as i64),
        ts,
    ]);
    // Scheduler activity is VM-wide; the registered profiler need not be in
    // this scheduler's local process table.
    table.deliver_routed(&profiler, msg);
}
