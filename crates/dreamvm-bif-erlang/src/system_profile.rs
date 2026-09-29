//! `erlang:system_profile/2` message emission.
//!
//! `erlang:system_profile(ProfilerPid, Options)` registers a profiler process
//! that receives `{profile, ...}` messages when the requested activities occur.
//! The config store + the `system_profile/0,2` BIFs live in [`crate::trace`];
//! this module is the emitter: it reads the registered target via
//! [`crate::trace::system_profile_target`] and delivers the profile messages to
//! the profiler process. The scheduler (`dreamvm-sched`) calls these emit
//! helpers at the process- and scheduler-activity transition points.
//!
//! ## Message shapes (OTP, pinned to 29.0.5)
//!
//! `runnable_procs` (`profile_runnable_proc`, `TUPLE5`):
//!
//! ```text
//! {profile, Pid, Activity, {Module, Function, Arity} | 0, Ts}
//! ```
//!
//! `Activity` is `active` (a previously-inactive process became runnable or
//! scheduled in) or `inactive` (a running process was scheduled out and is no
//! longer runnable). The 4th element is the process's current `{M,F,A}` or the
//! integer `0` when no current MFA is known.
//!
//! `scheduler` (`profile_scheduler`, `TUPLE6`):
//!
//! ```text
//! {profile, scheduler, SchedulerId, Activity, NoOfActiveSchedulers, Ts}
//! ```
//!
//! `Ts` is the timestamp in the configured form (default `{MegaSecs, Secs,
//! MicroSecs}`; OTP's `erts_system_profile_ts_type` defaults to
//! `ERTS_TRACE_FLG_NOW_TIMESTAMP`). `monotonic_timestamp` and
//! `strict_monotonic_timestamp` options select the integer and `{Mono,
//! Unique}` forms, reusing the same timestamp builder as the trace surface.
//!
//! ## Timestamp is mandatory in the profile tuple
//!
//! Unlike trace messages (where the timestamp element only appears when a `*_ts`
//! flag is set), the `{profile, ...}` tuple *always* carries a timestamp slot
//! (`profile_runnable_proc` / `profile_scheduler` always write element N). When
//! no timestamp option was given, OTP still uses the default NOW form. So the
//! emitter always appends a timestamp, defaulting to `TRACE_TS_NOW`.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_trace::flags as trace_flags;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_trace::message::timestamp_term;
use erly_symbols::Atom;

use crate::vm_registries::VmRegistries;

/// Intern a named atom term.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static profile atom"))
}

/// Resolve the timestamp-type bit selected by the `system_profile/2` option
/// list. OTP defaults to the NOW (`{MS,S,US}`) form when no timestamp option is
/// present; `monotonic_timestamp` / `strict_monotonic_timestamp` select the
/// alternate forms (`erl_bif_trace.c:3843-3850`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_runnable_proc(
    vm: &VmRegistries,
    table: &mut dreamvm_process::ResidentOps<'_>,
    pid: &dreamvm_term::Pid,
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
    let Some(pid) = table.resident_pid(pid) else {
        return;
    };
    let msg = Term::tuple(vec![
        atom("profile"),
        Term::pid(pid),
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_scheduler(
    vm: &VmRegistries,
    table: &mut dreamvm_process::ResidentOps<'_>,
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
    // Scheduler activity is VM-wide; the registered profiler need not be
    // resident on this scheduler.
    table.deliver_routed(&profiler, msg);
}

/// Canonical current function retained without a process heap or code pointer.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug)]
pub struct SelectedProfileMfa {
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Function arity.
    pub arity: u32,
}

/// An OTP system-profile edge, retained through destination refusal.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug)]
pub enum SelectedProfileKind {
    /// A process became runnable or ceased to be runnable.
    RunnableProcess {
        /// Exact source process.
        pid: dreamvm_term::Pid,
        /// `true` for `active`, `false` for `inactive`.
        active: bool,
        /// Current function or OTP's integer-zero fallback.
        mfa: Option<SelectedProfileMfa>,
    },
    /// A port became runnable or ceased to be runnable.
    RunnablePort {
        /// Exact source port.
        port: dreamvm_term::Port,
        /// `true` for `active`, `false` for `inactive`.
        active: bool,
    },
    /// A scheduler changed busy state.
    Scheduler {
        /// One-based scheduler identity.
        id: u32,
        /// `true` for `active`, `false` for `inactive`.
        active: bool,
        /// Active scheduler count after this edge.
        active_count: u32,
    },
}

/// Source-free profile event. OTP resolves its target when dispatching the
/// queued system message, so no receiver is captured with this edge.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug)]
pub struct SelectedProfileEvent {
    /// Event body, captured at the transition.
    pub kind: SelectedProfileKind,
    /// VM-wide capture order, shared with selected port workers.
    pub sequence: u64,
    /// Timestamp captured at the transition.
    pub timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedProfileEvent {
    /// Resolve the current receiver and apply OTP's source equals receiver
    /// self-drop rule. A closed target is cleared by the LiveSet or PortTable
    /// close observer before subsequent dispatch.
    #[must_use]
    pub fn receiver(
        &self,
        vm: &VmRegistries,
    ) -> Option<crate::vm_registries::SelectedSystemProfileTarget> {
        let config = vm
            .system_profile
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let receiver = &config.as_ref()?.target;
        match (&self.kind, receiver) {
            (
                SelectedProfileKind::RunnableProcess { pid, .. },
                crate::vm_registries::SelectedSystemProfileTarget::Process(target),
            ) if pid == target => None,
            (
                SelectedProfileKind::RunnablePort { port, .. },
                crate::vm_registries::SelectedSystemProfileTarget::Port(target),
            ) if port == target => None,
            _ => Some(receiver.clone()),
        }
    }

    /// Build the fixed profile tuple under the eventual receiving process.
    /// Rebuilding this immutable plan after refusal cannot replay an effect.
    pub fn destination_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>
    {
        let event = self.clone();
        dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let profile = builder.atom(Atom::known("profile"))?;
            let timestamp = selected_profile_timestamp(builder, event.timestamp)?;
            let result = match &event.kind {
                SelectedProfileKind::RunnableProcess { pid, active, mfa } => {
                    let pid = builder.pid(pid.clone())?;
                    let activity = selected_profile_activity(builder, *active)?;
                    let where_term = if let Some(mfa) = mfa {
                        let module = builder.atom(mfa.module.clone())?;
                        let function = builder.atom(mfa.function.clone())?;
                        let arity = builder.signed_integer(i64::from(mfa.arity))?;
                        builder.tuple(&[module, function, arity])?
                    } else {
                        builder.signed_integer(0)?
                    };
                    builder.tuple(&[profile, pid, activity, where_term, timestamp])?
                }
                SelectedProfileKind::RunnablePort { port, active } => {
                    let port = builder.port(port.clone())?;
                    let activity = selected_profile_activity(builder, *active)?;
                    let zero = builder.signed_integer(0)?;
                    builder.tuple(&[profile, port, activity, zero, timestamp])?
                }
                SelectedProfileKind::Scheduler {
                    id,
                    active,
                    active_count,
                } => {
                    let scheduler = builder.atom(Atom::known("scheduler"))?;
                    let id = builder.signed_integer(i64::from(*id))?;
                    let activity = selected_profile_activity(builder, *active)?;
                    let count = builder.signed_integer(i64::from(*active_count))?;
                    builder.tuple(&[profile, scheduler, id, activity, count, timestamp])?
                }
            };
            builder.select_result(result)
        })
    }
}

/// Capture one process edge only when that OTP profile class is enabled.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use]
pub fn selected_runnable_process_event(
    vm: &VmRegistries,
    pid: dreamvm_term::Pid,
    active: bool,
    mfa: Option<SelectedProfileMfa>,
) -> Option<SelectedProfileEvent> {
    let (sequence, timestamp) = selected_timestamp_for(vm, |config| config.runnable_procs)?;
    Some(SelectedProfileEvent {
        kind: SelectedProfileKind::RunnableProcess { pid, active, mfa },
        sequence,
        timestamp,
    })
}

/// Capture the caller transition around an immediate port driver callback.
/// OTP emits this pair only when both `runnable_procs` and `exclusive` are set
/// (`io.c::try_imm_drv_call` / `finalize_imm_drv_call`).
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use]
pub fn selected_exclusive_process_event(
    vm: &VmRegistries,
    pid: dreamvm_term::Pid,
    active: bool,
    mfa: Option<SelectedProfileMfa>,
) -> Option<SelectedProfileEvent> {
    let (sequence, timestamp) =
        selected_timestamp_for(vm, |config| config.runnable_procs && config.exclusive)?;
    Some(SelectedProfileEvent {
        kind: SelectedProfileKind::RunnableProcess { pid, active, mfa },
        sequence,
        timestamp,
    })
}

/// Capture one scheduler edge only when that OTP profile class is enabled.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use]
pub fn selected_scheduler_event(
    vm: &VmRegistries,
    id: u32,
    active: bool,
    active_count: u32,
) -> Option<SelectedProfileEvent> {
    let (sequence, timestamp) = selected_timestamp_for(vm, |config| config.scheduler)?;
    Some(SelectedProfileEvent {
        kind: SelectedProfileKind::Scheduler {
            id,
            active,
            active_count,
        },
        sequence,
        timestamp,
    })
}

/// Capture one port runnable edge, sourced by the sole PortTable owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use]
pub fn selected_runnable_port_event(
    vm: &VmRegistries,
    port: dreamvm_term::Port,
    active: bool,
) -> Option<SelectedProfileEvent> {
    let (sequence, timestamp) = selected_timestamp_for(vm, |config| config.runnable_ports)?;
    Some(SelectedProfileEvent {
        kind: SelectedProfileKind::RunnablePort { port, active },
        sequence,
        timestamp,
    })
}

/// Snapshot one selected port activity edge at the Port worker source.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use]
pub fn selected_runnable_port_timestamp(
    vm: &VmRegistries,
) -> Option<(u64, dreamvm_trace::message::TraceTimestampSnapshot)> {
    selected_timestamp_for(vm, |config| config.runnable_ports)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timestamp_for(
    vm: &VmRegistries,
    enabled: impl FnOnce(&crate::vm_registries::SelectedSystemProfileConfig) -> bool,
) -> Option<(u64, dreamvm_trace::message::TraceTimestampSnapshot)> {
    if !crate::trace::system_profile_is_active_on(vm) {
        return None;
    }
    let guard = vm
        .system_profile
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let config = guard.as_ref()?;
    if !enabled(config) {
        return None;
    }
    let flag = match config.timestamp {
        crate::vm_registries::SelectedSystemProfileTimestamp::Now => {
            dreamvm_trace::flags::TRACE_TS_NOW
        }
        crate::vm_registries::SelectedSystemProfileTimestamp::Monotonic => {
            dreamvm_trace::flags::TRACE_TS_MONOTONIC
        }
        crate::vm_registries::SelectedSystemProfileTimestamp::StrictMonotonic => {
            dreamvm_trace::flags::TRACE_TS_STRICT_MONOTONIC
        }
    };
    Some(vm.capture_selected_system_profile_stamp(flag))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_profile_activity<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    active: bool,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    builder.atom(Atom::known(if active { "active" } else { "inactive" }))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_profile_timestamp<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    use dreamvm_trace::message::TraceTimestampSnapshot;
    match timestamp {
        TraceTimestampSnapshot::Now {
            mega_seconds,
            seconds,
            microseconds,
        } => {
            let mega = builder.signed_integer(mega_seconds)?;
            let sec = builder.signed_integer(seconds)?;
            let micro = builder.signed_integer(microseconds)?;
            builder.tuple(&[mega, sec, micro])
        }
        TraceTimestampSnapshot::Monotonic(time) => builder.signed_integer(time),
        TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
            let time = builder.signed_integer(time)?;
            let unique = builder.signed_integer(unique)?;
            builder.tuple(&[time, unique])
        }
        TraceTimestampSnapshot::None => {
            unreachable!("OTP profile events always capture one timestamp")
        }
    }
}

/// Refusal while creating the same profile tuple as versioned ETF for a Port.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
pub enum SelectedProfilePortEncodeError {
    /// Source-free ETF writer refused the fixed event.
    Encode(dreamvm_etf::SelectedEtfEncodeFailure),
    /// Final bounded byte flattening could not reserve its output.
    Storage,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedProfileEvent {
    /// Prepare one exact OTP profile tuple for `write_sys_msg_to_port` routing.
    /// No driver output is visible until the scheduler's port-batch terminal.
    pub fn port_etf_bytes(&self) -> Result<Vec<u8>, SelectedProfilePortEncodeError> {
        use dreamvm_etf::{
            SelectedEtfEncodeEvent as Event, SelectedEtfEncodeFinishProgress as Finish,
            SelectedEtfEncodeOptions, SelectedEtfEncodeStream,
        };
        let mut stream =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), 8_192);
        let push = |stream: &mut SelectedEtfEncodeStream, event| {
            stream
                .push(event)
                .map_err(SelectedProfilePortEncodeError::Encode)
        };
        push(
            &mut stream,
            Event::BeginTuple {
                arity: if matches!(&self.kind, SelectedProfileKind::Scheduler { .. }) {
                    6
                } else {
                    5
                },
            },
        )?;
        push(&mut stream, Event::Atom(Atom::known("profile")))?;
        match &self.kind {
            SelectedProfileKind::RunnableProcess { pid, active, mfa } => {
                push(&mut stream, Event::Pid(pid.clone()))?;
                push(&mut stream, Event::Atom(selected_activity_atom(*active)))?;
                if let Some(mfa) = mfa {
                    push(&mut stream, Event::BeginTuple { arity: 3 })?;
                    push(&mut stream, Event::Atom(mfa.module.clone()))?;
                    push(&mut stream, Event::Atom(mfa.function.clone()))?;
                    push(&mut stream, Event::Small(i64::from(mfa.arity)))?;
                    push(&mut stream, Event::End)?;
                } else {
                    push(&mut stream, Event::Small(0))?;
                }
            }
            SelectedProfileKind::RunnablePort { port, active } => {
                push(&mut stream, Event::Port(port.clone()))?;
                push(&mut stream, Event::Atom(selected_activity_atom(*active)))?;
                push(&mut stream, Event::Small(0))?;
            }
            SelectedProfileKind::Scheduler {
                id,
                active,
                active_count,
            } => {
                push(&mut stream, Event::Atom(Atom::known("scheduler")))?;
                push(&mut stream, Event::Small(i64::from(*id)))?;
                push(&mut stream, Event::Atom(selected_activity_atom(*active)))?;
                push(&mut stream, Event::Small(i64::from(*active_count)))?;
            }
        }
        match self.timestamp {
            dreamvm_trace::message::TraceTimestampSnapshot::Now {
                mega_seconds,
                seconds,
                microseconds,
            } => {
                push(&mut stream, Event::BeginTuple { arity: 3 })?;
                push(&mut stream, Event::Small(mega_seconds))?;
                push(&mut stream, Event::Small(seconds))?;
                push(&mut stream, Event::Small(microseconds))?;
                push(&mut stream, Event::End)?;
            }
            dreamvm_trace::message::TraceTimestampSnapshot::Monotonic(time) => {
                push(&mut stream, Event::Small(time))?;
            }
            dreamvm_trace::message::TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                push(&mut stream, Event::BeginTuple { arity: 2 })?;
                push(&mut stream, Event::Small(time))?;
                push(&mut stream, Event::Small(unique))?;
                push(&mut stream, Event::End)?;
            }
            dreamvm_trace::message::TraceTimestampSnapshot::None => {
                unreachable!("OTP profile events always capture one timestamp")
            }
        }
        push(&mut stream, Event::End)?;
        let mut finish = stream
            .finish()
            .map_err(SelectedProfilePortEncodeError::Encode)?;
        let encoded = loop {
            match finish.resume(8_192) {
                Finish::Pending { session, .. } => finish = session,
                Finish::Ready { encoded, .. } => break encoded,
                Finish::Failed { error, .. } => {
                    return Err(SelectedProfilePortEncodeError::Encode(error));
                }
            }
        };
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(encoded.wire_len())
            .map_err(|_| SelectedProfilePortEncodeError::Storage)?;
        let (chunks, deferred_magic) = encoded.into_parts();
        debug_assert_eq!(deferred_magic.remaining(), 0);
        for chunk in chunks {
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_activity_atom(active: bool) -> Atom {
    Atom::known(if active { "active" } else { "inactive" })
}
