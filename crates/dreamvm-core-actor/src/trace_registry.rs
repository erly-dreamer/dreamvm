//! Per-VM system monitor, system profile, and trace-session settings
//! (`erts_trace_session_0`, the session list, and `erts_system_profile*` in
//! `erts/emulator/beam/erl_bif_trace.c`).
//!
//! The registry is the single owner of these settings. Emit sites never lock
//! it: a profile change reaches each scheduler through its control queue
//! ([`ShardControl::Profile`]), and the monitor flags that hot paths test are
//! mirrored in atomics that stay zero while nothing is monitored.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use dreamvm_core_word::RawWord;

use crate::kernel::DetachedTerm;
use crate::port_trace::PortTracer;

/// `erlang:system_monitor/2` / `trace:system/3` options of one session
/// (`struct system_monitor_session`). A limit of `0` is off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemMonitorSpec {
    pub receiver: Option<RawWord>,
    pub long_gc: u64,
    pub long_schedule: u64,
    pub large_heap: u64,
    /// `{long_message_queue, {Off, On}}`.
    pub long_message_queue: Option<(u64, u64)>,
    pub busy_port: bool,
    pub busy_dist_port: bool,
}

/// Timestamp kind of `system_profile/2` events (`erts_system_profile_ts_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileTimestamp {
    Now,
    Monotonic,
    StrictMonotonic,
}

/// `erlang:system_profile/2` settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemProfileSpec {
    pub receiver: RawWord,
    pub exclusive: bool,
    pub scheduler: bool,
    pub runnable_procs: bool,
    pub runnable_ports: bool,
    pub timestamp: ProfileTimestamp,
}

/// The tracer a dynamic trace session was created with (`erts_term_to_tracer`).
#[derive(Clone, Debug)]
pub enum SessionTracer {
    None,
    /// A local process or port.
    Local(RawWord),
    /// `{TracerModule, TracerState}`.
    Module(DetachedTerm),
}

/// A session's `send` or `'receive'` event pattern (`ErtsTracingEvent`): off, on
/// unconditionally, or on with a match spec, kept as written for `trace:info/3`.
#[derive(Clone, Debug, Default)]
pub enum EventPattern {
    /// `erts_trace_session_init` seeds both slots on with no match spec.
    #[default]
    On,
    Off,
    MatchSpec(EventMatchSpec),
}

/// A compiled message-event match spec and the source `trace:info/3` returns.
#[derive(Clone)]
pub struct EventMatchSpec {
    pub source: DetachedTerm,
    pub compiled: Arc<dreamvm_core_heap::match_spec::CompiledTraceMatchSpec>,
}

impl core::fmt::Debug for EventMatchSpec {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EventMatchSpec")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl EventPattern {
    pub fn is_on(&self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// A session's two message-event patterns.
#[derive(Clone, Debug, Default)]
pub struct EventPatterns {
    pub send: EventPattern,
    pub receive: EventPattern,
}

/// One `trace:session_create/3` session.
#[derive(Debug)]
pub struct TraceSession {
    pub name_atom: u32,
    pub weak_id: i64,
    /// Id of the reference in the strong handle `{Ref, {Name, WeakId}}`.
    pub handle_ref: u64,
    pub tracer: SessionTracer,
    pub monitor: SystemMonitorSpec,
    pub events: EventPatterns,
}

/// All trace-session-scoped settings of one VM.
#[derive(Debug, Default)]
pub struct TraceRegistry {
    /// The static `legacy` session behind `erlang:system_monitor/0,1,2`.
    pub legacy_monitor: SystemMonitorSpec,
    /// The legacy session's `erlang:trace_pattern(send | 'receive', ...)` patterns.
    pub legacy_events: EventPatterns,
    pub profile: Option<SystemProfileSpec>,
    pub sessions: Vec<TraceSession>,
    /// The tracing each session gives a new port (`trace(new_ports, ...)`).
    pub new_ports: Vec<PortTracer>,
    /// The tracing each session gives a new process (`trace(new_processes, ...)`),
    /// in process trace flag bits.
    pub new_procs: Vec<crate::InheritedTracer>,
    /// Every `{TracerModule, TracerState}` tracer in use, which a trace
    /// association names by its handle ([`module_tracer_handle`]).
    pub module_tracers: Vec<ModuleTracer>,
    /// Each session's tracer of each process, as `trace/3` callers set it, for
    /// the conflict check of a later call (`start_trace`, erl_bif_trace.c).
    pub tracees: Vec<TraceeTracer>,
    /// Destroyed sessions waiting for the next `erts_trace_cleaner` round
    /// (`erts_trace_cleaner_wait_list`, erl_bif_trace.c).
    pub cleaner_wait: Vec<i64>,
    /// The destroyed sessions the cleaner's current round clears from each
    /// process and port (`erts_trace_cleaner_do_list`).
    pub cleaner_do: Vec<i64>,
    next_weak_id: i64,
}

/// A tracer module and its state, as `{tracer, Module, State}` or
/// `{meta, Module, State}` gives them, within one session. A process or meta
/// trace refers to it by a handle a small integer encodes, so a process or
/// port tracer stays a plain pid or port.
#[derive(Clone, Debug)]
pub struct ModuleTracer {
    pub session: Option<i64>,
    /// A meta trace's tracer, which no process trace association owns.
    pub meta: bool,
    pub module: u32,
    pub state: DetachedTerm,
}

/// A process's tracer in a session, with the flags `trace/3` callers set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceeTracer {
    pub session: Option<i64>,
    pub tracee: RawWord,
    pub tracer: RawWord,
    pub flags: u32,
}

/// The handle of the tracer module at `index` of [`TraceRegistry::module_tracers`].
pub fn module_tracer_handle(index: usize) -> RawWord {
    RawWord::small(index as i64)
}

/// Whether `tracer` is a tracer-module handle rather than a pid or port.
#[inline(always)]
pub fn is_module_tracer(tracer: RawWord) -> bool {
    tracer.as_small().is_some()
}

impl TraceRegistry {
    /// The tracer module `handle` names.
    pub fn module_tracer(&self, handle: RawWord) -> Option<&ModuleTracer> {
        let index = usize::try_from(handle.as_small()?).ok()?;
        self.module_tracers.get(index)
    }

    /// The handle of `tracer`, the one already in use when `same_state` says an
    /// entry of the same session, kind and module holds an equal state: OTP
    /// compares tracers by value (`ERTS_TRACER_COMPARE`).
    pub fn intern_module_tracer(
        &mut self,
        tracer: ModuleTracer,
        same_state: impl Fn(&DetachedTerm) -> bool,
    ) -> RawWord {
        let found = self.module_tracers.iter().position(|t| {
            t.session == tracer.session
                && t.meta == tracer.meta
                && t.module == tracer.module
                && same_state(&t.state)
        });
        let index = found.unwrap_or_else(|| {
            self.module_tracers.push(tracer);
            self.module_tracers.len() - 1
        });
        module_tracer_handle(index)
    }

    /// `tracee`'s tracer in `session`, and the flags it has.
    pub fn tracee(&self, session: Option<i64>, tracee: RawWord) -> Option<TraceeTracer> {
        self.tracees
            .iter()
            .find(|t| t.session == session && t.tracee == tracee)
            .copied()
    }

    /// Records a `trace/3` change to `tracee` in `session`: with `how`, `tracer`
    /// traces it for `mask` from now on; without, it stops for `mask`.
    pub fn note_tracee(
        &mut self,
        session: Option<i64>,
        tracee: RawWord,
        how: bool,
        mask: u32,
        tracer: RawWord,
    ) {
        let at = self
            .tracees
            .iter()
            .position(|t| t.session == session && t.tracee == tracee);
        match (at, how) {
            (Some(i), true) => {
                let entry = &mut self.tracees[i];
                entry.flags = if entry.tracer == tracer {
                    entry.flags | mask
                } else {
                    mask
                };
                entry.tracer = tracer;
            }
            (Some(i), false) => {
                self.tracees[i].flags &= !mask;
                if self.tracees[i].flags == 0 {
                    self.tracees.swap_remove(i);
                }
            }
            (None, true) if mask != 0 => self.tracees.push(TraceeTracer {
                session,
                tracee,
                tracer,
                flags: mask,
            }),
            _ => {}
        }
    }

    /// Forgets a destroyed session's tracees.
    pub fn forget_tracees(&mut self, session: i64) {
        self.tracees.retain(|t| t.session != Some(session));
    }

    /// Registers a session and returns its weak id.
    pub fn create_session(
        &mut self,
        name_atom: u32,
        handle_ref: u64,
        tracer: SessionTracer,
    ) -> i64 {
        let weak_id = self.next_weak_id;
        self.next_weak_id += 1;
        self.sessions.push(TraceSession {
            name_atom,
            weak_id,
            handle_ref,
            tracer,
            monitor: SystemMonitorSpec::default(),
            events: EventPatterns::default(),
        });
        weak_id
    }

    /// The `send` (or, with `receive`, the `'receive'`) pattern of a session; a
    /// session that no longer exists traces nothing.
    pub fn event_pattern(&self, session: Option<i64>, receive: bool) -> EventPattern {
        self.session_events(session).map_or(EventPattern::Off, |e| {
            if receive {
                e.receive.clone()
            } else {
                e.send.clone()
            }
        })
    }

    /// Whether a session's `send` pattern is on (`send_tracing[..].on`), which
    /// is all a port's `send` events consult.
    pub fn send_tracing_on(&self, session: Option<i64>) -> bool {
        self.session_events(session).is_some_and(|e| e.send.is_on())
    }

    fn session_events(&self, session: Option<i64>) -> Option<&EventPatterns> {
        match session {
            None => Some(&self.legacy_events),
            Some(id) => self
                .sessions
                .iter()
                .find(|s| s.weak_id == id)
                .map(|s| &s.events),
        }
    }

    pub fn session_mut(&mut self, name_atom: u32, weak_id: i64) -> Option<&mut TraceSession> {
        self.sessions
            .iter_mut()
            .find(|s| s.name_atom == name_atom && s.weak_id == weak_id)
    }

    /// Removes a session; returns whether it was alive (`trace_session_destroy`).
    pub fn destroy_session(&mut self, name_atom: u32, weak_id: i64) -> bool {
        let before = self.sessions.len();
        self.sessions
            .retain(|s| !(s.name_atom == name_atom && s.weak_id == weak_id));
        self.new_ports.retain(|t| t.session != Some(weak_id));
        self.new_procs.retain(|t| t.session != Some(weak_id));
        self.sessions.len() != before
    }

    /// `trace(new_ports, How, Flags)` for one session (`erts_change_new_ports_tracing`):
    /// the flags are set or cleared and the tracer replaced. Without a tracer
    /// (`false` with no `{tracer, _}`), or with no flags left, the session keeps
    /// no default (`erts_change_new_p_tracing`).
    pub fn change_new_ports(
        &mut self,
        session: Option<i64>,
        on: bool,
        mask: u32,
        tracer: Option<RawWord>,
    ) {
        match self.new_ports.iter_mut().find(|t| t.session == session) {
            Some(entry) => {
                entry.flags = if on {
                    entry.flags | mask
                } else {
                    entry.flags & !mask
                };
                match tracer {
                    Some(tracer) => entry.tracer = tracer,
                    None => entry.flags = 0,
                }
            }
            None => {
                if let (true, Some(tracer)) = (on, tracer) {
                    self.new_ports.push(PortTracer {
                        session,
                        flags: mask,
                        tracer,
                    });
                }
            }
        }
        self.new_ports.retain(|t| t.flags != 0);
    }

    /// `trace(new_processes, How, Flags)` for one session
    /// (`erts_change_new_procs_tracing`), as [`Self::change_new_ports`].
    pub fn change_new_procs(
        &mut self,
        session: Option<i64>,
        on: bool,
        mask: u32,
        tracer: Option<RawWord>,
    ) {
        match self.new_procs.iter_mut().find(|t| t.session == session) {
            Some(entry) => {
                entry.flags = if on {
                    entry.flags | mask
                } else {
                    entry.flags & !mask
                };
                match tracer {
                    Some(tracer) => entry.tracer = tracer,
                    None => entry.flags = 0,
                }
            }
            None => {
                if let (true, Some(tracer)) = (on, tracer) {
                    self.new_procs.push(crate::InheritedTracer {
                        session,
                        flags: mask,
                        tracer,
                    });
                }
            }
        }
        self.new_procs.retain(|t| t.flags != 0);
    }

    /// The tracing a session gives a new port, if any.
    pub fn new_ports_of(&self, session: Option<i64>) -> Option<PortTracer> {
        self.new_ports
            .iter()
            .find(|t| t.session == session)
            .copied()
    }

    /// Every receiver of `busy_port` (or `busy_dist_port`) monitor events.
    pub fn busy_receivers(&self, dist: bool) -> Vec<RawWord> {
        core::iter::once(&self.legacy_monitor)
            .chain(self.sessions.iter().map(|s| &s.monitor))
            .filter(|m| if dist { m.busy_dist_port } else { m.busy_port })
            .filter_map(|m| m.receiver)
            .collect()
    }

    /// The flags hot paths consult, recomputed after every change.
    pub fn monitor_flags(&self) -> u32 {
        let new_ports = if self.new_ports.is_empty() {
            0
        } else {
            NEW_PORTS_TRACED
        };
        let new_procs = if self.new_procs.is_empty() {
            0
        } else {
            NEW_PROCS_TRACED
        };
        new_ports
            | new_procs
            | core::iter::once(&self.legacy_monitor)
                .chain(self.sessions.iter().map(|s| &s.monitor))
                .filter(|m| m.receiver.is_some())
                .fold(0, |acc, m| {
                    acc | if m.busy_port { MONITOR_BUSY_PORT } else { 0 }
                        | if m.busy_dist_port {
                            MONITOR_BUSY_DIST_PORT
                        } else {
                            0
                        }
                })
    }
}

/// [`TraceRegistry::monitor_flags`] bit: some session monitors `busy_port`.
pub const MONITOR_BUSY_PORT: u32 = 1 << 0;
/// [`TraceRegistry::monitor_flags`] bit: some session monitors `busy_dist_port`.
pub const MONITOR_BUSY_DIST_PORT: u32 = 1 << 1;
/// [`TraceRegistry::monitor_flags`] bit: some session traces `new_ports`.
pub const NEW_PORTS_TRACED: u32 = 1 << 2;
/// [`TraceRegistry::monitor_flags`] bit: some session traces `new_processes`.
pub const NEW_PROCS_TRACED: u32 = 1 << 3;

/// Relaxed mirror of [`TraceRegistry::monitor_flags`] for emit sites.
#[derive(Debug, Default)]
pub struct MonitorFlags(AtomicU32);

impl MonitorFlags {
    #[inline(always)]
    pub fn get(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }

    pub fn set(&self, flags: u32) {
        self.0.store(flags, Ordering::Relaxed);
    }
}

/// `erlang:trace_delivered/1`'s all-schedulers barrier (`ErtsTraceDeliveredAll`):
/// each scheduler acknowledges between turns, after the trace messages of every
/// turn it already ran were routed, and the last one sends the reply.
#[derive(Debug)]
pub struct TraceDeliveredBarrier {
    remaining: AtomicU32,
    pub requester: RawWord,
    reply: std::sync::Mutex<Option<DetachedTerm>>,
}

impl TraceDeliveredBarrier {
    pub fn new(schedulers: u32, requester: RawWord, reply: DetachedTerm) -> Arc<Self> {
        Arc::new(Self {
            remaining: AtomicU32::new(schedulers),
            requester,
            reply: std::sync::Mutex::new(Some(reply)),
        })
    }

    /// Records one scheduler's acknowledgement; the last returns the reply.
    pub fn acknowledge(&self) -> Option<DetachedTerm> {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.reply.lock().unwrap_or_else(|e| e.into_inner()).take()
        } else {
            None
        }
    }
}

/// Work a scheduler takes from its control queue before its next turn.
#[derive(Debug)]
pub enum ShardControl {
    TraceDelivered(Arc<TraceDeliveredBarrier>),
    /// The new `system_profile/2` settings (`None` when cleared).
    Profile(Option<SystemProfileSpec>),
}
