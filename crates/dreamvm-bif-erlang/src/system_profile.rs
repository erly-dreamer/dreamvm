//! `erlang:system_profile/2` message emission.
//!
//! `erlang:system_profile(ProfilerPid, Options)` registers a profiler process
//! that receives `{profile, ...}` messages when the requested activities occur.
//! The config store + the `system_profile/0,2` BIFs live in [`crate::trace`];
//! this module captures immutable events at activity transitions.
//! [`SelectedProfileEvent::receiver`] resolves the VM's current process or port
//! target, and [`SelectedProfileEvent::destination_plan`] prepares the tuple for
//! process delivery. The scheduler owns publication; port delivery uses the
//! event's ETF encoding.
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

use erly_symbols::Atom;

use crate::vm_registries::VmRegistries;

/// Canonical current function retained without a process heap or code pointer.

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

#[derive(Clone, Debug)]
pub struct SelectedProfileEvent {
    /// Event body, captured at the transition.
    pub kind: SelectedProfileKind,
    /// VM-wide capture order, shared with selected port workers.
    pub sequence: u64,
    /// Timestamp captured at the transition.
    pub timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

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
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if destination plan storage or term geometry
    /// cannot be admitted.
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
///
/// Build the payload after qualifying the runnable-process setting and timestamp.
/// Disabled profiling leaves the payload closure uncalled.
#[must_use]
pub fn selected_runnable_process_event(
    vm: &VmRegistries,
    active: bool,
    payload: impl FnOnce() -> (dreamvm_term::Pid, Option<SelectedProfileMfa>),
) -> Option<SelectedProfileEvent> {
    let (sequence, timestamp) = selected_timestamp_for(vm, |config| config.runnable_procs)?;
    let (pid, mfa) = payload();
    Some(SelectedProfileEvent {
        kind: SelectedProfileKind::RunnableProcess { pid, active, mfa },
        sequence,
        timestamp,
    })
}

/// Capture the caller transition around an immediate port driver callback.
/// OTP emits this pair only when both `runnable_procs` and `exclusive` are set
/// (`io.c::try_imm_drv_call` / `finalize_imm_drv_call`).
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
#[must_use]
pub fn selected_runnable_port_timestamp(
    vm: &VmRegistries,
) -> Option<(u64, dreamvm_trace::message::TraceTimestampSnapshot)> {
    selected_timestamp_for(vm, |config| config.runnable_ports)
}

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

fn selected_profile_activity<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    active: bool,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    builder.atom(Atom::known(if active { "active" } else { "inactive" }))
}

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

#[derive(Debug)]
pub enum SelectedProfilePortEncodeError {
    /// Source-free ETF writer refused the fixed event.
    Encode(dreamvm_etf::SelectedEtfEncodeFailure),
    /// Final bounded byte flattening could not reserve its output.
    Storage,
}

impl SelectedProfileEvent {
    /// Prepare one exact OTP profile tuple for `write_sys_msg_to_port` routing.
    /// No driver output is visible until the scheduler's port-batch terminal.
    ///
    /// # Errors
    ///
    /// Returns a typed ETF encoding or output-storage failure.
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
            bytes.extend_from_slice(chunk.as_ref());
        }
        Ok(bytes)
    }
}

fn selected_activity_atom(active: bool) -> Atom {
    Atom::known(if active { "active" } else { "inactive" })
}
