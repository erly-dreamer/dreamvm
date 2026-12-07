//! Per-VM system monitor, system profile, and trace-session settings
//! (`erts_trace_session_0`, the session list, and `erts_system_profile*` in
//! `erts/emulator/beam/erl_bif_trace.c`).
//!
//! The registry is the single owner of these settings. Emit sites never lock
//! it: a profile change reaches each scheduler through its control queue
//! ([`ShardControl::Profile`]), and the monitor flags that hot paths test are
//! mirrored in atomics that stay zero while nothing is monitored.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use dreamvm_core_word::RawWord;

use crate::kernel::DetachedTerm;
use crate::port_trace::PortTracer;
use crate::system_monitor::MsgqRegistration;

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
    /// Tells this receiver's `long_message_queue` registration from every
    /// other, `0` while there is none. [`Self::rebind_msgq`] keeps it while the
    /// same receiver keeps monitoring queues, so a queued crossing is only
    /// ever reported to the registration that produced it.
    pub msgq_registration: u64,
}

impl SystemMonitorSpec {
    /// Settles [`Self::msgq_registration`] when this spec replaces `previous`:
    /// the same receiver that keeps monitoring queues keeps its registration;
    /// a new receiver, or monitoring that stopped in between, starts a new one.
    pub fn rebind_msgq(&mut self, previous: &SystemMonitorSpec) {
        self.msgq_registration = if self.receiver.is_none() || self.long_message_queue.is_none() {
            0
        } else if self.receiver == previous.receiver && previous.msgq_registration != 0 {
            previous.msgq_registration
        } else {
            crate::kernel::alloc_kernel_ref_id()
        };
    }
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
    /// Tells this `system_profile/2` call from every other.
    pub registration: u64,
    pub receiver: RawWord,
    pub exclusive: bool,
    pub scheduler: bool,
    pub runnable_procs: bool,
    pub runnable_ports: bool,
    pub timestamp: ProfileTimestamp,
}

/// The `system_profile/2` report a port signal makes once it has run, as
/// registered when the signal was sent.
#[derive(Clone, Debug)]
pub struct PortCallProfileSnapshot {
    pub spec: SystemProfileSpec,
    pub port: RawWord,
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

/// Trace session queue budget (`#{budget => {max_queue, N}}`).
///
/// `max_queue: None` keeps OTP's unbounded tracer queue. With `Some(n)`
/// (`n >= 1`), a session's event for a local process tracer is dropped and
/// counted when the tracer's queue, as sampled before the event is staged,
/// already holds `n` messages. The bound is approximate: events that other
/// schedulers stage at the same time are not reserved against it.
#[derive(Clone, Debug)]
pub struct TraceSessionBudget {
    pub max_queue: Option<u64>,
    pub dropped_events: Arc<AtomicU64>,
}

impl Default for TraceSessionBudget {
    fn default() -> Self {
        Self::new(None)
    }
}

impl TraceSessionBudget {
    /// Construct a budget with optional `max_queue` (`Some(0)` clamps to `Some(1)`).
    #[must_use]
    pub fn new(max_queue: Option<u64>) -> Self {
        Self {
            max_queue: max_queue.map(|n| n.max(1)),
            dropped_events: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Update the maximum tracer mailbox depth (`None` for unbounded, `Some(n)` clamped `>= 1`).
    pub fn set_max_queue(&mut self, max_queue: Option<u64>) {
        self.max_queue = max_queue.map(|n| n.max(1));
    }

    /// Total overflow events dropped by this session's budget.
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
    }

    /// Admit one trace event given `current_tracer_queue_len`, incrementing
    /// `dropped_events` and returning `false` when at or above `max_queue`.
    #[inline]
    pub fn try_admit(&self, current_tracer_queue_len: usize) -> bool {
        match self.max_queue {
            None => true,
            Some(cap) => {
                if (current_tracer_queue_len as u64) < cap {
                    true
                } else {
                    self.dropped_events.fetch_add(1, Ordering::Relaxed);
                    false
                }
            }
        }
    }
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
    pub budget: TraceSessionBudget,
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
    /// association names by its handle ([`module_tracer_handle`]). A destroyed
    /// session's entries are emptied, freeing their state while every other
    /// handle keeps its index.
    pub module_tracers: Vec<Option<ModuleTracer>>,
    /// Each session's tracer of each process, as `trace/3` callers set it, for
    /// the conflict check of a later call (`start_trace`, erl_bif_trace.c).
    pub tracees: Vec<TraceeTracer>,
    /// Destroyed sessions waiting for the next `erts_trace_cleaner` round
    /// (`erts_trace_cleaner_wait_list`, erl_bif_trace.c).
    pub cleaner_wait: Vec<i64>,
    /// The destroyed sessions the cleaner's current round clears from each
    /// process and port (`erts_trace_cleaner_do_list`).
    pub cleaner_do: Vec<i64>,
    /// Counts the cleaner's rounds; a [`crate::kernel::SignalEnvelope::TraceClean`]
    /// belongs to the round it was sent in.
    pub cleaner_round: u64,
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

/// How [`TraceRegistry::destroy_session`] answered a handle.
#[derive(Debug)]
pub enum DestroyOutcome {
    /// The live session the handle names, now removed.
    Destroyed(Box<RetiredSession>),
    /// A strong handle of a session destroyed before.
    AlreadyDestroyed,
    /// No session of this registry: a `badarg`.
    NotASession,
}

/// What a destroyed session owned. Its detached terms may own resources, so the
/// caller drops it after releasing the registry lock.
#[derive(Debug)]
pub struct RetiredSession {
    pub session: TraceSession,
    pub module_tracers: Vec<ModuleTracer>,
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
        self.module_tracers.get(index)?.as_ref()
    }

    /// The handle of the tracer `module` with `state` in `session`, a meta
    /// trace's when `meta`: the one already in use when `same_state` says an
    /// entry of the same session, kind and module holds an equal state, as OTP
    /// compares tracers by value (`ERTS_TRACER_COMPARE`). `None` when `session`
    /// is no longer alive, so a destroyed session never gains a tracer. The
    /// state is cloned only for a new entry, so nothing is dropped under the
    /// registry lock.
    pub fn intern_module_tracer(
        &mut self,
        session: Option<i64>,
        meta: bool,
        module: u32,
        state: &DetachedTerm,
        same_state: impl Fn(&DetachedTerm) -> bool,
    ) -> Option<RawWord> {
        if let Some(id) = session
            && !self.sessions.iter().any(|s| s.weak_id == id)
        {
            return None;
        }
        let found = self.module_tracers.iter().position(|t| {
            t.as_ref().is_some_and(|t| {
                t.session == session && t.meta == meta && t.module == module && same_state(&t.state)
            })
        });
        let index = found.unwrap_or_else(|| {
            self.module_tracers.push(Some(ModuleTracer {
                session,
                meta,
                module,
                state: state.clone(),
            }));
            self.module_tracers.len() - 1
        });
        Some(module_tracer_handle(index))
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

    /// Registers a session with unbounded tracer queue budget (`None`) and returns
    /// its strictly positive monotonic weak id (`>= 1`).
    pub fn create_session(
        &mut self,
        name_atom: u32,
        handle_ref: u64,
        tracer: SessionTracer,
    ) -> i64 {
        self.create_session_with_budget(name_atom, handle_ref, tracer, None)
    }

    /// Registers a session with an optional `max_queue` backpressure budget and returns
    /// its strictly positive monotonic weak id (`>= 1`).
    pub fn create_session_with_budget(
        &mut self,
        name_atom: u32,
        handle_ref: u64,
        tracer: SessionTracer,
        max_queue: Option<u64>,
    ) -> i64 {
        let weak_id = self.next_weak_id.max(1);
        self.next_weak_id = weak_id.saturating_add(1);
        self.sessions.push(TraceSession {
            name_atom,
            weak_id,
            handle_ref,
            tracer,
            monitor: SystemMonitorSpec::default(),
            events: EventPatterns::default(),
            budget: TraceSessionBudget::new(max_queue),
        });
        weak_id
    }

    /// Updates `max_queue` for an existing session identified by `weak_id`.
    pub fn set_session_budget(&mut self, session: i64, max_queue: Option<u64>) -> bool {
        let Some(entry) = self.sessions.iter_mut().find(|s| s.weak_id == session) else {
            return false;
        };
        entry.budget.set_max_queue(max_queue);
        true
    }

    /// Returns `(max_queue, dropped_events)` for `session`, or `None` if destroyed/unknown.
    #[must_use]
    pub fn session_budget(&self, session: i64) -> Option<(Option<u64>, u64)> {
        self.sessions
            .iter()
            .find(|s| s.weak_id == session)
            .map(|s| (s.budget.max_queue, s.budget.dropped_count()))
    }

    /// Returns a lock-free clone of `(max_queue, dropped_events_counter)` for hot emit paths.
    #[must_use]
    pub fn session_budget_handle(&self, session: i64) -> Option<(Option<u64>, Arc<AtomicU64>)> {
        self.sessions
            .iter()
            .find(|s| s.weak_id == session)
            .map(|s| (s.budget.max_queue, Arc::clone(&s.budget.dropped_events)))
    }

    /// Backpressure-safe event admission check for legacy (`None`) or dynamic (`Some(id)`)
    /// trace sessions. Returns `false` if a dynamic session was destroyed or if its tracer
    /// queue depth has reached `max_queue` (recording the drop atomically).
    pub fn try_admit_session_event(
        &self,
        session: Option<i64>,
        current_tracer_queue_len: usize,
    ) -> bool {
        match session {
            None => true,
            Some(id) => self
                .sessions
                .iter()
                .find(|s| s.weak_id == id)
                .is_some_and(|s| s.budget.try_admit(current_tracer_queue_len)),
        }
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

    /// `trace_session_destroy` for a strong `{Ref, {Name, WeakId}}` handle
    /// (`handle_ref` set) or a weak `{Name, WeakId}` one: a handle that names a
    /// live session removes it with its new-process and new-port defaults and
    /// hands back what it owned. A strong handle whose session has already gone
    /// is [`DestroyOutcome::AlreadyDestroyed`]; any other handle, a weak one of
    /// a destroyed session included, changes nothing and is
    /// [`DestroyOutcome::NotASession`].
    pub fn destroy_session(
        &mut self,
        handle_ref: Option<u64>,
        name_atom: u32,
        weak_id: i64,
    ) -> DestroyOutcome {
        let Some(at) = self.sessions.iter().position(|s| s.weak_id == weak_id) else {
            return if handle_ref.is_some() && (1..self.next_weak_id).contains(&weak_id) {
                DestroyOutcome::AlreadyDestroyed
            } else {
                DestroyOutcome::NotASession
            };
        };
        let live = &self.sessions[at];
        if live.name_atom != name_atom || handle_ref.is_some_and(|r| r != live.handle_ref) {
            return DestroyOutcome::NotASession;
        }
        let session = self.sessions.remove(at);
        self.new_ports.retain(|t| t.session != Some(weak_id));
        self.new_procs.retain(|t| t.session != Some(weak_id));
        let module_tracers = self
            .module_tracers
            .iter_mut()
            .filter(|slot| slot.as_ref().is_some_and(|t| t.session == Some(weak_id)))
            .filter_map(Option::take)
            .collect();
        DestroyOutcome::Destroyed(Box::new(RetiredSession {
            session,
            module_tracers,
        }))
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

    /// The legacy session's monitor settings (keyed `None`), then each dynamic
    /// session's (keyed by its weak id).
    pub fn monitor_specs(&self) -> impl Iterator<Item = (Option<i64>, &SystemMonitorSpec)> {
        core::iter::once((None, &self.legacy_monitor))
            .chain(self.sessions.iter().map(|s| (Some(s.weak_id), &s.monitor)))
    }

    /// A monitor's receiver has exited: each session it received for keeps its
    /// options but has no receiver (`exiting_reset`, erl_trace.c), so
    /// `system_monitor/0` answers `undefined` and no event is built for it.
    /// Returns whether any session changed.
    pub fn forget_monitor_receiver(&mut self, exiting: RawWord) -> bool {
        let mut changed = false;
        let specs = core::iter::once(&mut self.legacy_monitor)
            .chain(self.sessions.iter_mut().map(|s| &mut s.monitor));
        for spec in specs.filter(|m| m.receiver == Some(exiting)) {
            spec.receiver = None;
            spec.msgq_registration = 0;
            changed = true;
        }
        changed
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
        let bit = |on: bool, flag: u32| if on { flag } else { 0 };
        new_ports
            | new_procs
            | self
                .monitor_specs()
                .filter(|(_, m)| m.receiver.is_some())
                .fold(0, |acc, (_, m)| {
                    acc | MONITOR_RECEIVER
                        | bit(m.busy_port, MONITOR_BUSY_PORT)
                        | bit(m.busy_dist_port, MONITOR_BUSY_DIST_PORT)
                        | bit(m.long_gc != 0, MONITOR_LONG_GC)
                        | bit(m.large_heap != 0, MONITOR_LARGE_HEAP)
                        | bit(m.long_schedule != 0, MONITOR_LONG_SCHEDULE)
                        | bit(m.long_message_queue.is_some(), MONITOR_LONG_MSGQ)
                })
    }

    /// The lowest limit of each kind over the sessions with a receiver, `0`
    /// where none sets one (`set_sysmon_global_limit`, erl_bif_trace.c): an
    /// emit site compares against it before it looks at each session.
    pub fn monitor_limits(&self) -> SystemMonitorLimits {
        let lowest = |limit: fn(&SystemMonitorSpec) -> u64| {
            self.monitor_specs()
                .filter(|(_, m)| m.receiver.is_some())
                .map(|(_, m)| limit(m))
                .filter(|&l| l != 0)
                .min()
                .unwrap_or(0)
        };
        SystemMonitorLimits {
            long_gc: lowest(|m| m.long_gc),
            long_schedule: lowest(|m| m.long_schedule),
            large_heap: lowest(|m| m.large_heap),
        }
    }

    /// Starts the cleaner's next round: releases the finished round's sessions
    /// and takes the waiting ones. Returns whether the round has sessions to clear.
    pub fn next_cleaner_round(&mut self) -> bool {
        for session in core::mem::take(&mut self.cleaner_do) {
            self.forget_tracees(session);
        }
        self.cleaner_do = core::mem::take(&mut self.cleaner_wait);
        self.cleaner_round += 1;
        !self.cleaner_do.is_empty()
    }

    /// The sessions round `round` clears, none once a later round has begun
    /// (its own sessions were released then).
    pub fn cleaner_sessions(&self, round: u64) -> &[i64] {
        if round == self.cleaner_round {
            &self.cleaner_do
        } else {
            &[]
        }
    }

    /// Each session's `{long_message_queue, {Off, On}}` with a receiver.
    pub fn long_message_queue_limits(&self) -> Vec<MsgqRegistration> {
        self.monitor_specs()
            .filter(|(_, m)| m.receiver.is_some())
            .filter_map(|(session, m)| {
                let (off, on) = m.long_message_queue?;
                Some(MsgqRegistration {
                    session,
                    registration: m.msgq_registration,
                    off,
                    on,
                })
            })
            .collect()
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
/// [`TraceRegistry::monitor_flags`] bit: some session monitors `long_gc`.
pub const MONITOR_LONG_GC: u32 = 1 << 4;
/// [`TraceRegistry::monitor_flags`] bit: some session monitors `large_heap`.
pub const MONITOR_LARGE_HEAP: u32 = 1 << 5;
/// [`TraceRegistry::monitor_flags`] bit: some session monitors `long_schedule`.
pub const MONITOR_LONG_SCHEDULE: u32 = 1 << 6;
/// [`TraceRegistry::monitor_flags`] bit: some session monitors `long_message_queue`.
pub const MONITOR_LONG_MSGQ: u32 = 1 << 7;
/// [`TraceRegistry::monitor_flags`] bit: some session has a monitor receiver,
/// whose exit ends its monitoring.
pub const MONITOR_RECEIVER: u32 = 1 << 8;
/// The [`TraceRegistry::monitor_flags`] bits a process turn acts on.
pub const MONITOR_TURN_MASK: u32 =
    MONITOR_LONG_GC | MONITOR_LARGE_HEAP | MONITOR_LONG_SCHEDULE | MONITOR_LONG_MSGQ;

/// The lowest `long_gc` and `long_schedule` milliseconds and `large_heap`
/// words any session monitors, `0` for off (`erts_system_monitor_long_gc`,
/// `erts_system_monitor_long_schedule`, `erts_system_monitor_large_heap`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemMonitorLimits {
    pub long_gc: u64,
    pub long_schedule: u64,
    pub large_heap: u64,
}

/// Relaxed mirror of the registry's monitor settings for emit sites: its
/// [`TraceRegistry::monitor_flags`] and [`TraceRegistry::monitor_limits`],
/// republished after every change. Everything stays zero while nothing is
/// monitored, so an emit site pays one load.
#[derive(Debug, Default)]
pub struct MonitorFlags {
    flags: AtomicU32,
    long_gc: AtomicU64,
    long_schedule: AtomicU64,
    large_heap: AtomicU64,
    /// Counts publications, so a process's `long_message_queue` watch knows
    /// when to reread the sessions' limits.
    generation: AtomicU64,
    /// `erts_debug:set_internal_state(test_long_gc_sleep, Ms)`: milliseconds
    /// every monitored collection sleeps before it is timed as finished
    /// (`erts_test_long_gc_sleep`, erl_gc.c).
    test_long_gc_sleep: AtomicU64,
}

impl MonitorFlags {
    #[inline(always)]
    pub fn get(&self) -> u32 {
        self.flags.load(Ordering::Relaxed)
    }

    /// Republishes `registry`'s settings.
    pub fn publish(&self, registry: &TraceRegistry) {
        let limits = registry.monitor_limits();
        self.long_gc.store(limits.long_gc, Ordering::Relaxed);
        self.long_schedule
            .store(limits.long_schedule, Ordering::Relaxed);
        self.large_heap.store(limits.large_heap, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
        let flags = registry.monitor_flags();
        self.flags.store(flags, Ordering::Relaxed);
    }

    pub fn limits(&self) -> SystemMonitorLimits {
        SystemMonitorLimits {
            long_gc: self.long_gc.load(Ordering::Relaxed),
            long_schedule: self.long_schedule.load(Ordering::Relaxed),
            large_heap: self.large_heap.load(Ordering::Relaxed),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    pub fn test_long_gc_sleep(&self) -> u64 {
        self.test_long_gc_sleep.load(Ordering::Relaxed)
    }

    pub fn set_test_long_gc_sleep(&self, ms: u64) {
        self.test_long_gc_sleep.store(ms, Ordering::Relaxed);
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
    /// A barrier `schedulers` (at least one) acknowledge before `reply` goes
    /// to `requester`.
    pub fn new(schedulers: u32, requester: RawWord, reply: DetachedTerm) -> Arc<Self> {
        debug_assert!(schedulers > 0, "a barrier needs a participant");
        Arc::new(Self {
            remaining: AtomicU32::new(schedulers),
            requester,
            reply: std::sync::Mutex::new(Some(reply)),
        })
    }

    /// Records one scheduler's acknowledgement; the last returns the reply.
    /// Each of the `schedulers` the barrier was made for acknowledges once.
    pub fn acknowledge(&self) -> Option<DetachedTerm> {
        let before = self.remaining.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(before > 0, "more acknowledgements than schedulers");
        if before == 1 {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn state(value: i64) -> DetachedTerm {
        DetachedTerm::immediate(RawWord::small(value))
    }

    #[test]
    fn a_cleaner_signal_clears_only_the_sessions_of_its_own_round() {
        let mut registry = TraceRegistry {
            cleaner_wait: vec![7],
            ..TraceRegistry::default()
        };
        assert!(registry.next_cleaner_round());
        let first = registry.cleaner_round;
        assert_eq!(registry.cleaner_sessions(first), [7]);

        registry.cleaner_wait = vec![8];
        assert!(registry.next_cleaner_round());
        // A signal of the finished round no longer names its sessions, and does
        // not name the next round's before the next round sends its own.
        assert!(registry.cleaner_sessions(first).is_empty());
        assert_eq!(registry.cleaner_sessions(registry.cleaner_round), [8]);
        assert!(!registry.next_cleaner_round());
    }

    #[test]
    fn destroying_a_session_frees_only_its_own_state() {
        let mut registry = TraceRegistry::default();
        let tracer = RawWord::local_pid(0, 0, 1);
        let kept = registry.create_session(11, 1, SessionTracer::Local(tracer));
        let gone = registry.create_session(12, 2, SessionTracer::Local(tracer));
        for session in [kept, gone] {
            registry.change_new_procs(Some(session), true, 1, Some(tracer));
        }
        let same = |_: &DetachedTerm| false;
        let kept_handle = registry
            .intern_module_tracer(Some(kept), false, 7, &state(1), same)
            .unwrap();
        let gone_handle = registry
            .intern_module_tracer(Some(gone), false, 7, &state(2), same)
            .unwrap();

        // A name or reference that does not match the live session changes nothing.
        assert!(matches!(
            registry.destroy_session(None, 11, gone),
            DestroyOutcome::NotASession
        ));
        assert!(matches!(
            registry.destroy_session(Some(99), 12, gone),
            DestroyOutcome::NotASession
        ));
        assert_eq!(registry.new_procs.len(), 2);
        assert!(registry.module_tracer(gone_handle).is_some());

        let DestroyOutcome::Destroyed(retired) = registry.destroy_session(Some(2), 12, gone) else {
            panic!("the strong handle names the live session");
        };
        assert_eq!(retired.session.weak_id, gone);
        assert_eq!(retired.module_tracers.len(), 1);
        assert!(registry.new_procs.iter().all(|t| t.session == Some(kept)));
        assert!(registry.module_tracer(gone_handle).is_none());
        assert_eq!(
            registry.module_tracer(kept_handle).map(|t| t.session),
            Some(Some(kept))
        );
        assert!(matches!(
            registry.destroy_session(Some(2), 12, gone),
            DestroyOutcome::AlreadyDestroyed
        ));
        assert!(matches!(
            registry.destroy_session(None, 12, gone),
            DestroyOutcome::NotASession
        ));
        // A later tracer does not take the freed handle, and a destroyed
        // session gains none.
        let next = registry.intern_module_tracer(Some(kept), false, 7, &state(3), same);
        assert_ne!(next, Some(gone_handle));
        assert_eq!(
            registry.intern_module_tracer(Some(gone), false, 7, &state(4), same),
            None
        );
    }
}
