//! Per-MFA match-spec storage and per-session trace registries.
//!
//! The container-independent trace state types: the per-MFA pattern table
//! ([`TraceRegistry`]), the per-session map ([`SessionMap`]), the opaque
//! session handle ([`TraceSessionHandle`]), and the stored match-spec value
//! ([`MatchSpecValue`]). They hold trace state but know nothing about where
//! that state is owned: the per-VM container (`VmRegistries` in
//! `dreamvm-bif-erlang`) embeds a [`SessionMap`] and the BIF surface drives
//! these types. Keeping the types here lets the interpreter, BIF surface,
//! and scheduler share them without reaching up into the BIF crate.
//!
//! OTP analog: the `erts_trace_session_list` linked list rooted at
//! `erts_trace_session_0`, plus the per-function `ErtsCodeInfo` breakpoint
//! metadata.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use dreamvm_term::OwnedTerm;
use dreamvm_term::{ErasedResource, Pid as ErlPid, Port as ErlPort, Ref};
use erly_symbols::Atom;

use crate::message::SystemMonitorSnapshot;

/// One selected trace match program retained by the lower registry.
///
/// The registry owns the exact program `Arc` but does not know the layer-7
/// compiler or evaluator that produced it. Implementations expose only a
/// consuming conversion to `Any`; the selected interpreter must downcast to
/// its exact compiler type before evaluation and rejects a foreign program.
#[doc(hidden)]
pub trait SelectedTraceMatchProgram: Any + Send + Sync {
    /// Preserve the exact `Arc` while erasing only its concrete Rust type.
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
    /// Retain the exact admitted source for destination-owned trace-info read-back.
    fn source_for_trace_info(&self) -> OwnedTerm;
}

/// Purpose-specific retained owner for one selected trace match program.
#[derive(Clone)]
#[doc(hidden)]
pub struct SelectedTraceMatchProgramRef(Arc<dyn SelectedTraceMatchProgram>);

impl SelectedTraceMatchProgramRef {
    /// Publish one exact compiled program without exposing its source backing.
    pub fn new(program: Arc<dyn SelectedTraceMatchProgram>) -> Self {
        Self(program)
    }

    /// Retain the canonical source without exposing compiler storage.
    pub fn source_for_trace_info(&self) -> OwnedTerm {
        self.0.source_for_trace_info()
    }

    /// Recover the exact compiler-owned program type for evaluation.
    ///
    /// A registry entry from a foreign implementation fails closed rather
    /// than being treated as an unconditional pattern.
    pub fn downcast_arc<T>(&self) -> Option<Arc<T>>
    where
        T: Any + Send + Sync,
    {
        self.0.clone().into_any().downcast::<T>().ok()
    }
}

impl std::fmt::Debug for SelectedTraceMatchProgramRef {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedTraceMatchProgramRef")
            .finish_non_exhaustive()
    }
}

/// One selected call-pattern value frozen for evaluation outside the registry
/// lock.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum SelectedCallTracePattern {
    /// The breakpoint is unconditional.
    Enable,
    /// The exact immutable program retained by this session.
    Program(SelectedTraceMatchProgramRef),
}

/// Source-free destination retained by one selected trace event.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum SelectedTraceDestination {
    /// Process mailbox delivery.
    Process(ErlPid),
    /// Port output through the selected driver terminal.
    Port(ErlPort),
    /// Tracer-module callback with its exact detached state owner.
    Module { module: Atom, state: OwnedTerm },
}

/// Canonical ordering and mutation identity of one selected tracee row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedTraceeRegistration {
    /// Stable linked-list order; replacement does not move the tracee.
    pub registration_order: u64,
    publication_revision: u64,
}

/// One tracee's selected tracer association.
///
/// A session association stays weak so registry membership cannot keep a
/// session alive after its final strong magic reference is collected.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum SelectedTraceeAssociation {
    /// An explicit tracer or the caller fallback of a tracer-less session.
    Direct(SelectedTraceDestination),
    /// The tracer owned by a live custom session handle.
    Session(Weak<SelectedTraceSessionHandle>),
}

impl SelectedTraceeAssociation {
    fn has_destination(&self) -> bool {
        match self {
            Self::Direct(_) => true,
            Self::Session(handle) => handle
                .upgrade()
                .is_some_and(|handle| !matches!(handle.tracer(), SelectedSessionTracer::Undefined)),
        }
    }

    /// Resolve a snapshot destination without extending session lifetime in
    /// the registry itself. A retired session or undefined tracer has no route.
    #[must_use]
    pub fn destination(&self) -> Option<SelectedTraceDestination> {
        match self {
            Self::Direct(destination) => Some(destination.clone()),
            Self::Session(handle) => match handle.upgrade()?.tracer() {
                SelectedSessionTracer::Undefined => None,
                SelectedSessionTracer::Pid(pid) => {
                    Some(SelectedTraceDestination::Process(pid.clone()))
                }
                SelectedSessionTracer::Port(port) => {
                    Some(SelectedTraceDestination::Port(port.clone()))
                }
                SelectedSessionTracer::Module { module, state } => {
                    Some(SelectedTraceDestination::Module {
                        module: module.clone(),
                        state: state.clone(),
                    })
                }
            },
        }
    }
}

/// Authority selecting one call event and its terminal marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedCallTraceRoutePurpose {
    /// The tracee's process association supplies flags.
    Ordinary,
    /// The breakpoint supplies its own tracer and fixed call/timestamp flags.
    Meta,
}

/// One process-mailbox call route frozen for a selected call site.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SelectedCallTraceRoute {
    pub purpose: SelectedCallTraceRoutePurpose,
    /// Exact meta row identity, absent for ordinary process association routes.
    pub meta_revision: Option<u64>,
    /// Session whose tracee membership and pattern selected this event.
    pub session_id: u64,
    /// Exact provider generation observed with this route.
    pub generation: u64,
    /// Exact process, port, or module destination for this session's event.
    pub destination: SelectedTraceDestination,
    /// Exact session flags observed with the route.
    ///
    /// Entry admission uses this session-local snapshot. A match body can
    /// change it, so call emission samples the session again after evaluation.
    /// The process PCB is only the union fast path.
    pub flags: u32,
    /// Match program or unconditional enable.
    pub pattern: SelectedCallTracePattern,
    /// Whether this breakpoint came from the local surface.
    pub local: bool,
}

/// One session's process-event route, ordered by its tracee registration.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SelectedProcTraceRoute {
    pub session_id: u64,
    pub destination: SelectedTraceDestination,
    pub flags: u32,
    /// OTP prepends each new tracer ref to the tracee's list.
    registration_order: u64,
}

/// A process-route snapshot could not reserve its complete result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedProcTraceSnapshotRejection {
    Allocation,
}

/// Scheduler context boundary observed before or after an execution slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedScheduleTraceOperation {
    In,
    Out,
    InExiting,
    OutExiting,
    OutExited,
}
impl SelectedScheduleTraceOperation {
    #[must_use]
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::InExiting => "in_exiting",
            Self::OutExiting => "out_exiting",
            Self::OutExited => "out_exited",
        }
    }
    #[must_use]
    pub fn flag(self) -> u32 {
        match self {
            Self::In | Self::Out => crate::flags::TRACE_SCHED | crate::flags::TRACE_SCHED_PROCS,
            _ => crate::flags::TRACE_SCHED_EXIT,
        }
    }
}

/// Selected message-event class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedMessageTraceClass {
    /// Sender-side event before payload publication.
    Send,
    /// Receiver-side event when the message becomes visible.
    Receive,
}

/// One process-mailbox message-event route frozen outside the registry lock.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SelectedMessageTraceRoute {
    /// Session whose tracee membership and event pattern selected this event.
    pub session_id: u64,
    /// Exact provider generation observed with this route.
    pub generation: u64,
    /// Exact process, port, or module destination for this session's event.
    pub destination: SelectedTraceDestination,
    /// Exact session-local flags which shape this event.
    pub flags: u32,
    /// Optional program for the session's event class.
    pub program: Option<SelectedTraceMatchProgramRef>,
}

type RetainedTraceMatchSpec = SelectedTraceMatchProgramRef;

type RetainedMetaTracerState = OwnedTerm;

/// The `MatchSpec` value stored per MFA.
///
/// DREAM stores a simplified version:
/// - `Enable` = `trace_pattern(MFA, true, ...)`: trace all calls.
/// - `Disable` = `trace_pattern(MFA, false, ...)`: disable tracing.
/// - `MatchSpec(Program)` = compiled program retained for exact call-site
///   evaluation and source read-back by the selected interpreter.
#[derive(Debug, Clone)]
pub enum MatchSpecValue {
    /// All calls to this MFA are traced.
    Enable,
    /// Call tracing disabled for this MFA.
    Disable,
    /// Full match-spec stored for read-back; evaluated at the call site.
    MatchSpec(RetainedTraceMatchSpec),
}

/// One call-profile breakpoint's effective state.
///
/// The `Disabled` variant is an exclusion tombstone. It lets a narrow clear
/// shadow a broader wildcard without discarding the broader pattern for other
/// functions, mirroring OTP's per-function breakpoint bits while DREAM stores
/// wildcard patterns compactly.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ProfilePatternState {
    /// The breakpoint is installed and accumulating.
    Active,
    /// The breakpoint is installed and readable but not accumulating.
    Paused,
    /// No breakpoint is installed for this coverage, even under a broader
    /// active or paused wildcard.
    Disabled,
}

/// The tracer selected for one retained meta-trace pattern.
///
/// OTP keeps this identity beside the meta match program in
/// `BpMetaTracer`. DREAM retains the same state separately from ordinary call
/// patterns so a meta install cannot activate the ordinary call-trace path.
/// The call boundary emits meta events independently of ordinary process
/// call flags. `trace_info` reads this selection and its match source.
#[derive(Debug, Clone)]
pub enum MetaTracer {
    /// Installed meta breakpoint whose status callback cleared its tracer.
    Removed,
    /// Resolve to the calling process at the internal test seam. Public BIF
    /// entry points replace this with [`Self::Process`] before publication.
    Default,
    /// A process tracer selected by `meta` or `{meta, Pid}`.
    Process(ErlPid),
    /// A port tracer selected by `{meta, Port}`.
    Port(ErlPort),
    /// A tracer module and its detached state from `{meta, Module, State}`.
    Module {
        /// Tracer module atom.
        module: Atom,
        /// Tracer callback state retained outside the caller's heap.
        state: RetainedMetaTracerState,
    },
}

/// One retained per-MFA meta-trace breakpoint.
///
/// This record is deliberately distinct from [`TraceRegistry::patterns`].
/// The ordinary call emitter and `trace_info(MFA, traced | match_spec)` consult
/// only that ordinary table, so retained meta state cannot leak into the
/// ordinary call surface.
#[derive(Debug, Clone)]
pub struct MetaPattern {
    /// Non-repeating publication generation of this exact canonical row.
    pub revision: u64,
    /// Validated meta match source, or an unconditional enable.
    pub match_spec: MatchSpecValue,
    /// Tracer selected for meta events.
    pub tracer: MetaTracer,
}

/// A session's trace pattern for one message-event class (`send` or
/// `'receive'`).
///
/// Unlike a call pattern, which is keyed per MFA, a session holds exactly one
/// send pattern and one `'receive'` pattern. `trace:send/3` and `trace:recv/3`
/// (and the legacy `erlang:trace_pattern(send | 'receive', ...)`) replace the
/// whole slot rather than adding a table entry.
///
/// A session starts with both slots enabled and unconditional. Setting the
/// pattern to `false` turns the slot off and reports nothing. A match-spec list
/// is retained for `trace_info` read-back after the BIF layer validates it.
/// The current send/receive emission path still gates only on [`Self::on`]; it
/// does not yet evaluate this retained source to narrow reported messages.
///
/// OTP analog: `ErtsTracingEvent` (`erts/emulator/beam/erl_trace.h:99`), held
/// per session as the `send_tracing[]` / `receive_tracing[]` arrays;
/// `erl_bif_trace.c:139` seeds both with `on = 1, match_spec = NULL` for every
/// session including the legacy one.
#[derive(Debug, Clone)]
pub struct EventTracing {
    /// Whether the event class is reported at all. `false` suppresses every
    /// event of the class for this session regardless of process trace flags.
    pub on: bool,
    /// The validated match-spec list retained for read-back, or `None` for an
    /// unconditional pattern. Event-time evaluation is not implemented yet.
    /// Only meaningful while `on` is `true`.
    pub match_spec: Option<RetainedTraceMatchSpec>,
}

impl Default for EventTracing {
    fn default() -> Self {
        Self {
            on: true,
            match_spec: None,
        }
    }
}

/// A per-pid call-time accumulator: how many times the MFA was entered in that
/// pid, and the (exclusive) microseconds spent inside it.
///
/// OTP analog: a `bp_pid_timem_bucket_t` (`{pid, count, accumulator}`) in the
/// per-function `bp_pid_timem_hash`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallTimeAcc {
    /// Number of times this MFA was entered in this pid (the OTP-exact column).
    pub count: u64,
    /// Exclusive microseconds spent inside this MFA in this pid (wall-volatile).
    pub time_us: u64,
}

/// One frame of the per-pid call-time cursor stack: the instrumented MFA that
/// is currently executing and the monotonic-microsecond timestamp at which it
/// was entered (or last resumed after a nested instrumented call returned).
///
/// OTP analog: the `(ci, accumulator)` pair on `process_breakpoint_trace_t`.
#[derive(Debug, Clone)]
pub struct CallTimeFrame {
    /// Exact invocation nonce from the process's selected-call generation.
    /// Reset or replacement cannot let an older same-MFA return restore it.
    pub incarnation: core::num::NonZeroU64,
    /// The concrete MFA key whose accumulator this frame charges on exit.
    pub mfa: MfaKey,
    /// Monotonic-microsecond timestamp of the most recent (re-)entry.
    pub entered_us: u64,
}

/// A per-pid call-memory accumulator: how many times the MFA was entered in
/// that pid, and the (exclusive) heap WORDS allocated while inside it.
///
/// The `call_memory` analogue of [`CallTimeAcc`]: `count` is the OTP-exact hit
/// column `tprof`'s `combine_trace` folds; `words` is the per-MFA allocated-word
/// measurement (OTP's `allocator`-dependent column). Where `CallTimeAcc` charges
/// elapsed microseconds between consecutive instrumented calls, this charges the
/// process's cumulative allocated-word delta over the same interval, the same
/// single-slot cursor model OTP runs (`get_allocated_words` read at the call seam
/// rather than the monotonic clock).
///
/// OTP analog: a `bp_pid_timem_bucket_t` in the per-function
/// `bp_pid_timem_hash`, where `accumulator` holds allocated words for the
/// memory breakpoint (`erts_trace_call_acc` with the `ERTS_PSD_CALL_MEMORY_BP`
/// slot).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallMemoryAcc {
    /// Number of times this MFA was entered in this pid (the OTP-exact column).
    pub count: u64,
    /// Exclusive heap words allocated inside this MFA in this pid (the
    /// `call_memory` measurement column, `Words` in `trace_info`'s
    /// `[{Pid, Count, Words}]`).
    pub words: u64,
}

/// One frame of the per-pid call-memory cursor: the instrumented MFA currently
/// executing and the process's cumulative allocated-word count at the moment it
/// was (re-)entered. The `call_memory` analogue of [`CallTimeFrame`]: on the
/// next instrumented call-enter the delta `now_words - entered_words` is charged
/// to this MFA's accumulator, then the cursor advances.
///
/// OTP analog: the `(ci, accumulator)` pair on `process_breakpoint_trace_t`
/// where `accumulator` is `get_allocated_words(c_p, pbt->allocated)`.
#[derive(Debug, Clone)]
pub struct CallMemoryFrame {
    /// The concrete MFA key whose accumulator this frame charges on the next
    /// instrumented call-enter / return.
    pub mfa: MfaKey,
    /// The process's cumulative allocated-word count at the most recent
    /// (re-)entry of this MFA.
    pub entered_words: u64,
    /// Exact invocation that owns this cursor, including same-MFA recursion.
    pub incarnation: core::num::NonZeroU64,
}

/// Monotonic time in microseconds, backed by a process-wide `Instant` epoch.
///
/// Used by the call-time accumulator for enter/exit timestamping. Strictly
/// non-decreasing, so `now - entered` never underflows. The absolute origin is
/// arbitrary (first-use); only deltas are meaningful, exactly as OTP's
/// `get_mtime` monotonic source is used in `erts_trace_call_acc`.
pub fn monotonic_micros() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// A key into the trace pattern table.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MfaKey {
    /// Erlang module name string.
    pub module: String,
    /// Erlang function name string.
    pub function: String,
    /// Arity, or `u32::MAX` for a wildcard.
    pub arity: u32,
}

/// A session's deferred `trace_pattern(on_load, How, FlagList)` pattern.
///
/// `on_load` is not a function: it is the subject that asks for a pattern to be
/// installed on code that is *not loaded yet*. OTP keeps it on the session
/// rather than in any breakpoint, and replays it as a module-scope
/// `{M,'_','_'}` pattern each time a module becomes current
/// (`beam_bif_load.c::set_on_load_trace_pattern`, reached from
/// `staging_epilogue` after the staging code index is committed). It is the
/// only mechanism by which an already-installed pattern reaches later code;
/// an ordinary pattern is resolved once, against the code loaded when it ran.
///
/// `eprof` and `fprof` both install one on every run
/// (`tools/src/eprof.erl::set_pattern_trace` uses `[call_time]`,
/// `tools/src/fprof.erl::trace_on` uses `[local]` with a match spec), so a
/// module loaded during a profiling window is covered on OTP.
///
/// The fields mirror `ErtsTraceSession`'s `on_load_trace_pattern_is_on`,
/// `on_load_trace_pattern_flags`, `on_load_match_spec`,
/// `on_load_meta_match_spec` and `on_load_meta_tracer` one for one, because
/// `change_on_load_trace_pattern` (`erl_bif_trace.c`) merges a new request into
/// them with a four-way state machine rather than replacing them.
#[derive(Debug, Clone, Default)]
pub struct OnLoadPattern {
    /// Whether any on-load pattern is installed. When `false`, every
    /// `trace_info(on_load, _)` item answers `false`, including `all` and an
    /// item name that would otherwise be `badarg`.
    pub is_on: bool,
    /// At least one breakpoint class is selected (`local`, `meta`, or a
    /// profile flag). `false` with [`Self::is_on`] means the global
    /// (exported-entry) scope.
    pub breakpoint: bool,
    /// The `local` breakpoint scope.
    pub local: bool,
    /// The meta breakpoint class.
    pub meta: bool,
    /// The `call_count` profile class.
    pub call_count: bool,
    /// The `call_time` profile class.
    pub call_time: bool,
    /// The `call_memory` profile class.
    pub call_memory: bool,
    /// The compiled match-spec source for the local or global surface, or
    /// `None` for the unconditional `true` short form. OTP stores a `Binary*`
    /// that is `NULL` for `true`, `false`, `pause` and `restart` alike.
    pub match_spec: Option<RetainedTraceMatchSpec>,
    /// The meta surface's own match-spec source, kept separately exactly as
    /// OTP keeps `on_load_meta_match_spec` apart from `on_load_match_spec`.
    pub meta_match_spec: Option<RetainedTraceMatchSpec>,
    /// The tracer meta events would route to.
    pub meta_tracer: Option<MetaTracer>,
}

/// The global per-VM trace registry.
#[derive(Debug, Default)]
pub struct TraceRegistry {
    /// Rootless monitor settings for this trace session, including the legacy
    /// session. OTP keeps these in each `ErtsTraceSession`.
    pub system_monitor: SystemMonitorSnapshot,
    /// The session name passed to `trace:session_create(Name, Tracer, Opts)`
    /// (OTP 27+), stored as its atom-name string. `None` for the default
    /// session (the legacy `erlang:trace/3` path, which has no user name) and
    /// for sessions created before a name was seeded.
    ///
    /// `trace:session_info/1` reports the session as `{Name, Index}`, so the
    /// name must survive from `session_create` to the read-back.
    ///
    /// OTP analog: the `name` field on `ErtsTraceSession`.
    pub name: Option<String>,
    /// Weak link to the selected strong session handle. The registry must not
    /// keep that handle alive: OTP destroys a session when its last magic
    /// reference is collected.
    pub selected_session_handle: Option<Weak<SelectedTraceSessionHandle>>,
    /// Immutable weak identity minted with this selected session.
    pub selected_weak_id: Option<u64>,
    /// Per-MFA global call-trace patterns.
    ///
    /// OTP keeps global export tracing distinct from local call
    /// breakpoints. A breakpoint install can clear this surface without
    /// disturbing an independently retained local pattern, and a global
    /// `false` can clear this surface while leaving the local one active.
    pub patterns: HashMap<MfaKey, MatchSpecValue>,
    /// Per-MFA local call-trace patterns.
    ///
    /// These values are stored independently from [`Self::patterns`], not as
    /// scope markers for entries in that table. The separation preserves
    /// OTP's independent `ERTS_BPF_GLOBAL_TRACE` and
    /// `ERTS_BPF_LOCAL_TRACE` breakpoint classes.
    pub local_patterns: HashMap<MfaKey, MatchSpecValue>,
    /// Per-MFA meta-trace patterns and their independently selected tracers.
    ///
    /// OTP stores these under `ERTS_BPF_META_TRACE`, separate from the local
    /// and global call pattern. DREAM retains publication state here but does
    /// not yet execute meta events or expose meta `trace_info` read-back.
    pub meta_patterns: HashMap<MfaKey, MetaPattern>,
    /// The session's `send` message-event pattern, set by `trace:send/3` and
    /// by the legacy `erlang:trace_pattern(send, MatchSpec, [])`.
    ///
    /// OTP analog: `ErtsTraceSession`'s `send_tracing[]`.
    pub send_tracing: EventTracing,
    /// The session's `'receive'` message-event pattern, set by `trace:recv/3`
    /// and by the legacy `erlang:trace_pattern('receive', MatchSpec, [])`.
    ///
    /// OTP analog: `ErtsTraceSession`'s `receive_tracing[]`.
    pub recv_tracing: EventTracing,
    /// The session-level tracer, set at `trace:session_create(Name, Tracer, [])`
    /// (OTP 27+). When `erts_internal:trace/4` is called on a session whose
    /// flag list carries no explicit `{tracer, Pid}`, this is the tracer the
    /// events route to.
    ///
    /// `None` for the default session (the legacy `erlang:trace/3` path, where
    /// the tracer defaults to the calling process). `:dbg` / `:recon` /
    /// `:redbug` all create a session with a dedicated tracer process and then
    /// call `trace:process(Session, Pid, true, [call])` with no `{tracer,_}` in
    /// the flag list, relying on this session tracer to route events to that
    /// dedicated process rather than to the API caller.
    ///
    /// OTP analog: the `tracer` field on `ErtsTraceSession`, seeded by
    /// `erts_internal:trace_session_create/3`.
    pub session_tracer: Option<ErlPid>,
    /// Per-MFA call-count breakpoint patterns.
    ///
    /// Set by `trace_pattern(MFA, MatchSpec, [call_count])`. Cleared when
    /// `trace_pattern(MFA, false, [call_count])` or `trace_pattern(MFA, false, [])`
    /// disables the pattern.
    ///
    /// [`ProfilePatternState::Paused`] keeps its accumulator readable without
    /// incrementing. [`ProfilePatternState::Disabled`] is a narrow exclusion
    /// under a broader wildcard.
    ///
    /// OTP: `pause` clears `ERTS_BPF_COUNT_ACTIVE` but keeps `ERTS_BPF_COUNT`;
    /// `erts_is_count_break` reads the count off `ERTS_BPF_COUNT`, so a paused
    /// count is still observable. `cprof:pause/0` (`tr({'_','_','_'}, pause)`)
    /// relies on exactly this: it pauses the wildcard breakpoint, then
    /// `cprof:analyse/1` reads the per-MFA counts back.
    ///
    /// OTP: `ERTS_PAT_META_FLAGS` + `erts_smp_atomic_t call_count` per-function
    /// on the BEAM code pointer's `ErtsCodeInfo`. DREAM stores a compact
    /// registry pattern map rather than embedding counters in the code layout.
    pub call_count_patterns: HashMap<MfaKey, ProfilePatternState>,
    /// Per-MFA call-count accumulators.
    ///
    /// Incremented when the most-specific covering pattern is active. Reset to
    /// 0 when `trace_pattern(MFA, restart, [call_count])` is called.
    ///
    /// OTP analog: `call_count_get_and_reset`.
    pub call_counts: HashMap<MfaKey, u64>,
    /// MFAs for which call-time tracking is enabled (`:eprof` substrate).
    ///
    /// Set by `trace_pattern(MFA, MatchSpec, [call_time])`. The `call_time`
    /// analogue of [`Self::call_count_patterns`]: where `call_count` records
    /// only a per-MFA hit count, `call_time` additionally accumulates the
    /// (exclusive) wall time spent inside the function, broken out per pid.
    ///
    /// OTP: `ERTS_BPF_TIME_TRACE | ERTS_BPF_TIME_TRACE_ACTIVE` set by
    /// `erts_set_time_trace_bif`; the per-function `BpDataTime` word holds the
    /// accumulator. `eprof:set_pattern_trace/2` installs `[call_time]` on the
    /// `{'_','_','_'}` wildcard. Paused and disabled entries have the same
    /// override semantics as [`Self::call_count_patterns`].
    pub call_time_patterns: HashMap<MfaKey, ProfilePatternState>,
    /// Per-MFA, per-pid call-time accumulators.
    ///
    /// `eprof` pauses the pattern on `profile_stop` and then reads the
    /// accumulators back via
    /// `trace_info(Mfa, call_time)`, so a paused breakpoint must keep its
    /// per-pid accumulators readable while no longer accumulating new samples,
    /// exactly the `call_count` pause contract. `false` clears the accumulator;
    /// `restart` zeroes it.
    ///
    /// `call_times[mfa][pid] = (count, time_us)`: the per-pid call count and
    /// the (exclusive) microseconds spent inside that MFA. Read back by
    /// `trace_info(Mfa, call_time)` as `[{Pid, Count, Sec, USec}]` where
    /// `Sec = time_us / 1_000_000` and `USec = time_us rem 1_000_000`.
    ///
    /// `count` is the deterministic, OTP-exact column (eprof reports it);
    /// `time_us` is wall-volatile (asserted present, never by value).
    ///
    /// OTP analog: `erts_build_timem_info` builds `TUPLE4(pid, count, sec,
    /// usec)` per bucket from the `bp_pid_timem_hash`.
    pub call_times: HashMap<MfaKey, HashMap<ErlPid, CallTimeAcc>>,
    /// Per-pid call-time cursor: the instrumented MFA currently executing in
    /// that pid plus when it was entered (microseconds, monotonic).
    ///
    /// Mirrors the enter-side of OTP's per-process `process_breakpoint_trace_t`
    /// (`pbt`, the `ERTS_PROC_GET_CALL_TIME` slot): on each call-enter the
    /// previously active instrumented MFA's elapsed time (`now - entered`) is
    /// flushed into its accumulator, then the cursor advances to the new callee
    /// at `now`. A single slot per pid (not a stack), so this charges each
    /// instrumented MFA the wall time from its entry until the *next*
    /// instrumented call in the same pid: bounded, leak-free, and requiring no
    /// return-pairing (which would entangle the interpreter's tail-call
    /// machinery). The per-pid CALL COUNT is exact regardless; the microseconds
    /// are wall-volatile (asserted present, never by value, per the eprof
    /// differential discipline).
    ///
    /// OTP keeps the slot in process-local PSD and additionally restores the
    /// caller on `return_to` for *exclusive* (self) time; DREAM keeps the slot
    /// in the registry keyed by pid and drops the return-restore refinement.
    ///
    /// OTP analog: `erts_trace_call_acc`.
    pub call_time_cursors: HashMap<ErlPid, CallTimeFrame>,
    /// MFAs for which call-memory tracking is enabled (`tprof` `call_memory`
    /// type, OTP 27+).
    ///
    /// Set by `trace_pattern(MFA, MatchSpec, [call_memory])`. The `call_memory`
    /// analogue of [`Self::call_time_patterns`]: OTP accounts the per-call heap
    /// words allocated, broken out per pid, alongside the hit count
    /// (`trace_info(MFA, call_memory)` -> `[{Pid, Count, Words}]`).
    ///
    /// DREAM accounts both the per-pid hit count and cumulative allocated heap
    /// words. The interpreter maintains a process-level allocated-word counter
    /// while call-memory tracing is active. Call-enter and return hooks snapshot
    /// that counter and charge each delta through
    /// [`Self::call_memory_cursors`] into [`Self::call_memories`].
    ///
    /// OTP: `ERTS_BPF_MEM_TRACE | ERTS_BPF_MEM_TRACE_ACTIVE` set by
    /// `erts_set_memory_trace_bif`; the per-function `BpDataTime`-shaped
    /// accumulator holds `{count, allocated}`. `tprof`'s `enable_pattern`
    /// installs `[call_memory]` on the `{'_','_','_'}` wildcard. Paused and
    /// disabled entries have the same override semantics as
    /// [`Self::call_count_patterns`].
    pub call_memory_patterns: HashMap<MfaKey, ProfilePatternState>,
    /// Per-MFA, per-pid call-memory accumulators (hit count + allocated words).
    ///
    /// `call_memories[mfa][pid] = CallMemoryAcc { count, words }`. Read back by
    /// `trace_info(Mfa, call_memory)` as `[{Pid, Count, Words}]`. The `Count`
    /// column is OTP-exact: it is the same per-call hit count `call_count`
    /// records, which is what `tprof`'s `combine_trace({call_memory, Mem})`
    /// sums. The `Words` column is the cumulative heap words allocated while
    /// inside this MFA, charged by the per-pid [`Self::call_memory_cursors`]
    /// delta (the `call_time` allocated-words analogue); a non-zero `Words` is
    /// what lets `tprof`'s `Words > 0` filter keep the entry.
    pub call_memories: HashMap<MfaKey, HashMap<ErlPid, CallMemoryAcc>>,
    /// Per-pid call-memory cursor: the instrumented MFA currently executing in
    /// that pid plus the process's cumulative allocated-word count when it was
    /// entered.
    ///
    /// The `call_memory` analogue of [`Self::call_time_cursors`]: a single slot
    /// per pid (not a stack). On each instrumented call-enter the previously
    /// active MFA's allocated-word delta (`now_words - entered_words`) is flushed
    /// into its accumulator, then the cursor advances to the new callee at the
    /// current word count. This charges each instrumented MFA the words
    /// allocated from its entry until the *next* instrumented call in the same
    /// pid: bounded, leak-free, no return-pairing required, mirroring the
    /// `call_time` model exactly.
    ///
    /// OTP analog: `erts_trace_call_acc` with the `ERTS_PSD_CALL_MEMORY_BP`
    /// slot; `accum` is `get_allocated_words(c_p, pbt->allocated)`.
    pub call_memory_cursors: HashMap<ErlPid, CallMemoryFrame>,
    /// Sole per-session tracee membership, effective flags, and exact tracer association.
    /// The last tuple field records when this tracee joined the session;
    /// updates retain that registration order.
    pub selected_tracees:
        HashMap<ErlPid, (u32, SelectedTraceeAssociation, SelectedTraceeRegistration)>,
    /// Sole future-process default for this session. A new process imports
    /// these flags and this exact process, port, module or session association
    /// at birth.
    pub selected_new_process_trace: Option<(u32, SelectedTraceeAssociation)>,
    /// Sole per-session Port membership and tracer association. Keys are
    /// qualified original Port identities, never recreated wire coordinates.
    pub selected_port_tracees:
        HashMap<dreamvm_term::Port, (u32, SelectedTraceeAssociation, SelectedTraceeRegistration)>,
    /// Future-Port default consumed by the same canonical birth transaction.
    pub selected_new_port_trace: Option<(u32, SelectedTraceeAssociation)>,
    /// The session's deferred `trace_pattern(on_load, ...)` pattern, replayed
    /// at module scope every time a module's code becomes current.
    pub on_load: OnLoadPattern,
}

impl TraceRegistry {
    /// Whether a call to `(module, function, arity)` should be traced.
    ///
    /// Matches the exact key only; a wildcard pattern
    /// (`trace_pattern({M, '_', '_'}, ...)`) does not answer here.
    pub fn is_call_traced(&self, module: &str, function: &str, arity: u32) -> bool {
        // The overwhelmingly common state is a session with no patterns at
        // all. Answering it from the map's length costs nothing, where
        // building the owned key first allocates two `String`s per query.
        if self.patterns.is_empty() && self.local_patterns.is_empty() {
            return false;
        }
        let key = MfaKey {
            module: module.to_string(),
            function: function.to_string(),
            arity,
        };
        for surface in [&self.local_patterns, &self.patterns] {
            match surface.get(&key) {
                Some(MatchSpecValue::Enable) | Some(MatchSpecValue::MatchSpec(_)) => return true,
                Some(MatchSpecValue::Disable) | None => {}
            }
        }
        false
    }
}

/// Session ID for the legacy (session-less) `erlang:trace/3` path.
///
/// OTP uses an implicit `erts_trace_session_0` as the default session for the
/// pre-27 `erlang:trace/3` API. DREAM uses session ID 0 as the same sentinel.
pub const SESSION_DEFAULT: u64 = 0;

static NEXT_SELECTED_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_SELECTED_WEAK_ID: AtomicU64 = AtomicU64::new(0);

/// Exhaustion of the source-free session or weak-reference identity domain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectedTraceSessionIdentityExhausted;

/// Stable identity of one custom session, independent of the live list rank.
///
/// OTP allocates the weak ID monotonically in `erts_trace_session_init`.
/// Removing another session must not change a surviving handle's weak half.
#[derive(Clone, Debug)]
pub struct SelectedTraceSessionIdentity {
    id: u64,
    name: Atom,
    weak_id: u64,
}

impl SelectedTraceSessionIdentity {
    /// Mint a custom session identity before any registry publication.
    ///
    /// A refused return may leave a gap in either counter. Neither counter is
    /// a live-session rank, so a gap does not change any visible identity.
    ///
    /// # Errors
    ///
    /// Returns exhaustion when either nonwrapping identity counter is full.
    pub fn mint(name: Atom) -> Result<Self, SelectedTraceSessionIdentityExhausted> {
        let id = NEXT_SELECTED_SESSION_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .map_err(|_| SelectedTraceSessionIdentityExhausted)?;
        let weak_id = NEXT_SELECTED_WEAK_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .map_err(|_| SelectedTraceSessionIdentityExhausted)?;
        Ok(Self { id, name, weak_id })
    }

    /// Internal registry key; zero is reserved for the legacy session.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Atom in the weak half of the public session tuple.
    #[must_use]
    pub fn name(&self) -> &Atom {
        &self.name
    }

    /// Monotonic weak reference ID in the public session tuple.
    #[must_use]
    pub fn weak_id(&self) -> u64 {
        self.weak_id
    }
}

/// Rootless selected tracer owner retained by the strong session handle.
///
/// An arbitrary tracer-module state is detached before publication. The
/// selected BIF owner decides how to dispatch that module and how to retire
/// its state after the session closes.
#[derive(Clone, Debug)]
pub enum SelectedSessionTracer {
    /// An absent tracer, as for OTP's internal `undefined` input.
    Undefined,
    /// A local process tracer.
    Pid(ErlPid),
    /// A local port tracer.
    Port(ErlPort),
    /// A registered tracer module with its exact detached state.
    Module {
        /// Tracer module selected by the validated trace request.
        module: Atom,
        /// Immutable detached state passed to the tracer module.
        state: OwnedTerm,
    },
}

/// Selected strong session payload stored behind one magic reference.
///
/// The per-VM registry retains only a [`Weak`] edge. Final magic-reference
/// retirement invokes the supplied callback once after publication. That
/// callback must enqueue cleanup outside the destructor and must not acquire
/// the trace registry lock inline, since retirement may occur during another
/// trace transaction. Explicit destroy may already have removed the session;
/// the owner callback must treat that case as a no-op.
pub struct SelectedTraceSessionHandle {
    identity: SelectedTraceSessionIdentity,
    reference: Ref,
    tracer: SelectedSessionTracer,
    armed: AtomicBool,
    on_last_drop: Option<Box<dyn Fn(u64) + Send + Sync>>,
}

impl std::fmt::Debug for SelectedTraceSessionHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedTraceSessionHandle")
            .field("identity", &self.identity)
            .field("tracer", &self.tracer)
            .field("armed", &self.armed.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl SelectedTraceSessionHandle {
    /// Prepare a strong handle. It remains unarmed until its return terminal
    /// and registry publication both complete.
    pub fn new(
        identity: SelectedTraceSessionIdentity,
        reference: Ref,
        tracer: SelectedSessionTracer,
        on_last_drop: impl Fn(u64) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            identity,
            reference,
            tracer,
            armed: AtomicBool::new(false),
            on_last_drop: Some(Box::new(on_last_drop)),
        })
    }

    /// Source-free identity copied into the public handle and registry row.
    #[must_use]
    pub fn identity(&self) -> &SelectedTraceSessionIdentity {
        &self.identity
    }

    /// Exact tracer shape and detached module state retained by this handle.
    #[must_use]
    pub fn tracer(&self) -> &SelectedSessionTracer {
        &self.tracer
    }

    /// Reject a magic reference with the right payload type but wrong identity.
    #[must_use]
    pub fn matches_reference(&self, reference: &Ref) -> bool {
        &self.reference == reference
    }

    /// Exact identity for comparison inside a lexical magic-reference
    /// callback. This is an identity view, not the payload or mint authority.
    #[must_use]
    pub fn reference_identity(&self) -> &Ref {
        &self.reference
    }

    /// Enable last-handle retirement only after the VM publishes the session.
    pub fn arm_after_publish(&self) {
        self.armed.store(true, Ordering::Release);
    }
}

fn retain_selected_retirement_failure(
    first: &mut Option<Box<dyn core::any::Any + Send>>,
    result: std::thread::Result<()>,
) {
    if let Err(incident) = result {
        if first.is_none() {
            *first = Some(incident);
        } else if let Err(secondary) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            core::mem::forget(secondary);
        }
    }
}

impl Drop for SelectedTraceSessionHandle {
    fn drop(&mut self) {
        let callback = self.on_last_drop.take();
        let tracer = core::mem::replace(&mut self.tracer, SelectedSessionTracer::Undefined);
        let mut first = None;
        if self.armed.load(Ordering::Acquire)
            && let Some(callback) = callback.as_ref()
        {
            retain_selected_retirement_failure(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    callback(self.identity.id)
                })),
            );
        }
        retain_selected_retirement_failure(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(tracer))),
        );
        retain_selected_retirement_failure(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(callback))),
        );
        if let Some(incident) = first {
            std::panic::resume_unwind(incident);
        }
    }
}

/// Original selected-session owners admitted into one call's cold cleanup source.
#[doc(hidden)]
#[derive(Default)]
pub struct SelectedTraceSessionRetirementSource {
    /// Exact upgraded handle, retained before any scalar liveness result escapes.
    pub handle: Option<Arc<SelectedTraceSessionHandle>>,
    /// Exact removed row, retained without allocating after removal.
    pub registry: Option<TraceRegistry>,
}

impl SelectedTraceSessionRetirementSource {
    /// Independently retire the original row and handle after all runtime loans.
    ///
    /// # Errors
    /// Returns the first retirement panic after containing later incidents.
    pub fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        if let Some(registry) = self.registry {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                registry.retire_selected_sources()
            })) {
                Ok(result) => retain_selected_retirement_failure(&mut first, result),
                Err(incident) => retain_selected_retirement_failure(&mut first, Err(incident)),
            }
        }
        retain_selected_retirement_failure(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.handle))),
        );
        first.map_or(Ok(()), Err)
    }
}

/// Opaque trace session handle stored in the resource slot of the strong
/// `{Resource, WeakRef}` Erlang session term.
///
/// Allocated by `erts_internal:trace_session_create/3` and freed by
/// `erts_internal:trace_session_destroy/1`. The `id` is the key into
/// [`SessionMap`] on the per-VM `VmRegistries` (in `dreamvm-bif-erlang`).
///
/// OTP analog: `ErtsTraceSession`.
pub struct TraceSessionHandle {
    /// Per-VM-unique session identifier. 0 is reserved for the default session.
    pub id: u64,
    /// Name copied into the weak half of the strong session handle.
    pub name: String,
    /// Weak identity copied into the weak half of the strong session handle.
    pub weak_id: u64,
}

impl ErasedResource for TraceSessionHandle {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Per-VM map from session ID to its independent trace registry.
///
/// Session 0 (`SESSION_DEFAULT`) is the legacy path used by
/// `erlang:trace/3` and `erlang:trace_pattern/3`.  IDs >= 1 are allocated
/// by `session_create` and freed by `session_destroy`.
///
/// `get_or_default_mut` lazily inserts an empty `TraceRegistry` for any
/// session that has not been written to yet, matching OTP's semantics where
/// the default session always exists and custom sessions exist from
/// `session_create` until `session_destroy`.
///
/// OTP analog: the `erts_trace_session_list` linked list rooted at
/// `erts_trace_session_0`.
/// The second field is the next selected per-tracee registration ordinal.
/// The third supplies non-repeating publication revisions for canonical rows.
#[derive(Debug, Default)]
pub struct SessionMap(pub HashMap<u64, TraceRegistry>, u64, u64);

/// Selected tracee admission rejected before any trace flag publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTraceePublicationRejection {
    /// A custom session was destroyed or its last strong handle retired.
    MissingSession,
    /// Registry storage could not be reserved.
    Allocation,
    /// Registration or publication identity space cannot advance without wrap.
    IdentityExhausted,
}

/// One already admitted selected tracee mutation.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedTraceePublication {
    /// Install exact effective flags and tracer association.
    Set {
        flags: u32,
        association: SelectedTraceeAssociation,
    },
    /// Remove the session's tracee membership.
    Remove,
}

/// Rejection while deriving one selected tracee's next session membership.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedTraceePrepareRejection<ProbeFailure> {
    MissingSession,
    MissingTracer,
    AlreadyTraced,
    Probe(ProbeFailure),
}

/// Source-free result of applying OTP's `start_trace` flag rule to one
/// session, before any process or registry state is mutated.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTraceePreparedChange {
    pub publication: SelectedTraceePublication,
    pub effective_session_flags: u32,
    pub aggregate_process_flags: u32,
    /// Whether a match action changes flags or the exact tracer association.
    pub changed: bool,
}

/// A refused publication returns its complete source for retirement after the
/// caller releases the trace registry lock.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTraceePublicationFailure {
    pub rejection: SelectedTraceePublicationRejection,
    pub publication: SelectedTraceePublication,
}

/// Pins the exact custom session admitted under the trace write guard.
/// Keep this value alive until after releasing that guard: its last drop may
/// retire detached tracer state and run resource finalizers.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTraceeReservation {
    session_id: u64,
    session_handle: Option<Arc<SelectedTraceSessionHandle>>,
}

/// Exact target row retained through a guard-free association probe.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTraceeSnapshot {
    reservation: SelectedTraceeReservation,
    previous: Option<(u32, SelectedTraceeAssociation, SelectedTraceeRegistration)>,
}

impl SelectedTraceeSnapshot {
    /// Borrow the frozen effective flags and association.
    pub fn previous(&self) -> Option<(u32, &SelectedTraceeAssociation)> {
        self.previous
            .as_ref()
            .map(|(flags, association, _)| (*flags, association))
    }
}

/// Session state prepended to one ordered link signal by its sender.
/// The strong handles keep the exact admitted sessions alive until consumption.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedLinkTraceInheritance {
    changes: Vec<SelectedLinkTraceChange>,
}

#[derive(Clone, Debug)]
struct SelectedLinkTraceChange {
    session_id: u64,
    flags_on: u32,
    flags_off: u32,
    association: SelectedTraceeAssociation,
    registration_order: u64,
    session_handle: Option<Arc<SelectedTraceSessionHandle>>,
}

impl SelectedLinkTraceInheritance {
    /// Clone admitted session metadata only after its exact storage exists.
    ///
    /// # Errors
    ///
    /// Returns allocation refusal before cloning the retained changes.
    pub fn try_clone(&self) -> Result<Self, SelectedTraceePublicationRejection> {
        let mut changes = Vec::new();
        changes
            .try_reserve_exact(self.changes.len())
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        changes.extend(self.changes.iter().cloned());
        Ok(Self { changes })
    }
}

/// Allocation-complete target inheritance retained under the registry guard.
#[derive(Debug)]
#[doc(hidden)]
pub struct PreparedSelectedLinkTraceTarget {
    changes: Vec<(SelectedTraceeReservation, SelectedTraceePublication)>,
    routes: Vec<SelectedProcTraceRoute>,
    retired: Vec<Option<(u32, SelectedTraceeAssociation)>>,
    aggregate_flags: u32,
}

impl PreparedSelectedLinkTraceTarget {
    /// Whether target rows were admitted for publication.
    ///
    /// The scheduler uses this receipt to distinguish a live target update
    /// from an untraced link before consuming the prepared changes.
    #[doc(hidden)]
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    /// Withdraw the prepared immutable route cohort before lexical publication.
    /// The caller retains these original sources until its registry and
    /// lifecycle publication loans end, including terminal refusal.
    #[doc(hidden)]
    pub fn take_retirement_routes(&mut self) -> Vec<SelectedProcTraceRoute> {
        core::mem::take(&mut self.routes)
    }

    /// Derived process event gate for the admitted destination rows.
    #[doc(hidden)]
    #[must_use]
    pub fn aggregate_flags(&self) -> u32 {
        self.aggregate_flags
    }

    #[must_use]
    pub fn routes(&self) -> &[SelectedProcTraceRoute] {
        &self.routes
    }
}

impl SelectedTraceeReservation {
    pub fn session_id(&self) -> u64 {
        self.session_id
    }
}

fn selected_tracee_reservation_matches(
    row: &TraceRegistry,
    reservation: &SelectedTraceeReservation,
) -> bool {
    match (&row.selected_session_handle, &reservation.session_handle) {
        (None, None) => reservation.session_id == SESSION_DEFAULT,
        (Some(weak), Some(handle)) => {
            reservation.session_id != SESSION_DEFAULT
                && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(handle))
        }
        _ => false,
    }
}

impl SessionMap {
    /// Freeze OTP's set-on-link session changes before admitting the link.
    /// Retain the write guard through link publication and source clearing.
    ///
    /// # Errors
    ///
    /// Returns allocation refusal or a missing custom session handle before
    /// clearing any source flags.
    pub fn prepare_selected_link_trace_source(
        &self,
        source: &ErlPid,
    ) -> Result<SelectedLinkTraceInheritance, SelectedTraceePublicationRejection> {
        use crate::flags::{TRACE_SOL, TRACE_SOL1, TRACEE_FLAGS};
        let mut changes = Vec::new();
        changes
            .try_reserve_exact(self.0.len())
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        for (&session_id, row) in &self.0 {
            let Some((flags, association, registration_order)) = row.selected_tracees.get(source)
            else {
                continue;
            };
            if flags & (TRACE_SOL | TRACE_SOL1) == 0 {
                continue;
            }
            let session_handle = if session_id == SESSION_DEFAULT {
                None
            } else {
                let Some(handle) = row.selected_session_handle.as_ref().and_then(Weak::upgrade)
                else {
                    continue;
                };
                Some(handle)
            };
            changes.push(SelectedLinkTraceChange {
                session_id,
                flags_on: flags & TRACEE_FLAGS,
                flags_off: if flags & TRACE_SOL1 != 0 {
                    TRACE_SOL | TRACE_SOL1
                } else {
                    0
                },
                association: association.clone(),
                registration_order: registration_order.registration_order,
                session_handle,
            });
        }
        // OTP prepends each trace-change signal while visiting source newest
        // first. The target therefore applies oldest first and prepends newer
        // memberships ahead of it.
        self.2
            .checked_add(
                u64::try_from(
                    changes
                        .iter()
                        .filter(|change| change.flags_off != 0)
                        .count(),
                )
                .map_err(|_| SelectedTraceePublicationRejection::Allocation)?,
            )
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        changes.sort_unstable_by_key(|change| change.registration_order);
        Ok(SelectedLinkTraceInheritance { changes })
    }

    /// Freeze local spawn inheritance and future-process defaults.
    ///
    /// Parent SOS or linked SOL memberships replace the corresponding child's
    /// default session row. One-shot flags clear in both the admitted child
    /// snapshot and the parent only after successful child publication.
    ///
    /// # Errors
    /// Returns allocation refusal before mutating either process membership.
    pub fn prepare_selected_spawn_trace_source(
        &self,
        source: &ErlPid,
        linked: bool,
    ) -> Result<SelectedLinkTraceInheritance, SelectedTraceePublicationRejection> {
        use crate::flags::{TRACE_SOL, TRACE_SOL1, TRACE_SOS, TRACE_SOS1, TRACEE_FLAGS};
        let mut changes = Vec::new();
        changes
            .try_reserve_exact(self.0.len())
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        for (&session_id, row) in &self.0 {
            let inherited = row.selected_tracees.get(source).filter(|(flags, _, _)| {
                flags & (TRACE_SOS | TRACE_SOS1) != 0
                    || linked && flags & (TRACE_SOL | TRACE_SOL1) != 0
            });
            let (flags_on, flags_off, association, registration_order) =
                if let Some((flags, association, order)) = inherited {
                    let clear_spawn = if flags & TRACE_SOS1 != 0 {
                        TRACE_SOS | TRACE_SOS1
                    } else {
                        0
                    };
                    let clear_link = if linked && flags & TRACE_SOL1 != 0 {
                        TRACE_SOL | TRACE_SOL1
                    } else {
                        0
                    };
                    (
                        *flags & TRACEE_FLAGS,
                        clear_spawn | clear_link,
                        association,
                        order.registration_order,
                    )
                } else if let Some((flags, association)) = row.selected_new_process_trace.as_ref() {
                    (*flags & TRACEE_FLAGS, 0, association, session_id)
                } else {
                    continue;
                };
            let session_handle = if session_id == SESSION_DEFAULT {
                None
            } else {
                let Some(handle) = row.selected_session_handle.as_ref().and_then(Weak::upgrade)
                else {
                    continue;
                };
                Some(handle)
            };
            changes.push(SelectedLinkTraceChange {
                session_id,
                flags_on,
                flags_off,
                association: association.clone(),
                registration_order,
                session_handle,
            });
        }
        self.2
            .checked_add(
                u64::try_from(
                    changes
                        .iter()
                        .filter(|change| change.flags_off != 0)
                        .count(),
                )
                .map_err(|_| SelectedTraceePublicationRejection::Allocation)?,
            )
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        changes.sort_unstable_by_key(|change| change.registration_order);
        Ok(SelectedLinkTraceInheritance { changes })
    }

    /// Qualify sender one-shot clearing under the current registry guard before
    /// accepting its signal. Explicitly destroyed sessions contribute no flags;
    /// a surviving session must retain the original source membership/order.
    /// The same guard must protect commit; use its returned aggregate flags
    /// for caller publication after clearing.
    ///
    /// # Errors
    /// Returns changed source membership or nonwrapping revision exhaustion
    /// before any enqueue, source mutation or caller result publication.
    pub fn prepare_selected_link_trace_source_clear(
        &self,
        source: &ErlPid,
        inheritance: &SelectedLinkTraceInheritance,
    ) -> Result<(), SelectedTraceePublicationRejection> {
        let mut count = 0u64;
        for change in &inheritance.changes {
            let Some(row) = self.0.get(&change.session_id) else {
                continue;
            };
            let Some((_, _, registration)) = row.selected_tracees.get(source) else {
                return Err(SelectedTraceePublicationRejection::MissingSession);
            };
            if registration.registration_order != change.registration_order {
                return Err(SelectedTraceePublicationRejection::MissingSession);
            }
            if change.flags_off != 0 {
                count = count
                    .checked_add(1)
                    .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
            }
        }
        self.2
            .checked_add(count)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        Ok(())
    }

    /// Clear one-shot source flags only after the ordered link is admitted,
    /// returning the actual aggregate flags for caller publication.
    /// The current guard must first qualify the source and revision space,
    /// or be the same guard that prepared the original inheritance. A destroyed
    /// session is skipped; its accepted target signal retains its original state.
    ///
    /// # Panics
    ///
    /// Panics if the retained guard no longer protects an admitted session or
    /// its exact source membership.
    pub fn commit_selected_link_trace_source(
        &mut self,
        source: &ErlPid,
        inheritance: &SelectedLinkTraceInheritance,
    ) -> u32 {
        for change in &inheritance.changes {
            if change.flags_off != 0 {
                let Some(row) = self.0.get_mut(&change.session_id) else {
                    // Explicit destruction removes registry membership without
                    // invalidating an already accepted immutable signal source.
                    continue;
                };
                let (flags, _, registration) = row
                    .selected_tracees
                    .get_mut(source)
                    .expect("the source trace guard retains its exact membership");
                *flags &= !change.flags_off;
                registration.publication_revision = self.2;
                self.2 = self
                    .2
                    .checked_add(1)
                    .expect("source revisions were admitted");
            }
        }
        self.0.values().fold(0, |flags, row| {
            flags
                | row
                    .selected_tracees
                    .get(source)
                    .map_or(0, |(flags, _, _)| *flags)
        })
    }

    /// Reserve target inheritance and snapshot the resulting process-event routes.
    /// Keep the write guard through target signal removal and publication.
    ///
    /// # Errors
    ///
    /// Returns allocation or missing-session refusal before target publication.
    ///
    /// # Panics
    ///
    /// Panics if the admitted registration space cannot represent its offset.
    pub fn prepare_selected_link_trace_target(
        &mut self,
        target: &ErlPid,
        inheritance: &SelectedLinkTraceInheritance,
    ) -> Result<PreparedSelectedLinkTraceTarget, SelectedTraceePublicationRejection> {
        self.prepare_selected_trace_target(target, inheritance, false)
    }

    /// Reserve the exact local spawn rows and their child process-event routes.
    ///
    /// # Errors
    /// Returns allocation refusal before child or registry publication.
    pub fn prepare_selected_spawn_trace_target(
        &mut self,
        target: &ErlPid,
        inheritance: &SelectedLinkTraceInheritance,
    ) -> Result<PreparedSelectedLinkTraceTarget, SelectedTraceePublicationRejection> {
        self.prepare_selected_trace_target(target, inheritance, true)
    }

    fn prepare_selected_trace_target(
        &mut self,
        target: &ErlPid,
        inheritance: &SelectedLinkTraceInheritance,
        replace_target: bool,
    ) -> Result<PreparedSelectedLinkTraceTarget, SelectedTraceePublicationRejection> {
        use crate::flags::TRACE_PROCS;
        let mut changes = Vec::new();
        let mut retired = Vec::new();
        let mut routes = Vec::new();
        changes
            .try_reserve_exact(inheritance.changes.len())
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        retired
            .try_reserve_exact(inheritance.changes.len())
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        routes
            .try_reserve_exact(self.0.len())
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        let revisions = inheritance
            .changes
            .len()
            .checked_add(
                inheritance
                    .changes
                    .iter()
                    .filter(|change| change.flags_off != 0)
                    .count(),
            )
            .and_then(|count| u64::try_from(count).ok())
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        self.2
            .checked_add(revisions)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        let mut next_order = self.1;
        for change in &inheritance.changes {
            let Some(row) = self.0.get(&change.session_id) else {
                continue;
            };
            let exact_session = match (&row.selected_session_handle, &change.session_handle) {
                (None, None) => change.session_id == SESSION_DEFAULT,
                (Some(weak), Some(handle)) => std::ptr::eq(weak.as_ptr(), Arc::as_ptr(handle)),
                _ => false,
            };
            if !exact_session {
                continue;
            }
            let previous = row.selected_tracees.get(target);
            let flags = if replace_target {
                change.flags_on & !change.flags_off
            } else {
                (previous.map_or(0, |(flags, _, _)| *flags) | change.flags_on) & !change.flags_off
            };
            let association = if replace_target || change.association.has_destination() {
                change.association.clone()
            } else {
                previous.map_or_else(
                    || change.association.clone(),
                    |(_, association, _)| association.clone(),
                )
            };
            if previous.is_none() {
                next_order = next_order
                    .checked_add(1)
                    .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
            }
            // OTP strips the one-shot bits from the inherited flags; a child
            // left with none is simply untraced.
            if flags == 0 {
                let reservation = self.reserve_selected_tracee(change.session_id, 0)?;
                changes.push((reservation, SelectedTraceePublication::Remove));
                continue;
            }
            let reservation =
                self.reserve_selected_tracee(change.session_id, usize::from(previous.is_none()))?;
            changes.push((
                reservation,
                SelectedTraceePublication::Set { flags, association },
            ));
        }
        let next_order = self.1;
        let mut aggregate_flags = 0;
        for (&session_id, row) in &self.0 {
            let update = changes
                .iter()
                .find(|(reservation, _)| reservation.session_id == session_id);
            let (flags, association, order) = match update {
                Some((_, SelectedTraceePublication::Set { flags, association })) => {
                    let order = match row.selected_tracees.get(target) {
                        Some((_, _, order)) => order.registration_order,
                        None => {
                            // Publication follows source linked-list order.
                            let offset = changes
                                .iter()
                                .take_while(|(r, _)| r.session_id != session_id)
                                .filter(|(r, publication)| {
                                    matches!(publication, SelectedTraceePublication::Set { .. })
                                        && !self.0[&r.session_id]
                                            .selected_tracees
                                            .contains_key(target)
                                })
                                .count();
                            next_order + u64::try_from(offset).expect("reserved registration space")
                        }
                    };
                    (*flags, association, order)
                }
                Some((_, SelectedTraceePublication::Remove)) => continue,
                None => match row.selected_tracees.get(target) {
                    Some((flags, association, order)) => {
                        (*flags, association, order.registration_order)
                    }
                    None => continue,
                },
            };
            aggregate_flags |= flags;
            if flags & TRACE_PROCS == 0 {
                continue;
            }
            let Some(destination) = association.destination() else {
                continue;
            };
            if matches!(&destination, SelectedTraceDestination::Process(tracer) if tracer == target)
            {
                continue;
            }
            routes.push(SelectedProcTraceRoute {
                session_id,
                destination,
                flags,
                registration_order: order,
            });
        }
        routes.sort_unstable_by_key(|route| std::cmp::Reverse(route.registration_order));
        Ok(PreparedSelectedLinkTraceTarget {
            changes,
            routes,
            retired,
            aggregate_flags,
        })
    }

    /// Apply the admitted target rows after consuming the ordered link front.
    /// Return displaced associations for retirement after releasing the guard.
    ///
    /// # Panics
    ///
    /// Panics if the retained guard loses an admitted session or target seat.
    pub fn commit_selected_link_trace_target(
        &mut self,
        target: ErlPid,
        mut prepared: PreparedSelectedLinkTraceTarget,
    ) -> (u32, Vec<Option<(u32, SelectedTraceeAssociation)>>) {
        for (reservation, publication) in prepared.changes {
            let retired = self
                .publish_selected_tracee(&reservation, target.clone(), publication)
                .expect("the target trace guard retains every admitted session and seat");
            prepared.retired.push(retired);
        }
        (prepared.aggregate_flags, prepared.retired)
    }

    /// Prepare one exact selected process trace mutation under the trace
    /// registry guard. The caller has already reserved the row and retains
    /// the guard through destination installation and publication.
    ///
    /// OTP `start_trace` refuses a new tracer only when this session already
    /// has tracee flags, its tracer differs, and that old tracer is still
    /// enabled. Exact module-state comparison and tracer liveness are supplied
    /// by the scheduler's source-free semantic and process/port authorities.
    /// The result includes the hypothetical OR across all selected sessions;
    /// the PCB stores only this derived event gate.
    ///
    /// # Errors
    ///
    /// Returns missing-session or conflicting live-tracer rejection, or the
    /// supplied semantic comparison or liveness probe's failure.
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact target, mutation, and two source-free semantic probes remain explicit"
    )]
    pub fn prepare_selected_tracee_change<ProbeFailure>(
        &self,
        session_id: u64,
        target: &ErlPid,
        enable: bool,
        mask: u32,
        proposed: Option<&SelectedTraceeAssociation>,
        tracer_matches: impl FnMut(
            &SelectedTraceeAssociation,
            &SelectedTraceeAssociation,
        ) -> Result<bool, ProbeFailure>,
        old_tracer_enabled: impl FnMut(
            &SelectedTraceeAssociation,
            &ErlPid,
        ) -> Result<bool, ProbeFailure>,
    ) -> Result<SelectedTraceePreparedChange, SelectedTraceePrepareRejection<ProbeFailure>> {
        self.prepare_selected_tracee_mutation(
            session_id,
            target,
            enable,
            mask,
            None,
            proposed,
            tracer_matches,
            old_tracer_enabled,
        )
    }

    /// Prepare OTP's match-action disable-then-enable mutation. A missing
    /// tracer clears tracee flags; an existing live tracer may be replaced.
    /// This shares the ordinary preparation and publication transaction.
    ///
    /// # Errors
    ///
    /// Returns missing-session rejection or a supplied semantic comparison or
    /// liveness probe's failure before publication.
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact target, ordered flag delta, and semantic probes remain explicit"
    )]
    pub fn prepare_selected_tracee_delta<ProbeFailure>(
        &self,
        session_id: u64,
        target: &ErlPid,
        disable: u32,
        enable: u32,
        validate_tracer: bool,
        proposed: Option<&SelectedTraceeAssociation>,
        tracer_matches: impl FnMut(
            &SelectedTraceeAssociation,
            &SelectedTraceeAssociation,
        ) -> Result<bool, ProbeFailure>,
        tracer_enabled: impl FnMut(&SelectedTraceeAssociation, &ErlPid) -> Result<bool, ProbeFailure>,
    ) -> Result<SelectedTraceePreparedChange, SelectedTraceePrepareRejection<ProbeFailure>> {
        self.prepare_selected_tracee_mutation(
            session_id,
            target,
            true,
            0,
            Some((disable, enable, validate_tracer)),
            proposed,
            tracer_matches,
            tracer_enabled,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the shared transaction retains both ordinary and match-action mutation contracts"
    )]
    fn prepare_selected_tracee_mutation<ProbeFailure>(
        &self,
        session_id: u64,
        target: &ErlPid,
        enable: bool,
        mask: u32,
        delta: Option<(u32, u32, bool)>,
        proposed: Option<&SelectedTraceeAssociation>,
        mut tracer_matches: impl FnMut(
            &SelectedTraceeAssociation,
            &SelectedTraceeAssociation,
        ) -> Result<bool, ProbeFailure>,
        mut old_tracer_enabled: impl FnMut(
            &SelectedTraceeAssociation,
            &ErlPid,
        ) -> Result<bool, ProbeFailure>,
    ) -> Result<SelectedTraceePreparedChange, SelectedTraceePrepareRejection<ProbeFailure>> {
        let row = self
            .0
            .get(&session_id)
            .ok_or(SelectedTraceePrepareRejection::MissingSession)?;
        let previous = row.selected_tracees.get(target);
        if delta.is_none() && enable {
            let proposed = proposed.ok_or(SelectedTraceePrepareRejection::MissingTracer)?;
            if let Some((previous_flags, old_tracer, _)) = previous
                && previous_flags & crate::flags::TRACEE_FLAGS != 0
                && !tracer_matches(old_tracer, proposed)
                    .map_err(SelectedTraceePrepareRejection::Probe)?
                && old_tracer_enabled(old_tracer, target)
                    .map_err(SelectedTraceePrepareRejection::Probe)?
            {
                return Err(SelectedTraceePrepareRejection::AlreadyTraced);
            }
        }
        let previous_flags = previous.map_or(0, |(flags, _, _)| *flags);
        if delta.is_some_and(|(_, _, validate)| validate)
            && let Some(proposed) = proposed
            && !old_tracer_enabled(proposed, target)
                .map_err(SelectedTraceePrepareRejection::Probe)?
        {
            return Err(SelectedTraceePrepareRejection::MissingTracer);
        }
        let effective_session_flags = match delta {
            Some(_) if proposed.is_none() => previous_flags & !crate::flags::TRACEE_FLAGS,
            Some((disable, enable, _)) => (previous_flags & !disable) | enable,
            None if enable => previous_flags | mask,
            None => previous_flags & !mask,
        };
        let changed = if !delta.is_some_and(|(_, _, return_changed)| return_changed) {
            // Single-flag actions always return true and need no comparison.
            false
        } else if effective_session_flags == 0 {
            previous.is_some()
        } else if previous_flags != effective_session_flags {
            true
        } else if let (Some((_, old, _)), Some(proposed)) = (previous, proposed) {
            !tracer_matches(old, proposed).map_err(SelectedTraceePrepareRejection::Probe)?
        } else {
            false
        };
        let publication = if effective_session_flags == 0 {
            SelectedTraceePublication::Remove
        } else {
            let association = if enable && proposed.is_some() {
                proposed.ok_or(SelectedTraceePrepareRejection::MissingTracer)?
            } else {
                &previous
                    .ok_or(SelectedTraceePrepareRejection::MissingTracer)?
                    .1
            };
            SelectedTraceePublication::Set {
                flags: effective_session_flags,
                association: (*association).clone(),
            }
        };
        let aggregate_process_flags = self.0.iter().fold(0, |flags, (&id, row)| {
            flags
                | if id == session_id {
                    effective_session_flags
                } else {
                    row.selected_tracees
                        .get(target)
                        .map_or(0, |(session_flags, _, _)| *session_flags)
                }
        });
        Ok(SelectedTraceePreparedChange {
            publication,
            changed,
            effective_session_flags,
            aggregate_process_flags,
        })
    }

    /// Reserve the complete selected tracee transaction before any process
    /// flags or return terminal are published. The caller holds the trace
    /// write guard across this preparation and the later publication.
    ///
    /// # Errors
    ///
    /// Returns allocation or registration-space refusal, or missing-session
    /// rejection before reserving a complete publication.
    pub fn reserve_selected_tracee(
        &mut self,
        session_id: u64,
        additional: usize,
    ) -> Result<SelectedTraceeReservation, SelectedTraceePublicationRejection> {
        self.2
            .checked_add(1)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        let additional = u64::try_from(additional)
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        self.1
            .checked_add(additional)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        if session_id == SESSION_DEFAULT && !self.0.contains_key(&session_id) {
            self.0
                .try_reserve(1)
                .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
            self.0.insert(session_id, TraceRegistry::default());
        }
        let row = self
            .0
            .get_mut(&session_id)
            .ok_or(SelectedTraceePublicationRejection::MissingSession)?;
        row.selected_tracees
            .try_reserve(additional as usize)
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        let session_handle = if session_id == SESSION_DEFAULT {
            None
        } else {
            Some(
                row.selected_session_handle
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .ok_or(SelectedTraceePublicationRejection::MissingSession)?,
            )
        };
        Ok(SelectedTraceeReservation {
            session_id,
            session_handle,
        })
    }

    /// Pin the exact admitted session and current target row before leaving its guard.
    pub fn snapshot_selected_tracee(
        &self,
        reservation: SelectedTraceeReservation,
        tracee: &ErlPid,
    ) -> SelectedTraceeSnapshot {
        let previous = self
            .0
            .get(&reservation.session_id)
            .and_then(|row| row.selected_tracees.get(tracee))
            .cloned();
        SelectedTraceeSnapshot {
            reservation,
            previous,
        }
    }

    /// Revalidate the exact session and row without reading detached State.
    pub fn selected_tracee_snapshot_matches(
        &self,
        snapshot: &SelectedTraceeSnapshot,
        tracee: &ErlPid,
    ) -> bool {
        let Some(row) = self.0.get(&snapshot.reservation.session_id) else {
            return false;
        };
        selected_tracee_reservation_matches(row, &snapshot.reservation)
            && row
                .selected_tracees
                .get(tracee)
                .map(|(_, _, registration)| *registration)
                == snapshot
                    .previous
                    .as_ref()
                    .map(|(_, _, registration)| *registration)
    }

    /// Publish one selected tracee after its count terminal and process flags
    /// are accepted. `reserve_selected_tracee` must have admitted capacity
    /// under the same write guard before this call. The displaced association
    /// is returned for retirement after releasing that guard: detached module
    /// state may contain resource finalizers that reenter trace teardown.
    ///
    /// # Errors
    ///
    /// Returns the unchanged publication if its exact reserved session is gone.
    ///
    /// # Panics
    ///
    /// Panics if a set publication has no flags, lacks reserved capacity, or
    /// exhausts registration space that preparation already admitted.
    pub fn publish_selected_tracee(
        &mut self,
        reservation: &SelectedTraceeReservation,
        tracee: ErlPid,
        publication: SelectedTraceePublication,
    ) -> Result<Option<(u32, SelectedTraceeAssociation)>, SelectedTraceePublicationFailure> {
        let Some(row) = self.0.get_mut(&reservation.session_id) else {
            return Err(SelectedTraceePublicationFailure {
                rejection: SelectedTraceePublicationRejection::MissingSession,
                publication,
            });
        };
        if !selected_tracee_reservation_matches(row, reservation) {
            return Err(SelectedTraceePublicationFailure {
                rejection: SelectedTraceePublicationRejection::MissingSession,
                publication,
            });
        }
        let publication_revision = self.2;
        self.2 = self
            .2
            .checked_add(1)
            .expect("publication revision was admitted");
        Ok(match publication {
            SelectedTraceePublication::Set { flags, association } => {
                assert_ne!(flags, 0, "a zero-flag tracee is removed, not installed");
                assert!(
                    row.selected_tracees.contains_key(&tracee)
                        || row.selected_tracees.len() < row.selected_tracees.capacity(),
                    "selected tracee publication requires reserved capacity"
                );
                let registration_order = match row.selected_tracees.get(&tracee) {
                    Some((_, _, order)) => order.registration_order,
                    None => {
                        let order = self.1;
                        self.1 = self
                            .1
                            .checked_add(1)
                            .expect("selected tracee registration was admitted before publication");
                        order
                    }
                };
                row.selected_tracees
                    .insert(
                        tracee,
                        (
                            flags,
                            association,
                            SelectedTraceeRegistration {
                                registration_order,
                                publication_revision,
                            },
                        ),
                    )
                    .map(|(flags, association, _)| (flags, association))
            }
            SelectedTraceePublication::Remove => row
                .selected_tracees
                .remove(&tracee)
                .map(|(flags, association, _)| (flags, association)),
        })
    }

    /// Snapshot process-event routes in the tracee's OTP linked-list order.
    /// New memberships are prepended; updates retain their position.
    ///
    /// The result owns its destinations and can be consumed after the registry
    /// guard is released. Capacity is admitted before cloning any route.
    #[doc(hidden)]
    pub fn selected_proc_routes(
        &self,
        tracee: &ErlPid,
    ) -> Result<Vec<SelectedProcTraceRoute>, SelectedProcTraceSnapshotRejection> {
        self.selected_process_routes_with_flag(tracee, crate::flags::TRACE_PROCS)
    }

    /// Freeze exact per-session scheduler destinations in registration order.
    #[doc(hidden)]
    pub fn selected_schedule_routes(
        &self,
        tracee: &ErlPid,
        operation: SelectedScheduleTraceOperation,
    ) -> Result<Vec<SelectedProcTraceRoute>, SelectedProcTraceSnapshotRejection> {
        self.selected_process_routes_with_flag(tracee, operation.flag())
    }

    /// Freeze exact GC-event destinations before collection begins.
    #[doc(hidden)]
    pub fn selected_gc_routes(
        &self,
        tracee: &ErlPid,
    ) -> Result<Vec<SelectedProcTraceRoute>, SelectedProcTraceSnapshotRejection> {
        self.selected_process_routes_with_flag(tracee, crate::flags::TRACE_GC)
    }

    fn selected_process_routes_with_flag(
        &self,
        tracee: &ErlPid,
        flag: u32,
    ) -> Result<Vec<SelectedProcTraceRoute>, SelectedProcTraceSnapshotRejection> {
        let mut routes = Vec::new();
        routes
            .try_reserve_exact(self.0.len())
            .map_err(|_| SelectedProcTraceSnapshotRejection::Allocation)?;
        for (&session_id, registry) in &self.0 {
            let Some((flags, association, registration_order)) =
                registry.selected_tracees.get(tracee)
            else {
                continue;
            };
            if flags & flag == 0 {
                continue;
            }
            let Some(destination) = association.destination() else {
                continue;
            };
            if matches!(&destination, SelectedTraceDestination::Process(tracer) if tracer == tracee)
            {
                continue;
            }
            routes.push(SelectedProcTraceRoute {
                session_id,
                destination,
                flags: *flags,
                registration_order: registration_order.registration_order,
            });
        }
        routes.sort_unstable_by_key(|route| std::cmp::Reverse(route.registration_order));
        Ok(routes)
    }

    /// Borrow future-process flags for a session while the caller retains the
    /// trace registry guard. The association remains session scoped; a spawn
    /// consumer must publish a new per-process association under that guard.
    #[must_use]
    pub fn selected_new_process_trace(
        &self,
        session_id: u64,
    ) -> Option<&(u32, SelectedTraceeAssociation)> {
        self.0.get(&session_id)?.selected_new_process_trace.as_ref()
    }

    /// Publish a prepared future-process change after its count terminal is
    /// installed. The displaced association is returned for retirement after
    /// releasing the trace guard, just like per-process publication.
    ///
    /// # Errors
    ///
    /// Returns the unchanged publication if its exact reserved session is gone.
    ///
    /// # Panics
    ///
    /// Panics if a set publication has no future-process flags.
    pub fn publish_selected_new_process_trace(
        &mut self,
        reservation: &SelectedTraceeReservation,
        publication: SelectedTraceePublication,
    ) -> Result<Option<(u32, SelectedTraceeAssociation)>, SelectedTraceePublicationFailure> {
        let Some(row) = self.0.get_mut(&reservation.session_id) else {
            return Err(SelectedTraceePublicationFailure {
                rejection: SelectedTraceePublicationRejection::MissingSession,
                publication,
            });
        };
        if !selected_tracee_reservation_matches(row, reservation) {
            return Err(SelectedTraceePublicationFailure {
                rejection: SelectedTraceePublicationRejection::MissingSession,
                publication,
            });
        }
        Ok(match publication {
            SelectedTraceePublication::Set { flags, association } => {
                assert_ne!(flags, 0, "a zero-flag future trace is removed");
                row.selected_new_process_trace.replace((flags, association))
            }
            SelectedTraceePublication::Remove => row.selected_new_process_trace.take(),
        })
    }
    /// Borrow the registry for `session_id`, inserting a default entry
    /// if absent (lazy init for the default session and for newly-created
    /// sessions whose first write arrives before any explicit initialisation).
    pub fn get_or_default_mut(&mut self, session_id: u64) -> &mut TraceRegistry {
        self.0.entry(session_id).or_default()
    }

    /// Borrow the registry for `session_id` immutably; returns `None` if
    /// the session has not been written to (i.e. has no state).
    ///
    /// For the default session (`SESSION_DEFAULT`), we lazily return a
    /// static default rather than `None` so legacy read paths always
    /// succeed without prior writes.
    pub fn get(&self, session_id: u64) -> Option<&TraceRegistry> {
        self.0.get(&session_id)
    }

    /// Remove and return the registry for `session_id` (called by
    /// `session_destroy`).
    ///
    /// The default session (0) cannot be destroyed; a destroy call on it
    /// is silently ignored, matching OTP's protection of `erts_trace_session_0`.
    /// Returning the removed state lets the per-VM owner retire any fast-path
    /// counters derived from that session without duplicating map access.
    pub fn destroy(&mut self, session_id: u64) -> Option<TraceRegistry> {
        if session_id != SESSION_DEFAULT {
            self.0.remove(&session_id)
        } else {
            None
        }
    }

    /// Resolve a live selected strong session without prolonging its lifetime
    /// through the registry itself.
    #[must_use]
    pub fn selected_session_handle(
        &self,
        session_id: u64,
    ) -> Option<Arc<SelectedTraceSessionHandle>> {
        if session_id == SESSION_DEFAULT {
            return None;
        }
        self.0
            .get(&session_id)?
            .selected_session_handle
            .as_ref()?
            .upgrade()
    }

    /// Identify a weak-handle candidate without acquiring or retiring an owner.
    /// The caller must upgrade and retain that exact handle to qualify liveness.
    #[must_use]
    pub fn selected_weak_session_candidate(&self, name: &Atom, weak_id: u64) -> Option<u64> {
        self.0.iter().find_map(|(&id, row)| {
            (id != SESSION_DEFAULT
                && row.selected_weak_id == Some(weak_id)
                && row.name.as_deref() == Some(name.as_str()))
            .then_some(id)
        })
    }

    /// The session-level tracer for `session_id`, set at `session_create`
    /// time. `None` when the session has no state yet or was created without
    /// a tracer (the legacy default-session path).
    pub fn session_tracer(&self, session_id: u64) -> Option<ErlPid> {
        self.0
            .get(&session_id)
            .and_then(|r| r.session_tracer.clone())
    }

    /// The session name for `id`, falling back to the atom `session` when a
    /// session was created without a name (the placeholder OTP uses for an
    /// unnamed session).
    fn session_name(&self, id: u64) -> String {
        self.0
            .get(&id)
            .and_then(|r| r.name.clone())
            .unwrap_or_else(|| "session".to_string())
    }

    /// The public weak ID for a live custom session. Selected sessions use
    /// their monotonic identity. Inverse-only sessions retain their existing
    /// list-rank representation until their raw producer is retired.
    fn custom_session_index(&self, id: u64) -> Option<u64> {
        if id == SESSION_DEFAULT {
            return None;
        }
        let row = self.0.get(&id)?;
        if let Some(handle) = &row.selected_session_handle {
            return Some(handle.upgrade()?.identity().weak_id());
        }
        let rank = self
            .0
            .keys()
            .filter(|&&k| k != SESSION_DEFAULT && k < id)
            .count();
        Some(rank as u64)
    }

    /// Enumerate the custom sessions matching `pred`, sorted by ascending
    /// session id, as `(Name, WeakId)` pairs (`WeakId` per
    /// [`Self::custom_session_index`]).
    ///
    /// The default session ([`SESSION_DEFAULT`]) is never included here; callers
    /// that need it (the `any`-target `session_info(all)` probe) append
    /// `{legacy, default}` themselves, matching OTP's
    /// `erts_internal:trace_info(any, any, session)` shape.
    fn custom_sessions_where<F>(&self, pred: F) -> Vec<(String, u64)>
    where
        F: Fn(u64, &TraceRegistry) -> bool,
    {
        let mut ids: Vec<u64> = self
            .0
            .iter()
            .filter(|(id, reg)| **id != SESSION_DEFAULT && pred(**id, reg))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| Some((self.session_name(id), self.custom_session_index(id)?)))
            .collect()
    }

    /// `(Name, Index)` for every custom session that has any trace state at
    /// all: the `session_info(all)` probe (excluding `{legacy, default}`,
    /// which the caller appends). A session created via `session_create` is
    /// included even before any `process/4` or `function/4` call, matching OTP
    /// (the session exists from create until destroy).
    pub fn all_custom_sessions(&self) -> Vec<(String, u64)> {
        self.custom_sessions_where(|_, _| true)
    }

    /// `(Name, Index)` for every custom session with an active call pattern on
    /// `mfa`: the `session_info(MFA)` probe. A session covers `mfa` when its
    /// pattern table holds a non-`Disable` entry for the exact key.
    pub fn custom_sessions_with_pattern(&self, mfa: &MfaKey) -> Vec<(String, u64)> {
        self.custom_sessions_where(|_, reg| {
            reg.is_call_traced(&mfa.module, &mfa.function, mfa.arity)
        })
    }

    /// Publish one selected call breakpoint into its exact session surface.
    #[doc(hidden)]
    pub fn publish_selected_call_pattern(
        &mut self,
        session_id: u64,
        key: MfaKey,
        local: bool,
        value: MatchSpecValue,
    ) {
        let registry = self.get_or_default_mut(session_id);
        let surface = if local {
            &mut registry.local_patterns
        } else {
            &mut registry.patterns
        };
        surface.insert(key, value);
    }

    /// Publish one selected send or receive pattern into its exact session.
    #[doc(hidden)]
    pub fn publish_selected_message_pattern(
        &mut self,
        session_id: u64,
        class: SelectedMessageTraceClass,
        on: bool,
        program: Option<SelectedTraceMatchProgramRef>,
    ) {
        let registry = self.get_or_default_mut(session_id);
        let slot = match class {
            SelectedMessageTraceClass::Send => &mut registry.send_tracing,
            SelectedMessageTraceClass::Receive => &mut registry.recv_tracing,
        };
        slot.on = on;
        slot.match_spec = program;
    }

    /// Snapshot every selected session route for one call site.
    ///
    /// The returned owners are independent of the registry lock. A foreign
    /// program implementation remains opaque and is rejected later by the
    /// interpreter's exact downcast.
    #[doc(hidden)]
    pub fn selected_call_routes(
        &self,
        tracee: &ErlPid,
        module: &str,
        function: &str,
        arity: u32,
    ) -> Vec<SelectedCallTraceRoute> {
        let mut key = None;

        let mut routes = Vec::new();
        for (session_id, registry) in &self.0 {
            // Meta breakpoints do not require process call flags. Ordinary
            // routes require the exact tracee row, while profiles are admitted
            // separately by the caller after this route snapshot.
            let tracee_row = registry.selected_tracees.get(tracee);
            if registry.meta_patterns.is_empty()
                && tracee_row.is_none_or(|(flags, _, _)| flags & crate::flags::TRACE_CALLS == 0)
            {
                continue;
            }
            let key = key.get_or_insert_with(|| MfaKey {
                module: module.to_string(),
                function: function.to_string(),
                arity,
            });
            let ordinary = || {
                let (flags, destination) = match tracee_row {
                    Some((flags, association, _)) if flags & crate::flags::TRACE_CALLS != 0 => {
                        let destination = association.destination()?;
                        (*flags, destination)
                    }
                    Some(_) => return None,
                    None => return None,
                };
                if matches!(&destination, SelectedTraceDestination::Process(tracer) if tracer == tracee)
                {
                    return None;
                }
                let (value, local) = selected_covering_call_pattern(registry, key)?;
                let pattern = match value {
                    MatchSpecValue::Enable => SelectedCallTracePattern::Enable,
                    MatchSpecValue::MatchSpec(program) => {
                        SelectedCallTracePattern::Program(program.clone())
                    }
                    MatchSpecValue::Disable => return None,
                };
                Some(SelectedCallTraceRoute {
                    purpose: SelectedCallTraceRoutePurpose::Ordinary,
                    meta_revision: None,
                    session_id: *session_id,
                    generation: 0,
                    destination,
                    flags,
                    pattern,
                    local,
                })
            };
            if let Some(route) = ordinary() {
                routes.push(route);
            }
            if let Some(meta) = registry.meta_patterns.get(&*key) {
                let destination = match &meta.tracer {
                    MetaTracer::Default | MetaTracer::Removed => None,
                    MetaTracer::Process(pid) => {
                        Some(SelectedTraceDestination::Process(pid.clone()))
                    }
                    MetaTracer::Port(port) => Some(SelectedTraceDestination::Port(port.clone())),
                    MetaTracer::Module { module, state } => {
                        Some(SelectedTraceDestination::Module {
                            module: module.clone(),
                            state: state.clone(),
                        })
                    }
                };
                let pattern = match &meta.match_spec {
                    MatchSpecValue::Enable => Some(SelectedCallTracePattern::Enable),
                    MatchSpecValue::Disable => None,
                    MatchSpecValue::MatchSpec(program) => {
                        Some(SelectedCallTracePattern::Program(program.clone()))
                    }
                };
                if let (Some(destination), Some(pattern)) = (destination, pattern) {
                    routes.push(SelectedCallTraceRoute {
                        purpose: SelectedCallTraceRoutePurpose::Meta,
                        meta_revision: Some(meta.revision),
                        session_id: *session_id,
                        generation: 0,
                        destination,
                        flags: crate::flags::TRACE_CALLS | crate::flags::TRACE_TS_NOW,
                        pattern,
                        local: true,
                    });
                }
            }
        }
        // OTP walks the implicit default session first, then the custom
        // session list whose head is the newest created session.
        routes.sort_unstable_by_key(|route| {
            (
                route.session_id != SESSION_DEFAULT,
                std::cmp::Reverse(route.session_id),
                route.purpose == SelectedCallTraceRoutePurpose::Meta,
            )
        });
        routes
    }

    /// Snapshot every selected session route for one message event.
    #[doc(hidden)]
    pub fn selected_message_routes(
        &self,
        tracee: &ErlPid,
        class: SelectedMessageTraceClass,
    ) -> Result<Vec<SelectedMessageTraceRoute>, std::collections::TryReserveError> {
        let flag = match class {
            SelectedMessageTraceClass::Send => crate::flags::TRACE_SEND,
            SelectedMessageTraceClass::Receive => crate::flags::TRACE_RECEIVE,
        };
        let mut routes = Vec::new();
        routes.try_reserve_exact(self.0.len())?;
        for (session_id, registry) in &self.0 {
            let (flags, association) = match registry.selected_tracees.get(tracee) {
                Some((flags, association, _)) if flags & flag != 0 => (*flags, association),
                Some(_) => continue,
                None => continue,
            };
            let event = match class {
                SelectedMessageTraceClass::Send => &registry.send_tracing,
                SelectedMessageTraceClass::Receive => &registry.recv_tracing,
            };
            if !event.on {
                continue;
            }
            let Some(destination) = association.destination() else {
                continue;
            };
            if matches!(&destination, SelectedTraceDestination::Process(tracer) if tracer == tracee)
            {
                continue;
            }
            routes.push(SelectedMessageTraceRoute {
                session_id: *session_id,
                generation: 0,
                destination,
                flags,
                program: event.match_spec.clone(),
            });
        }
        routes.sort_unstable_by_key(|route| {
            (
                route.session_id != SESSION_DEFAULT,
                std::cmp::Reverse(route.session_id),
            )
        });
        Ok(routes)
    }
}

fn selected_covering_call_pattern<'registry>(
    registry: &'registry TraceRegistry,
    key: &MfaKey,
) -> Option<(&'registry MatchSpecValue, bool)> {
    for (surface, local) in [
        (&registry.local_patterns, true),
        (&registry.patterns, false),
    ] {
        if surface.is_empty() {
            continue;
        }
        let value = surface
            .get(key)
            .or_else(|| {
                surface.get(&MfaKey {
                    module: key.module.clone(),
                    function: key.function.clone(),
                    arity: u32::MAX,
                })
            })
            .or_else(|| {
                surface.get(&MfaKey {
                    module: key.module.clone(),
                    function: "$all$".to_string(),
                    arity: u32::MAX,
                })
            })
            .or_else(|| {
                surface.get(&MfaKey {
                    module: "$all$".to_string(),
                    function: "$all$".to_string(),
                    arity: u32::MAX,
                })
            });
        if let Some(value) = value {
            // A disable shadows broader wildcards on this surface only.
            // Global publication clears the local breakpoint surface, and
            // that tombstone must not suppress its global export route.
            if matches!(value, MatchSpecValue::Disable) {
                continue;
            }
            return Some((value, local));
        }
    }
    None
}

/// Canonical Port identity qualified against the caller's VM domain.
/// This is an identity receipt, not Live membership or permission to mutate it.
#[derive(Clone)]
#[doc(hidden)]
pub struct SelectedPortTraceIdentity {
    port: dreamvm_term::Port,
    domain: dreamvm_term::VmIdentityDomain,
}
impl std::fmt::Debug for SelectedPortTraceIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedPortTraceIdentity")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}
impl SelectedPortTraceIdentity {
    /// Qualify the original Port without recreating its wire identity.
    #[must_use]
    pub fn qualify(
        port: &dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Option<Self> {
        port.local_parts(domain)?;
        Some(Self {
            port: port.clone(),
            domain: domain.clone(),
        })
    }
    /// Match the original consumer VM domain. Qualification happened before
    /// admission, so sealing that same domain cannot revoke close retirement.
    #[must_use]
    pub fn belongs_to_vm(&self, domain: &dreamvm_term::VmIdentityDomain) -> bool {
        self.domain.same_vm(domain)
    }
    /// Borrow the original qualified Port.
    #[must_use]
    pub fn port(&self) -> &dreamvm_term::Port {
        &self.port
    }
}

/// One immutable Port-source event route in tracee registration order.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct SelectedPortTraceRoute {
    /// Exact session whose Port association admitted this event.
    pub session_id: u64,
    /// Original detached process, Port or module tracer destination.
    pub destination: SelectedTraceDestination,
    /// Session-local flags, including timestamp modifiers.
    pub flags: u32,
    /// Existing message match program, absent for unconditional events.
    pub program: Option<SelectedTraceMatchProgramRef>,
    registration_order: u64,
}

/// Port event class selects the original session mask and message program.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum SelectedPortTraceClass {
    /// Port lifecycle, name and link events.
    Ports,
    /// Actual Port callback scheduler transitions.
    Schedule,
    /// Messages emitted by the original Port callback.
    Send,
    /// Commands accepted by the original Port callback.
    Receive,
}

/// Frozen routes and the exact upgraded session handles retained by that
/// snapshot. Even a suppressed destination keeps its original pin offguard.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedPortTraceRouteSnapshot {
    routes: Vec<SelectedPortTraceRoute>,
    pins: Vec<Arc<SelectedTraceSessionHandle>>,
}
impl SelectedPortTraceRouteSnapshot {
    /// Retire each original route and pin independently after all loans.
    ///
    /// # Errors
    /// Returns the first destructor panic after attempting every source.
    pub fn retire(self) -> std::thread::Result<()> {
        let (routes, pins) = self.into_parts();
        let mut first = None;
        let mut keep = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    core::mem::forget(replacement);
                }
            }
        };
        for route in routes {
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(route.destination),
            )));
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(route.program),
            )));
        }
        for pin in pins {
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(pin),
            )));
        }
        first.map_or(Ok(()), Err)
    }

    /// Borrow the same preadmitted route cohort.
    #[must_use]
    pub fn routes(&self) -> &[SelectedPortTraceRoute] {
        &self.routes
    }
    /// Withdraw routes and session pins for independent postloan retirement.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        Vec<SelectedPortTraceRoute>,
        Vec<Arc<SelectedTraceSessionHandle>>,
    ) {
        (self.routes, self.pins)
    }
}

/// Original prepared Port birth. Keep the same trace write guard from
/// preparation through commit; retire this source after all publication loans.
#[derive(Debug)]
#[doc(hidden)]
pub struct PreparedSelectedPortTraceBirth {
    identity: SelectedPortTraceIdentity,
    changes: Vec<(SelectedTraceeReservation, Option<SelectedTraceePublication>)>,
    routes: Vec<SelectedPortTraceRoute>,
    retired: Vec<Option<(u32, SelectedTraceeAssociation)>>,
}
/// Original birth sources withdrawn together for independent retirement.
#[doc(hidden)]
pub type SelectedPortTraceBirthParts = (
    Vec<(SelectedTraceeReservation, Option<SelectedTraceePublication>)>,
    Vec<SelectedPortTraceRoute>,
    Vec<Option<(u32, SelectedTraceeAssociation)>>,
);
impl PreparedSelectedPortTraceBirth {
    /// Whether this original birth has no session publication or event source.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.routes.is_empty() && self.retired.is_empty()
    }
    /// Retire every original owner independently after all publication loans.
    ///
    /// # Errors
    /// Returns the first destructor panic after attempting every owner.
    pub fn retire(self) -> std::thread::Result<()> {
        let (changes, routes, retired) = self.into_parts();
        let mut first = None;
        let mut keep = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    core::mem::forget(replacement);
                }
            }
        };
        for (reservation, publication) in changes {
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(publication),
            )));
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(reservation),
            )));
        }
        for route in routes {
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(route.destination),
            )));
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(route.program),
            )));
        }
        for source in retired {
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(source),
            )));
        }
        first.map_or(Ok(()), Err)
    }
    /// Borrow preadmitted open-event routes before result publication.
    #[must_use]
    pub fn routes(&self) -> &[SelectedPortTraceRoute] {
        &self.routes
    }
    /// Prepare start scheduling routes from the same retained birth changes.
    /// No live row or mutable future-Port default is reread by this projection.
    /// # Errors
    /// Returns allocation refusal before retaining any destination source.
    #[doc(hidden)]
    pub fn scheduling_routes(
        &self,
    ) -> Result<Vec<SelectedPortTraceRoute>, SelectedTraceePublicationRejection> {
        let count = self
            .changes
            .iter()
            .filter(|(_, publication)| {
                matches!(
                    publication, Some(SelectedTraceePublication::Set { flags, .. })
                        if flags & crate::flags::TRACE_SCHED_PORTS != 0
                )
            })
            .count();
        let mut routes = Vec::new();
        routes
            .try_reserve_exact(count)
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        for (order, (reservation, publication)) in self.changes.iter().enumerate() {
            let Some(SelectedTraceePublication::Set { flags, association }) = publication else {
                continue;
            };
            if flags & crate::flags::TRACE_SCHED_PORTS == 0 {
                continue;
            }
            if let Some(destination) = association.destination() {
                routes.push(SelectedPortTraceRoute {
                    session_id: reservation.session_id,
                    destination,
                    flags: *flags,
                    program: None,
                    registration_order: order as u64,
                });
            }
        }
        routes.reverse();
        Ok(routes)
    }
    /// Withdraw all original sources for independent postloan retirement.
    #[must_use]
    pub fn into_parts(self) -> SelectedPortTraceBirthParts {
        (self.changes, self.routes, self.retired)
    }
}

impl SessionMap {
    /// Observe authoritative future-Port defaults without allocating a cohort.
    #[must_use]
    pub fn has_selected_new_port_trace(&self) -> bool {
        self.0
            .values()
            .any(|registry| registry.selected_new_port_trace.is_some())
    }
    /// Observe one accepted event class in the canonical Port associations.
    /// This borrows flags only and never upgrades or retires a session handle.
    ///
    /// # Panics
    /// Panics if the supplied original identity belongs to a different VM.
    #[doc(hidden)]
    pub fn has_selected_port_receive_trace(
        &self,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> bool {
        assert!(
            identity.belongs_to_vm(domain),
            "same original Port trace VM"
        );
        self.0.values().any(|row| {
            row.selected_port_tracees
                .get(identity.port())
                .is_some_and(|(flags, _, _)| flags & crate::flags::TRACE_RECEIVE != 0)
        })
    }

    /// Observe scheduling flags on the same qualified Port identity.
    ///
    /// # Panics
    /// Panics if the identity belongs to another VM.
    #[must_use]
    pub fn has_selected_port_schedule_trace(
        &self,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> bool {
        assert!(
            identity.belongs_to_vm(domain),
            "same original Port trace VM"
        );
        self.0.values().any(|row| {
            row.selected_port_tracees
                .get(identity.port())
                .is_some_and(|(flags, _, _)| flags & crate::flags::TRACE_SCHED_PORTS != 0)
        })
    }

    /// Borrow the accepted control-input tracing classes without upgrading owners.
    ///
    /// # Panics
    /// Panics if the exact identity belongs to another VM.
    #[doc(hidden)]
    pub fn has_selected_port_control_trace(
        &self,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> bool {
        assert!(
            identity.belongs_to_vm(domain),
            "same original Port trace VM"
        );
        self.0.values().any(|row| {
            row.selected_port_tracees
                .get(identity.port())
                .is_some_and(|(flags, _, _)| {
                    flags & (crate::flags::TRACE_RECEIVE | crate::flags::TRACE_SCHED_PORTS) != 0
                })
        })
    }

    /// Observe any original Port association under its actual registry guard.
    /// This does not infer membership from an aggregate event mask.
    ///
    /// # Panics
    /// Panics if the supplied original identity belongs to a different VM.
    #[must_use]
    pub fn has_selected_port_trace(
        &self,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> bool {
        assert!(
            identity.belongs_to_vm(domain),
            "Port trace observation requires its original VM"
        );
        self.0
            .values()
            .any(|registry| registry.selected_port_tracees.contains_key(identity.port()))
    }
    /// Pin the exact original Port row for a guard-free association probe.
    ///
    /// # Panics
    /// Panics if the identity does not belong to the actual calling VM.
    pub fn snapshot_selected_port_tracee(
        &self,
        reservation: SelectedTraceeReservation,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> SelectedTraceeSnapshot {
        assert!(
            identity.belongs_to_vm(domain),
            "Port trace snapshot requires its original VM"
        );
        let previous = self
            .0
            .get(&reservation.session_id)
            .and_then(|row| row.selected_port_tracees.get(identity.port()))
            .cloned();
        SelectedTraceeSnapshot {
            reservation,
            previous,
        }
    }

    /// Revalidate the original session and Port row publication revision.
    #[must_use]
    pub fn selected_port_tracee_snapshot_matches(
        &self,
        snapshot: &SelectedTraceeSnapshot,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> bool {
        if !identity.belongs_to_vm(domain) {
            return false;
        }
        let Some(row) = self.0.get(&snapshot.reservation.session_id) else {
            return false;
        };
        selected_tracee_reservation_matches(row, &snapshot.reservation)
            && row
                .selected_port_tracees
                .get(identity.port())
                .map(|(_, _, registration)| *registration)
                == snapshot
                    .previous
                    .as_ref()
                    .map(|(_, _, registration)| *registration)
    }

    /// Prepare OTP's ordinary Port mutation from its exact retained row.
    /// The owner supplies bounded State comparison and tracer-status probes.
    ///
    /// # Errors
    /// Returns exact session, tracer conflict or semantic-probe refusal.
    ///
    /// # Panics
    /// Panics if the qualified original identity belongs to a different VM.
    #[allow(
        clippy::too_many_arguments,
        reason = "the original Port, mutation and source-free probes remain explicit"
    )]
    pub fn prepare_selected_port_tracee_change<ProbeFailure>(
        &self,
        session_id: u64,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
        enable: bool,
        mask: u32,
        proposed: Option<&SelectedTraceeAssociation>,
        mut tracer_matches: impl FnMut(
            &SelectedTraceeAssociation,
            &SelectedTraceeAssociation,
        ) -> Result<bool, ProbeFailure>,
        mut old_tracer_enabled: impl FnMut(
            &SelectedTraceeAssociation,
            &dreamvm_term::Port,
        ) -> Result<bool, ProbeFailure>,
    ) -> Result<SelectedTraceePreparedChange, SelectedTraceePrepareRejection<ProbeFailure>> {
        assert!(
            identity.belongs_to_vm(domain),
            "Port trace preparation requires its original VM"
        );
        let row = self
            .0
            .get(&session_id)
            .ok_or(SelectedTraceePrepareRejection::MissingSession)?;
        let previous = row.selected_port_tracees.get(identity.port());
        if enable {
            let proposed = proposed.ok_or(SelectedTraceePrepareRejection::MissingTracer)?;
            if let Some((flags, old, _)) = previous
                && flags & crate::flags::TRACEE_FLAGS != 0
                && !tracer_matches(old, proposed).map_err(SelectedTraceePrepareRejection::Probe)?
                && old_tracer_enabled(old, identity.port())
                    .map_err(SelectedTraceePrepareRejection::Probe)?
            {
                return Err(SelectedTraceePrepareRejection::AlreadyTraced);
            }
        }
        let previous_flags = previous.map_or(0, |(flags, _, _)| *flags);
        let effective_session_flags = if enable {
            previous_flags | mask
        } else {
            previous_flags & !mask
        };
        let publication = if effective_session_flags == 0 {
            SelectedTraceePublication::Remove
        } else {
            let association = if let Some(proposed) = proposed {
                proposed
            } else {
                &previous
                    .ok_or(SelectedTraceePrepareRejection::MissingTracer)?
                    .1
            };
            SelectedTraceePublication::Set {
                flags: effective_session_flags,
                association: association.clone(),
            }
        };
        Ok(SelectedTraceePreparedChange {
            publication,
            changed: false,
            effective_session_flags,
            aggregate_process_flags: 0,
        })
    }
    /// Reserve Port membership under the same guard used for publication.
    /// Errors preserve membership and the original request.
    ///
    /// # Errors
    /// Returns original storage or session refusal before publication.
    /// # Panics
    /// Panics if the canonical reservation fails to retain its session.
    pub fn reserve_selected_port_tracee(
        &mut self,
        session_id: u64,
        additional: usize,
    ) -> Result<SelectedTraceeReservation, SelectedTraceePublicationRejection> {
        let reservation = self.reserve_selected_tracee(session_id, 0)?;
        self.1
            .checked_add(
                u64::try_from(additional)
                    .map_err(|_| SelectedTraceePublicationRejection::Allocation)?,
            )
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        self.0
            .get_mut(&session_id)
            .expect("reserved session")
            .selected_port_tracees
            .try_reserve(additional)
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        Ok(reservation)
    }
    /// Publish an admitted Port association allocation-free. The original
    /// canonical Live owner qualifies membership before calling this method.
    /// Returns displaced state for postloan retirement, or unchanged input
    /// when the exact reserved session has disappeared.
    ///
    /// # Errors
    /// Returns original storage or session refusal before publication.
    ///
    /// # Panics
    /// Panics when an internal consumer passes a different VM domain or
    /// abandons the original admitted registry guard before commit.
    pub fn publish_selected_port_tracee(
        &mut self,
        reservation: &SelectedTraceeReservation,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
        publication: SelectedTraceePublication,
    ) -> Result<Option<(u32, SelectedTraceeAssociation)>, SelectedTraceePublicationFailure> {
        assert!(
            identity.belongs_to_vm(domain),
            "Port trace publication requires its original VM"
        );
        let Some(row) = self.0.get_mut(&reservation.session_id) else {
            return Err(SelectedTraceePublicationFailure {
                rejection: SelectedTraceePublicationRejection::MissingSession,
                publication,
            });
        };
        if !selected_tracee_reservation_matches(row, reservation) {
            return Err(SelectedTraceePublicationFailure {
                rejection: SelectedTraceePublicationRejection::MissingSession,
                publication,
            });
        }
        let revision = self.2;
        self.2 = self
            .2
            .checked_add(1)
            .expect("admitted Port publication revision");
        Ok(match publication {
            SelectedTraceePublication::Remove => row
                .selected_port_tracees
                .remove(identity.port())
                .map(|(flags, association, _)| (flags, association)),
            SelectedTraceePublication::Set { flags, association } => {
                assert_ne!(flags, 0, "zero Port flags remove the association");
                assert!(
                    row.selected_port_tracees.contains_key(identity.port())
                        || row.selected_port_tracees.len() < row.selected_port_tracees.capacity(),
                    "Port association capacity was admitted"
                );
                let order = match row.selected_port_tracees.get(identity.port()) {
                    Some((_, _, registration)) => registration.registration_order,
                    None => {
                        let order = self.1;
                        self.1 = self.1.checked_add(1).expect("admitted Port registration");
                        order
                    }
                };
                row.selected_port_tracees
                    .insert(
                        identity.port().clone(),
                        (
                            flags,
                            association,
                            SelectedTraceeRegistration {
                                registration_order: order,
                                publication_revision: revision,
                            },
                        ),
                    )
                    .map(|(flags, association, _)| (flags, association))
            }
        })
    }
    /// Borrow the exact session's future-Port default under its registry guard.
    #[must_use]
    pub fn selected_new_port_trace(
        &self,
        session_id: u64,
    ) -> Option<&(u32, SelectedTraceeAssociation)> {
        self.0.get(&session_id)?.selected_new_port_trace.as_ref()
    }
    /// Replace a prepared future-Port default after return admission. The same
    /// reserved session and guard must cover paired process-default publication.
    ///
    /// # Errors
    /// Returns original storage or session refusal before publication.
    /// # Panics
    /// Panics if an internal consumer publishes zero flags as an association.
    pub fn publish_selected_new_port_trace(
        &mut self,
        reservation: &SelectedTraceeReservation,
        publication: SelectedTraceePublication,
    ) -> Result<Option<(u32, SelectedTraceeAssociation)>, SelectedTraceePublicationFailure> {
        let Some(row) = self.0.get_mut(&reservation.session_id) else {
            return Err(SelectedTraceePublicationFailure {
                rejection: SelectedTraceePublicationRejection::MissingSession,
                publication,
            });
        };
        if !selected_tracee_reservation_matches(row, reservation) {
            return Err(SelectedTraceePublicationFailure {
                rejection: SelectedTraceePublicationRejection::MissingSession,
                publication,
            });
        }
        Ok(match publication {
            SelectedTraceePublication::Remove => row.selected_new_port_trace.take(),
            SelectedTraceePublication::Set { flags, association } => {
                assert_ne!(flags, 0, "zero future-Port flags remove the default");
                row.selected_new_port_trace.replace((flags, association))
            }
        })
    }
    /// Prepare complete future-default inheritance and original open routes.
    /// All storage is admitted before cloning any association. The caller must
    /// retain this same registry guard through Live/result publication.
    ///
    /// # Errors
    /// Returns original storage or session refusal before publication.
    ///
    /// # Panics
    /// Panics when an internal consumer passes a different VM domain or
    /// abandons the original admitted registry guard before commit.
    pub fn prepare_selected_port_trace_birth(
        &mut self,
        identity: SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<PreparedSelectedPortTraceBirth, SelectedTraceePublicationRejection> {
        assert!(
            identity.belongs_to_vm(domain),
            "Port birth requires its original VM"
        );
        let mut changes = Vec::new();
        let mut routes = Vec::new();
        let mut retired = Vec::new();
        let mut session_ids = Vec::new();
        session_ids
            .try_reserve_exact(self.0.len())
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        session_ids.extend(self.0.keys().copied());
        session_ids.sort_unstable();
        let count = self
            .0
            .values()
            .filter(|row| row.selected_new_port_trace.is_some())
            .count();
        changes
            .try_reserve_exact(count)
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        routes
            .try_reserve_exact(count)
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        let retirement_count = count
            .checked_mul(2)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        retired
            .try_reserve_exact(retirement_count)
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        let count64 = u64::try_from(count)
            .map_err(|_| SelectedTraceePublicationRejection::IdentityExhausted)?;
        self.1
            .checked_add(count64)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        self.2
            .checked_add(count64)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        // Reserve every original session map before retaining arbitrary module
        // state. Failed capacity admission leaves the defaults untouched.
        for row in self
            .0
            .values_mut()
            .filter(|row| row.selected_new_port_trace.is_some())
        {
            row.selected_port_tracees
                .try_reserve(1)
                .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        }
        let mut order = self.1;
        for session_id in session_ids {
            let row = self.0.get(&session_id).expect("same registry guard");
            let Some((flags, association)) = &row.selected_new_port_trace else {
                continue;
            };
            let handle = if session_id == SESSION_DEFAULT {
                None
            } else {
                let Some(handle) = row.selected_session_handle.as_ref().and_then(Weak::upgrade)
                else {
                    continue;
                };
                Some(handle)
            };
            let reservation = SelectedTraceeReservation {
                session_id,
                session_handle: handle,
            };
            if flags & crate::flags::TRACE_PORTS != 0
                && let Some(destination) = association.destination()
            {
                routes.push(SelectedPortTraceRoute {
                    session_id,
                    destination,
                    flags: *flags,
                    program: None,
                    registration_order: order,
                });
            }
            changes.push((
                reservation,
                Some(SelectedTraceePublication::Set {
                    flags: *flags,
                    association: association.clone(),
                }),
            ));
            order += 1;
        }
        // Routes are a filtered subsequence of increasing registration order.
        routes.reverse();
        Ok(PreparedSelectedPortTraceBirth {
            identity,
            changes,
            routes,
            retired,
        })
    }
    /// Commit original Port inheritance without allocation or source retirement.
    /// The exact same registry guard must still protect the prepared defaults.
    ///
    /// # Panics
    /// Panics when an internal consumer passes a different VM domain or
    /// abandons the original admitted registry guard before commit.
    pub fn commit_selected_port_trace_birth(
        &mut self,
        prepared: &mut PreparedSelectedPortTraceBirth,
        domain: &dreamvm_term::VmIdentityDomain,
    ) {
        for (reservation, publication) in &mut prepared.changes {
            let retired = self
                .publish_selected_port_tracee(
                    reservation,
                    &prepared.identity,
                    domain,
                    publication
                        .take()
                        .expect("one Port inheritance publication"),
                )
                .expect("same trace guard retains the reserved session");
            prepared.retired.push(retired);
        }
    }
    /// Withdraw only this original failed-start inheritance after its owed Out.
    /// This uses the original birth retirement seats without allocation. A
    /// destroyed or replaced session is left untouched; its original owners
    /// already belong to that session's retirement transaction.
    ///
    /// Removal invalidates the original Some registration without publishing
    /// another registration. The monotonic publication clock is unchanged;
    /// any later insertion still receives the next unused revision.
    ///
    /// # Panics
    /// Panics if the original birth belongs to another VM or was not published.
    pub fn retire_failed_selected_port_trace_birth(
        &mut self,
        prepared: &mut PreparedSelectedPortTraceBirth,
        domain: &dreamvm_term::VmIdentityDomain,
    ) {
        assert!(prepared.identity.belongs_to_vm(domain));
        assert!(
            prepared
                .changes
                .iter()
                .all(|(_, publication)| publication.is_none())
        );
        for (reservation, _) in &prepared.changes {
            let Some(row) = self.0.get_mut(&reservation.session_id) else {
                continue;
            };
            if !selected_tracee_reservation_matches(row, reservation) {
                continue;
            }
            if let Some((flags, association, _)) =
                row.selected_port_tracees.remove(prepared.identity.port())
            {
                prepared.retired.push(Some((flags, association)));
            }
        }
    }

    /// Freeze original Port routes; callers run the retained message match
    /// program and module tracer callback before actual destination publication.
    ///
    /// # Errors
    /// Returns original storage or session refusal before publication.
    ///
    /// # Panics
    /// Panics when an internal consumer passes a different VM domain or
    /// abandons the original admitted registry guard before commit.
    pub fn selected_port_trace_routes(
        &self,
        identity: &SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
        class: SelectedPortTraceClass,
    ) -> Result<SelectedPortTraceRouteSnapshot, std::collections::TryReserveError> {
        assert!(
            identity.belongs_to_vm(domain),
            "Port route snapshot requires its original VM"
        );
        let flag = match class {
            SelectedPortTraceClass::Ports => crate::flags::TRACE_PORTS,
            SelectedPortTraceClass::Schedule => crate::flags::TRACE_SCHED_PORTS,
            SelectedPortTraceClass::Send => crate::flags::TRACE_SEND,
            SelectedPortTraceClass::Receive => crate::flags::TRACE_RECEIVE,
        };
        let mut routes = Vec::new();
        let mut pins = Vec::new();
        routes.try_reserve_exact(self.0.len())?;
        pins.try_reserve_exact(self.0.len())?;
        for (&session_id, row) in &self.0 {
            let Some((flags, association, registration)) =
                row.selected_port_tracees.get(identity.port())
            else {
                continue;
            };
            if flags & flag == 0 {
                continue;
            }
            let event = match class {
                SelectedPortTraceClass::Send => Some(&row.send_tracing),
                SelectedPortTraceClass::Receive => Some(&row.recv_tracing),
                _ => None,
            };
            if event.is_some_and(|event| !event.on) {
                continue;
            }
            if session_id != SESSION_DEFAULT {
                let Some(handle) = row.selected_session_handle.as_ref().and_then(Weak::upgrade)
                else {
                    continue;
                };
                pins.push(handle);
            }
            let Some(destination) = association.destination() else {
                continue;
            };
            routes.push(SelectedPortTraceRoute {
                session_id,
                destination,
                flags: *flags,
                program: event.and_then(|event| event.match_spec.clone()),
                registration_order: registration.registration_order,
            });
        }
        routes.sort_unstable_by_key(|route| std::cmp::Reverse(route.registration_order));
        Ok(SelectedPortTraceRouteSnapshot { routes, pins })
    }
    /// Preadmit the complete retirement cohort before irreversible close.
    /// Retain the same write guard through withdrawal; no rows change here.
    ///
    /// # Errors
    /// Returns original storage or session refusal before publication.
    ///
    /// # Panics
    /// Panics when an internal consumer passes a different VM domain or
    /// abandons the original admitted registry guard before commit.
    pub fn prepare_selected_port_trace_retirement(
        &self,
        identity: SelectedPortTraceIdentity,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<PreparedSelectedPortTraceRetirement, SelectedTraceePublicationRejection> {
        assert!(
            identity.belongs_to_vm(domain),
            "Port close requires its original VM"
        );
        let count = u64::try_from(self.0.len())
            .map_err(|_| SelectedTraceePublicationRejection::IdentityExhausted)?;
        self.2
            .checked_add(count)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        let mut retired = Vec::new();
        retired
            .try_reserve_exact(self.0.len())
            .map_err(|_| SelectedTraceePublicationRejection::Allocation)?;
        Ok(PreparedSelectedPortTraceRetirement { identity, retired })
    }
    /// Withdraw all associations into their original preadmitted cohort.
    /// This is allocation-free and never drops tracer state under the guard.
    ///
    /// # Panics
    /// Panics when an internal consumer passes a different VM domain or
    /// abandons the original admitted registry guard before commit.
    pub fn commit_selected_port_trace_retirement(
        &mut self,
        prepared: &mut PreparedSelectedPortTraceRetirement,
        domain: &dreamvm_term::VmIdentityDomain,
    ) {
        assert!(
            prepared.identity.belongs_to_vm(domain),
            "Port close retains its original VM"
        );
        for row in self.0.values_mut() {
            if let Some((flags, association, _)) =
                row.selected_port_tracees.remove(prepared.identity.port())
            {
                self.2 = self
                    .2
                    .checked_add(1)
                    .expect("Port withdrawal revision was admitted");
                prepared.retired.push((flags, association));
            }
        }
    }
}
/// Original complete Port close retirement storage, admitted before effects.
#[derive(Debug)]
#[doc(hidden)]
pub struct PreparedSelectedPortTraceRetirement {
    identity: SelectedPortTraceIdentity,
    retired: Vec<(u32, SelectedTraceeAssociation)>,
}
impl PreparedSelectedPortTraceRetirement {
    /// Retire every withdrawn original association independently after loans.
    ///
    /// # Errors
    /// Returns the first destructor panic after attempting every source.
    pub fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        let mut keep = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    core::mem::forget(replacement);
                }
            }
        };
        for (_, association) in self.into_retired() {
            keep(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(association),
            )));
        }
        first.map_or(Ok(()), Err)
    }

    /// Withdraw original associations for independent postloan retirement.
    #[must_use]
    pub fn into_retired(self) -> Vec<(u32, SelectedTraceeAssociation)> {
        self.retired
    }
}

/// Original detached Port associations, withdrawn without allocation.
/// Retire each member after registry and resident loans end.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedPortTraceRetirement {
    rows: HashMap<dreamvm_term::Port, (u32, SelectedTraceeAssociation, SelectedTraceeRegistration)>,
    future: Option<(u32, SelectedTraceeAssociation)>,
}
impl SelectedPortTraceRetirement {
    /// Retire every original association independently, retaining the first
    /// incident while containing any later incident destructor.
    ///
    /// # Errors
    /// Returns the first destructor panic after attempting every owner.
    pub fn retire(self) -> std::thread::Result<()> {
        fn fold(
            first: &mut Option<Box<dyn std::any::Any + Send>>,
            result: std::thread::Result<()>,
        ) {
            if let Err(incident) = result {
                if first.is_none() {
                    *first = Some(incident);
                } else if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(replacement);
                }
            }
        }
        let mut first = None;
        for (_, (_, association, _)) in self.rows {
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(association))),
            );
        }
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.future))),
        );
        first.map_or(Ok(()), Err)
    }
}
impl TraceRegistry {
    /// Withdraw Port owners from an already removed session for postloan
    /// independent retirement. The remaining registry stays on its same source.
    #[must_use]
    pub fn take_selected_port_trace_retirement(&mut self) -> SelectedPortTraceRetirement {
        SelectedPortTraceRetirement {
            rows: core::mem::take(&mut self.selected_port_tracees),
            future: self.selected_new_port_trace.take(),
        }
    }
}
impl SessionMap {
    /// Admit full Port-domain disable before publishing its original count.
    /// The same registry guard must span preparation and withdrawal.
    ///
    /// # Errors
    /// Returns session or revision-space refusal without changing associations.
    pub fn prepare_selected_port_trace_disable_all(
        &mut self,
        session_id: u64,
    ) -> Result<SelectedTraceeReservation, SelectedTraceePublicationRejection> {
        let reservation = self.reserve_selected_tracee(session_id, 0)?;
        let count = u64::try_from(self.0[&session_id].selected_port_tracees.len())
            .map_err(|_| SelectedTraceePublicationRejection::IdentityExhausted)?;
        self.2
            .checked_add(count)
            .ok_or(SelectedTraceePublicationRejection::IdentityExhausted)?;
        Ok(reservation)
    }
    /// Withdraw all Port associations and the future default allocation-free.
    /// The original permission publishes both process and Port domains under
    /// this same registry guard; the returned sources retire only after it ends.
    ///
    /// # Panics
    /// Panics if the consumer abandoned the exact prepared session guard.
    pub fn commit_selected_port_trace_disable_all(
        &mut self,
        reservation: &SelectedTraceeReservation,
    ) -> SelectedPortTraceRetirement {
        let row = self
            .0
            .get_mut(&reservation.session_id)
            .expect("same prepared session");
        assert!(
            selected_tracee_reservation_matches(row, reservation),
            "same exact session"
        );
        let count =
            u64::try_from(row.selected_port_tracees.len()).expect("admitted Port revision count");
        self.2 = self
            .2
            .checked_add(count)
            .expect("admitted Port disable revisions");
        row.take_selected_port_trace_retirement()
    }
}

impl TraceRegistry {
    #[doc(hidden)]
    /// Retire the removed registry offguard, containing every graph owner
    /// independently so a module resource finalizer cannot skip later sources.
    pub fn retire_selected_sources(self) -> std::thread::Result<()> {
        let mut registry = self;
        fn fold(
            first: &mut Option<Box<dyn std::any::Any + Send>>,
            result: std::thread::Result<()>,
        ) {
            if let Err(incident) = result {
                if first.is_none() {
                    *first = Some(incident);
                } else if let Err(replacement) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(replacement);
                }
            }
        }
        let mut first = None;
        for (_, pattern) in core::mem::take(&mut registry.patterns) {
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pattern))),
            );
        }
        for (_, pattern) in core::mem::take(&mut registry.local_patterns) {
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pattern))),
            );
        }
        for (_, pattern) in core::mem::take(&mut registry.meta_patterns) {
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pattern.match_spec))),
            );
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pattern.tracer))),
            );
        }
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(registry.send_tracing.match_spec.take())
            })),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(registry.recv_tracing.match_spec.take())
            })),
        );
        for (_, (_, association, _)) in core::mem::take(&mut registry.selected_tracees) {
            fold(
                &mut first,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(association))),
            );
        }
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(registry.selected_new_process_trace.take())
            })),
        );
        fold(
            &mut first,
            registry.take_selected_port_trace_retirement().retire(),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(registry.on_load.match_spec.take())
            })),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(registry.on_load.meta_match_spec.take())
            })),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(registry.on_load.meta_tracer.take())
            })),
        );
        fold(
            &mut first,
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(registry))),
        );
        first.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod selected_proc_route_tests {
    use super::*;

    fn pid(id: u32) -> ErlPid {
        ErlPid::external(erly_symbols::Pid::new(
            Atom::known("nonode@nohost"),
            id,
            0,
            0,
        ))
    }

    fn session(id: u64, name: &str, tracer: ErlPid) -> Arc<SelectedTraceSessionHandle> {
        let identity = SelectedTraceSessionIdentity {
            id,
            name: Atom::known(name),
            weak_id: id,
        };
        let reference = Ref::external(
            erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[id as u32]).unwrap(),
        );
        SelectedTraceSessionHandle::new(
            identity,
            reference,
            SelectedSessionTracer::Pid(tracer),
            |_| {},
        )
    }

    fn publish(
        sessions: &mut SessionMap,
        session_id: u64,
        tracee: &ErlPid,
        association: SelectedTraceeAssociation,
    ) {
        let reservation = sessions.reserve_selected_tracee(session_id, 1).unwrap();
        let displaced = sessions
            .publish_selected_tracee(
                &reservation,
                tracee.clone(),
                SelectedTraceePublication::Set {
                    flags: crate::flags::TRACE_PROCS,
                    association,
                },
            )
            .unwrap();
        drop(reservation);
        drop(displaced);
    }

    #[test]
    fn link_source_clear_requalifies_destroyed_sessions_and_revision_space() {
        use crate::flags::{TRACE_PROCS, TRACE_SOL, TRACE_SOL1};
        let tracee = pid(1);
        let tracer = pid(2);
        let custom = session(1, "link-source", tracer.clone());
        let mut sessions = SessionMap::default();
        sessions.0.insert(
            custom.identity().id(),
            TraceRegistry {
                selected_session_handle: Some(Arc::downgrade(&custom)),
                ..TraceRegistry::default()
            },
        );
        publish(
            &mut sessions,
            SESSION_DEFAULT,
            &tracee,
            SelectedTraceeAssociation::Direct(SelectedTraceDestination::Process(tracer)),
        );
        publish(
            &mut sessions,
            custom.identity().id(),
            &tracee,
            SelectedTraceeAssociation::Session(Arc::downgrade(&custom)),
        );
        for row in sessions.0.values_mut() {
            row.selected_tracees.get_mut(&tracee).unwrap().0 |= TRACE_SOL | TRACE_SOL1;
        }
        let inheritance = sessions
            .prepare_selected_link_trace_source(&tracee)
            .unwrap();
        assert_eq!(inheritance.changes.len(), 2);
        drop(sessions.destroy(custom.identity().id()));
        assert_eq!(
            inheritance.changes.len(),
            2,
            "the frozen target state stays owned"
        );
        let before_flags = sessions.0[&SESSION_DEFAULT].selected_tracees[&tracee].0;
        let revision = sessions.2;
        sessions.2 = u64::MAX;
        assert!(matches!(
            sessions.prepare_selected_link_trace_source_clear(&tracee, &inheritance),
            Err(SelectedTraceePublicationRejection::IdentityExhausted)
        ));
        assert_eq!(
            sessions.0[&SESSION_DEFAULT].selected_tracees[&tracee].0,
            before_flags
        );
        sessions.2 = revision;
        sessions
            .prepare_selected_link_trace_source_clear(&tracee, &inheritance)
            .unwrap();
        assert_eq!(
            sessions.commit_selected_link_trace_source(&tracee, &inheritance),
            TRACE_PROCS
        );
        assert_eq!(
            sessions.2,
            revision + 1,
            "only the surviving row consumes a revision"
        );
    }

    #[test]
    fn one_shot_only_inheritance_leaves_the_target_untraced() {
        use crate::flags::{TRACE_SOL1, TRACE_SOS1};
        let source = pid(1);
        let tracer = pid(2);
        let child = pid(3);
        for (one_shot, linked) in [(TRACE_SOS1, false), (TRACE_SOL1, true)] {
            let mut sessions = SessionMap::default();
            publish(
                &mut sessions,
                SESSION_DEFAULT,
                &source,
                SelectedTraceeAssociation::Direct(SelectedTraceDestination::Process(
                    tracer.clone(),
                )),
            );
            sessions
                .0
                .get_mut(&SESSION_DEFAULT)
                .unwrap()
                .selected_tracees
                .get_mut(&source)
                .unwrap()
                .0 = one_shot;
            let inheritance = sessions
                .prepare_selected_spawn_trace_source(&source, linked)
                .unwrap();
            let prepared = if linked {
                sessions.prepare_selected_link_trace_target(&child, &inheritance)
            } else {
                sessions.prepare_selected_spawn_trace_target(&child, &inheritance)
            }
            .unwrap();
            assert!(prepared.routes.is_empty());
            sessions.commit_selected_link_trace_target(child.clone(), prepared);
            assert!(
                !sessions.0[&SESSION_DEFAULT]
                    .selected_tracees
                    .contains_key(&child),
                "one-shot flags are consumed, leaving the child untraced"
            );
        }
    }

    #[test]
    fn failed_port_birth_removal_invalidates_snapshot_without_a_new_revision() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let port = domain.mint_port(1).expect("original local port");
        let identity = SelectedPortTraceIdentity::qualify(&port, &domain).unwrap();
        let custom = session(1, "failed-port-birth", pid(2));
        let weak = Arc::downgrade(&custom);
        let id = custom.identity().id();
        let mut sessions = SessionMap::default();
        sessions.0.insert(
            id,
            TraceRegistry {
                selected_session_handle: Some(weak.clone()),
                selected_new_port_trace: Some((
                    crate::flags::TRACE_PORTS,
                    SelectedTraceeAssociation::Session(weak.clone()),
                )),
                ..TraceRegistry::default()
            },
        );
        let mut birth = sessions
            .prepare_selected_port_trace_birth(identity.clone(), &domain)
            .unwrap();
        sessions.commit_selected_port_trace_birth(&mut birth, &domain);
        let reservation = sessions.reserve_selected_port_tracee(id, 0).unwrap();
        let snapshot = sessions.snapshot_selected_port_tracee(reservation, &identity, &domain);
        assert!(sessions.selected_port_tracee_snapshot_matches(&snapshot, &identity, &domain));
        let next_unused = sessions.2;
        let retired_capacity = birth.retired.capacity();
        sessions.2 = u64::MAX;
        sessions.retire_failed_selected_port_trace_birth(&mut birth, &domain);
        assert_eq!(sessions.2, u64::MAX);
        assert!(!sessions.selected_port_tracee_snapshot_matches(&snapshot, &identity, &domain));
        assert_eq!(birth.retired.capacity(), retired_capacity);
        assert!(
            matches!(birth.retired.last(), Some(Some((_, SelectedTraceeAssociation::Session(source))))
            if Weak::ptr_eq(source, &weak))
        );

        // Restore only the injected clock fault. A supported reinsertion uses
        // the same next unused revision, never the removed registration's stamp.
        sessions.2 = next_unused;
        {
            let reservation = sessions.reserve_selected_port_tracee(id, 1).unwrap();
            let displaced = sessions
                .publish_selected_port_tracee(
                    &reservation,
                    &identity,
                    &domain,
                    SelectedTraceePublication::Set {
                        flags: crate::flags::TRACE_PORTS,
                        association: SelectedTraceeAssociation::Session(weak.clone()),
                    },
                )
                .unwrap();
            assert!(displaced.is_none());
            assert_eq!(
                sessions.0[&id].selected_port_tracees[&port]
                    .2
                    .publication_revision,
                next_unused
            );
            assert!(!sessions.selected_port_tracee_snapshot_matches(&snapshot, &identity, &domain));
        }
        drop(snapshot);
        drop(custom);
        assert!(
            weak.upgrade().is_some(),
            "original birth still pins its source"
        );
        birth
            .retire()
            .expect("retire the exact failed-birth source offguard");
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn process_routes_follow_tracee_registration_and_rejoin_order() {
        let tracee = pid(1);
        let tracer = pid(2);
        let first = session(1, "first", tracer.clone());
        let second = session(2, "second", tracer.clone());
        let first_id = first.identity().id();
        let second_id = second.identity().id();
        let mut sessions = SessionMap::default();
        for handle in [&first, &second] {
            let row = TraceRegistry {
                selected_session_handle: Some(Arc::downgrade(handle)),
                ..TraceRegistry::default()
            };
            sessions.0.insert(handle.identity().id(), row);
        }
        publish(
            &mut sessions,
            SESSION_DEFAULT,
            &tracee,
            SelectedTraceeAssociation::Direct(SelectedTraceDestination::Process(tracer)),
        );
        publish(
            &mut sessions,
            first_id,
            &tracee,
            SelectedTraceeAssociation::Session(Arc::downgrade(&first)),
        );
        publish(
            &mut sessions,
            second_id,
            &tracee,
            SelectedTraceeAssociation::Session(Arc::downgrade(&second)),
        );
        let order = |sessions: &SessionMap| {
            sessions
                .selected_proc_routes(&tracee)
                .unwrap()
                .into_iter()
                .map(|route| route.session_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&sessions), [second_id, first_id, SESSION_DEFAULT]);

        publish(
            &mut sessions,
            first_id,
            &tracee,
            SelectedTraceeAssociation::Session(Arc::downgrade(&first)),
        );
        assert_eq!(order(&sessions), [second_id, first_id, SESSION_DEFAULT]);

        let reservation = sessions.reserve_selected_tracee(first_id, 0).unwrap();
        let displaced = sessions
            .publish_selected_tracee(
                &reservation,
                tracee.clone(),
                SelectedTraceePublication::Remove,
            )
            .unwrap();
        drop(reservation);
        drop(displaced);
        publish(
            &mut sessions,
            first_id,
            &tracee,
            SelectedTraceeAssociation::Session(Arc::downgrade(&first)),
        );
        assert_eq!(order(&sessions), [first_id, second_id, SESSION_DEFAULT]);
    }
}

#[cfg(test)]
mod perf;
