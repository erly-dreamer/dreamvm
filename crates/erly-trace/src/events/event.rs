//! Decoded trace event types.

use std::fmt;

use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Port};

/// Canonical `{Module, Function, Arity}` identity triple. Re-exported
/// from [`erly_symbols`]. For call events that carry actual argument
/// values (when the trace flag captures args rather than arity), see
/// [`TraceEventKind::Call`]'s `args: Option<Vec<Term>>` field.
pub use erly_symbols::Mfa;

/// A decoded trace event.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TraceEvent {
    /// A normal `{trace, ...}` or `{trace_ts, ...}` message.
    Trace(TraceMessage),
    /// A drop notification. Count of dropped messages.
    Drop(u32),
    /// A `{seq_trace, ...}` message.
    SeqTrace(SeqTraceMessage),
}

impl TraceEvent {
    /// Programmatic constructor for test harnesses and simulators.
    /// Wraps a [`TraceMessage`] in [`TraceEvent::Trace`].
    /// For parsed data use [`crate::events::parse_event`] / [`crate::events::events`].
    pub fn trace(message: TraceMessage) -> Self {
        TraceEvent::Trace(message)
    }

    /// Programmatic constructor for test harnesses and simulators.
    /// Wraps a [`SeqTraceMessage`] in [`TraceEvent::SeqTrace`].
    /// For parsed data use [`crate::events::parse_event`] / [`crate::events::events`].
    pub fn seq_trace(message: SeqTraceMessage) -> Self {
        TraceEvent::SeqTrace(message)
    }
}

/// A normal `{trace, ...}` or `{trace_ts, ...}` message.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TraceMessage {
    /// The process or port that was traced.
    pub tracee: Tracee,
    /// `Some` when the original tuple was `trace_ts`; `None` for `trace`.
    pub timestamp: Option<Timestamp>,
    /// The per-tag payload.
    pub event: TraceEventKind,
    /// Scheduler number, present when the recording enabled the
    /// `scheduler_id` trace flag. The tracer appends it after the
    /// optional match-spec result and before any timestamp
    /// (`erts/emulator/nifs/common/erl_tracer_nif.c` appends
    /// `match_spec_result`, then `scheduler_id`, then the timestamp).
    pub scheduler_id: Option<u32>,
}

impl TraceMessage {
    /// Programmatic constructor for test harnesses and simulators.
    /// No validation; structural shape only.
    /// For parsed data use [`crate::events::parse_event`] / [`crate::events::events`].
    pub fn new(
        tracee: Tracee,
        event: TraceEventKind,
        timestamp: Option<Timestamp>,
        scheduler_id: Option<u32>,
    ) -> Self {
        Self {
            tracee,
            timestamp,
            event,
            scheduler_id,
        }
    }
}

/// A `{seq_trace, Label, SeqInfo}` or `{seq_trace, Label, SeqInfo, Timestamp}`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SeqTraceMessage {
    /// The sequential trace label.
    pub label: SeqLabel,
    /// `Some` when the original tuple carried a timestamp.
    pub timestamp: Option<Timestamp>,
    /// The sequential trace info payload.
    pub info: SeqTraceInfo,
}

impl SeqTraceMessage {
    /// Programmatic constructor for test harnesses and simulators.
    /// No validation; structural shape only.
    /// For parsed data use [`crate::events::parse_event`] / [`crate::events::events`].
    pub fn new(label: SeqLabel, info: SeqTraceInfo, timestamp: Option<Timestamp>) -> Self {
        Self {
            label,
            timestamp,
            info,
        }
    }
}

/// Either a process pid or a port.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Tracee {
    /// A process.
    Pid(Pid),
    /// A port.
    Port(Port),
}

/// A timestamp as it appeared on the wire.
///
/// The three variants correspond to the three timestamp flags of
/// `erlang:trace/3`. Different variants are not physically comparable
/// (their units and epochs differ): the derived `PartialOrd`/`Ord`
/// compares same-variant values field by field and falls back to
/// declaration order (NowStyle < Monotonic < StrictMonotonic) across
/// variants so collections can hold a total order, but that
/// cross-variant ordering is an artifact of the derivation, not a
/// time comparison; mixing variants in a single sorted set is
/// generally a caller bug.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Timestamp {
    /// `{MegaSec, Sec, MicroSec}`, emitted under the `timestamp`
    /// flag.
    NowStyle {
        /// Mega-seconds component of `erlang:now()`.
        mega_seconds: u32,
        /// Seconds component.
        seconds: u32,
        /// Micro-seconds component.
        micro_seconds: u32,
    },
    /// Native-monotonic integer, emitted under the
    /// `monotonic_timestamp` flag.
    Monotonic(i64),
    /// `{MonotonicTime, UniqueInteger}`, emitted under the
    /// `strict_monotonic_timestamp` flag.
    StrictMonotonic {
        /// Native monotonic time value.
        monotonic: i64,
        /// Strictly monotonic unique integer.
        unique: i64,
    },
}

impl Timestamp {
    /// Compute the signed delta from `self` to `later`, in the same
    /// units as the source variant.
    ///
    /// The returned `i64` is in the **native unit of the variant**:
    ///
    /// - `NowStyle`: microseconds since the Unix epoch (computed as
    ///   `mega_seconds * 1_000_000_000_000 + seconds * 1_000_000 +
    ///   micro_seconds`, cast to `i64`; see note on overflow below).
    /// - `Monotonic`: native time units as returned by
    ///   `erlang:monotonic_time/0` on the originating VM. On Linux
    ///   this is typically nanoseconds but is **not guaranteed**: the
    ///   caller must resolve the unit via
    ///   `TimestampUnit::NativeMonotonic` and a recording-time
    ///   annotation (the native scale can be approximated on the
    ///   originating VM with `erlang:convert_time_unit(1, second,
    ///   native)`, which OTP documents as an approximation).
    /// - `StrictMonotonic`: same native time units as `Monotonic`; the
    ///   `unique` suffix is ignored for delta purposes.
    ///
    /// Returns `None` when `self` and `later` are different variants
    /// (they are not comparable: different units, different epochs).
    ///
    /// Negative results are valid when `later` is before `self`.
    ///
    /// ## NowStyle overflow note
    ///
    /// The parser accepts the full `u32` range for each component (it
    /// does not bound mega-seconds to a plausible epoch). A single
    /// absolute microsecond value
    /// `mega * 1_000_000_000_000 + sec * 1_000_000 + micro` can
    /// therefore reach `~4.29e21` (`u32::MAX` mega-seconds), which
    /// overflows both `i64` and `u64`. The intermediate is computed
    /// in `i128` so no accepted `u32` input overflows. The returned
    /// `i64` is the *delta*, which fits whenever the two timestamps
    /// are within `i64::MAX` microseconds of each other (~292_471
    /// years); the delta is the value a caller actually consumes, and
    /// any real pair of trace timestamps is far inside that bound. The
    /// conversion to `i64` is saturating: a delta exceeding the `i64`
    /// range clamps to `i64::MIN`/`i64::MAX` rather than panicking or
    /// wrapping.
    pub fn delta_to(&self, later: &Timestamp) -> Option<i64> {
        match (self, later) {
            (
                Timestamp::NowStyle {
                    mega_seconds: ma,
                    seconds: sa,
                    micro_seconds: ua,
                },
                Timestamp::NowStyle {
                    mega_seconds: mb,
                    seconds: sb,
                    micro_seconds: ub,
                },
            ) => {
                let to_us = |mega: u32, sec: u32, micro: u32| -> i128 {
                    (mega as i128) * 1_000_000_000_000_i128
                        + (sec as i128) * 1_000_000_i128
                        + (micro as i128)
                };
                let delta = to_us(*mb, *sb, *ub) - to_us(*ma, *sa, *ua);
                Some(delta.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
            }
            (Timestamp::Monotonic(a), Timestamp::Monotonic(b)) => Some(b.saturating_sub(*a)),
            (
                Timestamp::StrictMonotonic { monotonic: a, .. },
                Timestamp::StrictMonotonic { monotonic: b, .. },
            ) => Some(b.saturating_sub(*a)),
            _ => None,
        }
    }
}

/// The time unit associated with a `Timestamp` delta.
///
/// `Timestamp::delta_to` returns a value in the **native unit of the
/// source variant**. This enum names those units and provides
/// conversion helpers so tools can render deltas in a portable unit
/// without embedding the conversion constants themselves.
///
/// ## Why units are not stored per-event
///
/// A trace file can contain millions of events. Storing a
/// `TimestampUnit` on every `Timestamp` variant would add 1 to 2
/// bytes per event in memory and is redundant: all events in a single
/// recording share the same unit (the flag that was active when the
/// trace was started). The unit is a file-level annotation, not a
/// per-event field. Tools attach it once (from a config flag or a
/// recording-time annotation) and pass it alongside the event stream.
///
/// ## Unit semantics
///
/// - `Microsecond`: the unit for `Timestamp::NowStyle` deltas (OTP
///   convention; `erlang:now()` returns `{MegaSec, Sec, MicroSec}`).
/// - `Nanosecond`: uncommon but possible for custom recording setups.
/// - `NativeMonotonic`: the unit for `Timestamp::Monotonic` and
///   `Timestamp::StrictMonotonic` deltas. The native unit is the one
///   `erlang:monotonic_time/0` uses on the originating VM; on Linux
///   it is typically nanoseconds but is **not guaranteed by OTP**:
///   the VM may choose a different resolution on other platforms.
///   Approximate the scale at recording time with
///   `erlang:convert_time_unit(1, second, native)` on the originating
///   VM, which OTP documents as an approximation
///   (`erlang:system_info(time_unit)` is not a valid query).
///   Conversion to a portable unit requires that annotation.
///   `delta_to_microseconds` and `delta_to_nanoseconds` both return
///   `None` for `NativeMonotonic`; the tool must resolve the unit
///   itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TimestampUnit {
    /// Microseconds. Used by `Timestamp::NowStyle`.
    Microsecond,
    /// Nanoseconds. Uncommon; may be used by custom recording setups.
    Nanosecond,
    /// Native VM monotonic time unit (what `erlang:monotonic_time/0`
    /// uses on the originating VM). Platform-specific and not
    /// resolvable from the trace file alone.
    NativeMonotonic,
}

impl TimestampUnit {
    /// Convert a delta value (in this unit) to microseconds.
    ///
    /// Returns `None` for `NativeMonotonic` because the native unit is
    /// platform-specific and cannot be resolved from the parse alone:
    /// the tool must supply it from a config flag or recording-time
    /// annotation.
    pub fn delta_to_microseconds(self, delta: i64) -> Option<i64> {
        match self {
            TimestampUnit::Microsecond => Some(delta),
            TimestampUnit::Nanosecond => Some(delta / 1_000),
            TimestampUnit::NativeMonotonic => None,
        }
    }

    /// Convert a delta value (in this unit) to nanoseconds.
    ///
    /// A microsecond delta whose nanosecond representation exceeds the
    /// `i64` range saturates at [`i64::MIN`] or [`i64::MAX`].
    ///
    /// Returns `None` for `NativeMonotonic` for the same reason as
    /// [`delta_to_microseconds`](Self::delta_to_microseconds).
    pub fn delta_to_nanoseconds(self, delta: i64) -> Option<i64> {
        match self {
            TimestampUnit::Microsecond => Some(delta.saturating_mul(1_000)),
            TimestampUnit::Nanosecond => Some(delta),
            TimestampUnit::NativeMonotonic => None,
        }
    }
}

/// Per-tag trace event payload, one variant per `erl_tracer:trace_tag()`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TraceEventKind {
    // -- send group --
    /// `{trace, Pid, send, Msg, To}` or the 6-element form
    /// `{trace, Pid, send, Msg, To, PamResult}` emitted when a
    /// `send`-flag match spec is active
    /// (`erlang:trace_pattern(send, MatchSpec, [])` enables the match
    /// spec; OTP's `send_to_tracer_nif_raw` puts `pam_result` as the
    /// 6th tuple element).
    Send {
        /// The message sent.
        message: Term,
        /// The recipient.
        to: SendTarget,
        /// PAM (pattern-match spec) result, present when a match spec
        /// is active on the `send` flag. `None` for the standard
        /// 5-element form; `Some(term)` for the 6-element form.
        pam_result: Option<Term>,
    },
    /// `{trace, Pid, send_to_non_existing_process, Msg, To}` or the
    /// 6-element form `{trace, Pid, send_to_non_existing_process, Msg, To,
    /// PamResult}`: the missing-process branch of the send tracer runs the
    /// same match-spec machinery as `send` and appends the result the same
    /// way (erts/emulator/beam/erl_trace.c).
    SendToNonExistingProcess {
        /// The message sent.
        message: Term,
        /// The target that no longer exists.
        to: SendTarget,
        /// PAM (pattern-match spec) result, present when a match spec
        /// is active on the `send` flag. `None` for the standard
        /// 5-element form; `Some(term)` for the 6-element form.
        pam_result: Option<Term>,
    },

    // -- receive group --
    /// `{trace, Pid, receive, Msg}` or the 5-element form
    /// `{trace, Pid, receive, Msg, Pam}` emitted when a
    /// `receive`-flag match spec is active.
    ///
    /// The `message` field carries a typed `ReceiveMessage` that
    /// distinguishes mailbox arrival, the after-N timeout-branch
    /// (5th-element PAM node == `clock_service` AND `Msg == timeout`),
    /// and the undiscriminated `timeout`-atom case from traces without
    /// the match-spec setup. See `ReceiveMessage` for the full
    /// discriminator logic.
    Receive {
        /// Typed receive classification. See `ReceiveMessage`.
        message: ReceiveMessage,
        /// Raw match-spec result, present when the wire carried an extra
        /// element after the message. Its meaning is capture-policy
        /// dependent: with the standard `[{message, '$1'}]` spec it is
        /// the sender node (or `clock_service` for the timeout branch);
        /// with any other spec it is whatever the match body returned.
        /// Keep the raw value; only interpret it when the capture
        /// policy that produced the trace is known.
        pam_result: Option<Term>,
    },

    // -- call group --
    /// `{trace, Pid, call, {M,F,Args}}` or with an extra value from a match
    /// spec `message` action.
    ///
    /// `mfa` carries the arity-only identity (module, function, arity count).
    /// `args` is `Some` when the trace flag captured the actual argument list;
    /// `None` when only the arity was recorded (the common case).
    Call {
        /// The module:function/arity identity.
        mfa: Mfa,
        /// Captured argument list, when the trace flag produced args rather
        /// than arity. `None` means the call was recorded in arity-only mode.
        args: Option<Vec<Term>>,
        /// Extra value from a match spec `message` action, if any.
        extra: Option<Term>,
    },
    /// `{trace, Pid, return_to, {M,F,A}}`. `None` when the MFA was
    /// the atom `undefined` (no function found at return PC: BIF
    /// returns, fun exits, NIF returns). Emitted by OTP's
    /// `erts_trace_return_to`.
    ReturnTo {
        /// The function being returned to. `None` when the return PC could
        /// not be resolved to a function (atom `undefined` on the wire).
        mfa: Option<Mfa>,
    },
    /// `{trace, Pid, return_from, {M,F,A}, ReturnValue}`.
    ReturnFrom {
        /// The function that returned (arity-only MFA).
        mfa: Mfa,
        /// The value returned.
        return_value: Term,
    },
    /// `{trace, Pid, exception_from, {M,F,A}, {Class, Value}}`.
    ExceptionFrom {
        /// The function that raised (arity-only MFA).
        mfa: Mfa,
        /// Exception class: `error`, `exit`, or `throw`.
        class: ExceptionClass,
        /// The exception value.
        value: Term,
    },

    // -- procs group --
    /// `{trace, ParentPid, spawn, ChildPid, {M,F,Args}}`.
    Spawn {
        /// The newly spawned process.
        child: Pid,
        /// The function the child was started with (arity-only identity).
        mfa: Mfa,
        /// Captured argument list when spawn was recorded with args form;
        /// `None` in arity form.
        args: Option<Vec<Term>>,
    },
    /// `{trace, ChildPid, spawned, ParentPid, {M,F,Args}}`.
    Spawned {
        /// The parent that spawned this process.
        parent: Pid,
        /// The function this process was started with (arity-only identity).
        mfa: Mfa,
        /// Captured argument list when spawned was recorded with args form;
        /// `None` in arity form.
        args: Option<Vec<Term>>,
    },
    /// `{trace, Pid, exit, Reason}`.
    Exit {
        /// The exit reason (any term).
        reason: Term,
    },
    /// `{trace, Pid, link, ToPid}` (procs context).
    Link {
        /// The pid that was linked.
        to: Pid,
    },
    /// `{trace, Pid, unlink, ToPid}` (procs context).
    Unlink {
        /// The pid that was unlinked.
        to: Pid,
    },
    /// `{trace, Pid, getting_linked, FromPid}`.
    GettingLinked {
        /// The pid that initiated the link.
        from: Pid,
    },
    /// `{trace, Pid, getting_unlinked, FromPid}`.
    GettingUnlinked {
        /// The pid that initiated the unlink.
        from: Pid,
    },
    /// `{trace, Pid, register, Name}`.
    Register {
        /// The name registered.
        name: Atom,
    },
    /// `{trace, Pid, unregister, Name}`.
    Unregister {
        /// The name unregistered.
        name: Atom,
    },

    // -- ports group --
    /// `{trace, Port, open, Pid, Driver}`.
    PortOpen {
        /// The pid that opened (or is connected to) this port.
        connected_pid: Pid,
        /// The driver name atom.
        driver: Atom,
    },
    /// `{trace, Port, closed, Reason}`.
    PortClosed {
        /// The reason the port was closed.
        reason: Term,
    },
    /// `{trace, Port, link, ToPid}` (port-tracee context: port linking
    /// to a pid).
    PortLink {
        /// The pid that was linked.
        to: Pid,
    },
    /// `{trace, Pid, link, ToPort}` (pid-tracee context: pid linking
    /// to a port).
    ///
    /// `link/1` in Erlang accepts both pids and ports. When a traced
    /// pid calls `link(Port)`, the emulator emits the `link` tag with
    /// the port as the target. The same OTP tag `link` fires regardless
    /// of target type; the target term shape is the discriminator.
    LinkPort {
        /// The port that was linked.
        to: Port,
    },
    /// `{trace, Port, unlink, ToPid}` (port-tracee context: port
    /// unlinking from a pid).
    PortUnlink {
        /// The pid that was unlinked.
        to: Pid,
    },
    /// `{trace, Pid, unlink, ToPort}` (pid-tracee context: pid
    /// unlinking from a port).
    ///
    /// Symmetric to [`LinkPort`](Self::LinkPort): same `unlink` tag,
    /// port-shaped target, pid-shaped tracee.
    UnlinkPort {
        /// The port that was unlinked.
        to: Port,
    },
    /// `{trace, Port, getting_linked, FromPid}` (port-tracee context:
    /// port notified of link).
    PortGettingLinked {
        /// The pid that initiated the link.
        from: Pid,
    },
    /// `{trace, Pid, getting_linked, FromPort}` (pid-tracee context:
    /// pid notified of link from port).
    ///
    /// When a port initiates a link to a traced pid, the pid receives
    /// a `getting_linked` event with the port as the `from` term.
    GettingLinkedPort {
        /// The port that initiated the link.
        from: Port,
    },
    /// `{trace, Port, getting_unlinked, FromPid}` (port-tracee
    /// context: port notified of unlink).
    PortGettingUnlinked {
        /// The pid that initiated the unlink.
        from: Pid,
    },
    /// `{trace, Pid, getting_unlinked, FromPort}` (pid-tracee context:
    /// pid notified of unlink from port).
    ///
    /// Symmetric to [`GettingLinkedPort`](Self::GettingLinkedPort):
    /// same `getting_unlinked` tag, port-shaped `from`, pid-shaped
    /// tracee.
    GettingUnlinkedPort {
        /// The port that initiated the unlink.
        from: Port,
    },

    // -- running_procs group --
    /// `{trace, Pid, in, MFA}`. `None` when MFA is integer 0 (port boundary).
    ProcIn {
        /// The function being scheduled in. `None` on a port boundary.
        mfa: Option<Mfa>,
    },
    /// `{trace, Pid, out, MFA}`.
    ProcOut {
        /// The function being scheduled out. `None` on a port boundary.
        mfa: Option<Mfa>,
    },
    /// `{trace, Pid, in_exiting, MFA}`.
    ProcInExiting {
        /// The function being scheduled in during exit.
        mfa: Option<Mfa>,
    },
    /// `{trace, Pid, out_exiting, MFA}`.
    ProcOutExiting {
        /// The function being scheduled out during exit.
        mfa: Option<Mfa>,
    },
    /// `{trace, Pid, out_exited, MFA}`.
    ProcOutExited {
        /// The function being scheduled out after exit.
        mfa: Option<Mfa>,
    },

    // -- running_ports group --
    /// `{trace, Port, in, Where}` where `Where` is a driver-callback
    /// atom or the integer 0 (`PortRunningWhat`); OTP never passes a
    /// port term here.
    PortIn {
        /// The driver callback that was scheduled in, or
        /// [`PortRunningWhat::Idle`] for plain scheduling.
        what: PortRunningWhat,
    },
    /// `{trace, Port, out, Where}` (same `Where` grammar as
    /// [`TraceEventKind::PortIn`]).
    PortOut {
        /// The driver callback that was scheduled out, or
        /// [`PortRunningWhat::Idle`] for plain scheduling.
        what: PortRunningWhat,
    },
    /// `{trace, Port, in_exiting, Where}` (same `Where` grammar as
    /// [`TraceEventKind::PortIn`]).
    PortInExiting {
        /// The driver callback scheduled in during exit, or
        /// [`PortRunningWhat::Idle`].
        what: PortRunningWhat,
    },
    /// `{trace, Port, out_exiting, Where}` (same `Where` grammar as
    /// [`TraceEventKind::PortIn`]).
    PortOutExiting {
        /// The driver callback scheduled out during exit, or
        /// [`PortRunningWhat::Idle`].
        what: PortRunningWhat,
    },
    /// `{trace, Port, out_exited, Where}` (same `Where` grammar as
    /// [`TraceEventKind::PortIn`]).
    PortOutExited {
        /// The driver callback scheduled out after exit, or
        /// [`PortRunningWhat::Idle`].
        what: PortRunningWhat,
    },

    // -- gc group --
    /// `{trace, Pid, gc_minor_start, GcInfo}`.
    GcMinorStart {
        /// Heap/stack accounting at the start of minor GC.
        info: GcInfo,
    },
    /// `{trace, Pid, gc_minor_end, GcInfo}`.
    GcMinorEnd {
        /// Heap/stack accounting at the end of minor GC.
        info: GcInfo,
    },
    /// `{trace, Pid, gc_major_start, GcInfo}`.
    GcMajorStart {
        /// Heap/stack accounting at the start of major GC.
        info: GcInfo,
    },
    /// `{trace, Pid, gc_major_end, GcInfo}`.
    GcMajorEnd {
        /// Heap/stack accounting at the end of major GC.
        info: GcInfo,
    },
    /// `{trace, Pid, gc_max_heap_size, GcInfo}`.
    ///
    /// Emitted when a process with `max_heap_size` set exceeds the
    /// limit during GC. Not enumerated in `erl_tracer:trace_tag()` but
    /// present in OTP since at least OTP 19. Requires both the
    /// `garbage_collection` trace flag and the `max_heap_size` process
    /// flag to be active.
    GcMaxHeapSize {
        /// Heap/stack accounting at the point the max heap size was reached.
        info: GcInfo,
    },
}

/// Typed classification of a `receive` trace event.
///
/// The generic `receive` tag fires when a message is **enqueued** in the
/// traced process's mailbox (`erts/emulator/beam/erl_proc_sig_queue.c`
/// `handle_message_enqueued_tracing` calls `trace_receive` as the queue
/// length increments) or when a `receive ... after N` timeout fires
/// (`erts/emulator/beam/emu/msg_instrs.tab` `timeout()` calls
/// `trace_receive` with `clock_service` and `timeout`). Matching a
/// message out of the mailbox is a separate interpreter instruction and
/// emits no trace event, so a received message here is *arrival*, not
/// confirmed consumption.
///
/// Without a discriminator the timeout branch is structurally
/// ambiguous with a real `Pid ! timeout` arrival when `Msg == timeout`.
///
/// A trace captured with a `receive`-flag match spec active carries
/// the match-spec result as an extra element after the message. The
/// standard capture spec `[{['$1','_','_'], [], [{message, '$1'}]}]`
/// returns the first match head element. The three-element head binds
/// `[Node, Sender, Msg]` (`lib/kernel/src/trace.erl` `recv/3`
/// examples), so with that spec the extra element is the sender's node
/// for arrivals, or the from-atom for runtime-originated events
/// (`clock_service` for the after-N timeout path). Any other capture
/// spec returns whatever its match body chose.
///
/// The reliable timeout discriminator is **both** conditions together:
/// `pam == atom("clock_service") AND Msg == atom("timeout")`.
/// `clock_service` is the ERTS-internal origin for the after-N timeout
/// path; it is distinct from any real node name. `Msg == timeout`
/// additionally rules out `clock_service`-originated time-offset
/// monitor messages, which carry a structured 5-tuple, not the bare
/// `timeout` atom.
///
/// This enum encodes the result of that three-way decode.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ReceiveMessage {
    /// A message arrived in the traced process's mailbox. This is
    /// queue arrival telemetry: whether a receive statement later
    /// matched the message is not observable from this event. When
    /// the wire carried a match-spec result whose node is not
    /// `clock_service`, the capture confirms a real sender rather
    /// than the timeout branch; with no match-spec result, arrival
    /// is unambiguous by construction for any message other than
    /// the literal `timeout` atom (the timeout branch always emits
    /// the atom `timeout`).
    Arrived(Term),

    /// The `receive ... after N` timeout branch fired. The wire
    /// shape carried a match-spec result of `atom("clock_service")`
    /// AND `Msg == atom("timeout")`. Both conditions together
    /// uniquely identify ERTS's after-N timeout path. No message
    /// arrived in the mailbox.
    TimeoutBranch,

    /// Wire shape was `{trace, Pid, 'receive', timeout}` with no
    /// match-spec result. Fundamentally ambiguous: either a real
    /// `Pid ! timeout` arrival under a trace captured without the
    /// match-spec setup, or an after-N timeout branch. Caller
    /// applies policy (count separately, treat as timeout).
    UndiscriminatedTimeoutAtom,
}

/// Target of a `send` or `send_to_non_existing_process` event.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SendTarget {
    /// A process, identified by pid. Liveness is not encoded here:
    /// the same target shape appears in `send_to_non_existing_process`
    /// events, where the target no longer exists.
    Pid(Pid),
    /// A port.
    Port(Port),
    /// A registered name on the local node.
    RegisteredName(Atom),
    /// A registered name on a remote node (`{Name, Node}` shape).
    RegisteredOnNode {
        /// The registered name.
        name: Atom,
        /// The node the name is registered on.
        node: NodeName,
    },
    /// A process alias (OTP 24+). `erlang:alias/0` returns a
    /// reference; sending to a reference sends to the alias target
    /// process. The alias target is a reference per the
    /// `erlang:alias/0` spec.
    Alias(erly_symbols::Ref),
}

/// What a port was running when the `in`/`out` event fired.
///
/// OTP emits an atom (driver-callback name) for specific
/// driver-callback transitions (`open`, `flush`, `sp->port_op`), or
/// integer 0 for normal port scheduling emitted by
/// `trace_sched_ports`. No OTP call site ever passes a port term as
/// the `where` argument.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PortRunningWhat {
    /// A driver-callback atom (e.g. `open`, `command`, `flush`).
    /// Emitted for specific driver-callback transitions.
    Callback(Atom),
    /// Normal port scheduling with no specific driver callback (integer
    /// 0 on the wire). Emitted by `trace_sched_ports` for the common
    /// in/out path.
    Idle,
}

/// Exception class from `exception_from`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ExceptionClass {
    /// An `error` exception.
    Error,
    /// An `exit` exception.
    Exit,
    /// A `throw` exception.
    Throw,
    /// An unrecognised exception class atom.
    Other(Atom),
}

/// Heap/stack accounting from `gc_*` events.
///
/// Fields are lifted from the proplist emitted by
/// `erts_process_gc_info`. All sizes are in heap words unless
/// otherwise noted. OTP's emitter writes each proplist key once; if
/// a repeated key ever appears, the typed field records the last
/// *valid numeric* occurrence, and a repeated key with a
/// non-integer value still lands in `extra` alongside unknown keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GcInfo {
    /// Current (young) heap size in words (`heap_size`).
    pub heap_size: Option<u64>,
    /// Old-generation heap size in words (`old_heap_size`).
    pub old_heap_size: Option<u64>,
    /// Stack size in words (`stack_size`).
    pub stack_size: Option<u64>,
    /// High-water-mark size in words: recently allocated data that
    /// survived the last minor GC (`recent_size`).
    pub recent_size: Option<u64>,
    /// Message-buffer (mbuf) size in words (`mbuf_size`).
    pub mbuf_size: Option<u64>,
    /// Binary virtual heap used in words (`bin_vheap_size`). Tracks
    /// `MSO(p).overhead`: total off-heap binary bytes referenced by
    /// this process, in words.
    pub bin_vheap_size: Option<u64>,
    /// Allocated (young) heap block capacity in words
    /// (`heap_block_size`). The total allocated size of the young heap
    /// slab, as distinct from `heap_size` which is the used portion.
    pub heap_block_size: Option<u64>,
    /// Allocated old-generation heap block capacity in words
    /// (`old_heap_block_size`). The total allocated size of the old
    /// heap slab. Together with `heap_block_size` and `mbuf_size` this
    /// gives `total_heap_size`.
    pub old_heap_block_size: Option<u64>,
    /// Binary virtual heap limit in words (`bin_vheap_block_size`).
    /// The threshold at which ERTS triggers a minor GC to reclaim
    /// off-heap binary references.
    pub bin_vheap_block_size: Option<u64>,
    /// Old-generation binary virtual heap used in words
    /// (`bin_old_vheap_size`). Off-heap binary bytes referenced by the
    /// old heap.
    pub bin_old_vheap_size: Option<u64>,
    /// Old-generation binary virtual heap limit in words
    /// (`bin_old_vheap_block_size`). Threshold for triggering a major
    /// GC to reclaim old off-heap binary references.
    pub bin_old_vheap_block_size: Option<u64>,
    /// Heap words needed (for `gc_minor_start` / `gc_major_start`) or
    /// heap words reclaimed (for `gc_minor_end` / `gc_major_end`).
    ///
    /// OTP populates `am_wordsize` with the `trace_gc()` `size`
    /// parameter, which is `need` at GC-start call sites and
    /// `reclaimed_now` at GC-end call sites. This is a heap-word
    /// count, NOT the machine word size in bytes. Present since
    /// OTP 22.
    pub wordsize: Option<u32>,
    /// Property-list entries not lifted into typed fields. Order
    /// preserved.
    pub extra: Vec<(Atom, Term)>,
}

/// Sequential trace label.
///
/// The label is an arbitrary term that identifies all events belonging
/// to the same sequential trace (`lib/kernel/src/seq_trace.erl`
/// `set_token(label, ...)`; the small-signed-integer restriction
/// applied only to pre-OTP-21 nodes, and the setter stores the
/// original term). Decoding keeps the term as it appeared on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SeqLabel(pub Term);

/// Body of a sequential trace event.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SeqTraceInfo {
    /// `{send, Serial, From, To, Msg}`.
    Send {
        /// The send/receive serial pair.
        serial: SeqSerial,
        /// The sending endpoint.
        from: SeqEndpoint,
        /// The receiving endpoint.
        to: SeqEndpoint,
        /// The message.
        message: Term,
    },
    /// `{receive, Serial, From, To, Msg}`.
    Receive {
        /// The send/receive serial pair.
        serial: SeqSerial,
        /// The sending endpoint.
        from: SeqEndpoint,
        /// The receiving endpoint.
        to: SeqEndpoint,
        /// The message.
        message: Term,
    },
    /// `{print, Serial, From, _, Info}`. The fourth element is unused per `dbg.erl`.
    Print {
        /// The serial pair.
        serial: SeqSerial,
        /// The printing endpoint.
        from: SeqEndpoint,
        /// The info term.
        info: Term,
    },
}

/// `{PreviousSerial, ThisSerial}`: the seq_trace serial pair.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SeqSerial {
    /// The previous (incoming) serial.
    pub previous: u64,
    /// The current (outgoing) serial.
    pub current: u64,
}

/// A seq_trace From/To endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SeqEndpoint {
    /// A process.
    Pid(Pid),
    /// A port.
    Port(Port),
    /// A node name, as a bare atom.
    ///
    /// The sequential endpoint grammar treats a bare atom as a node
    /// name (`lib/kernel/src/seq_trace.erl`: "a node name represented
    /// as an atom"): the distributed send and receive emitters forward
    /// the distribution sysname here. The atom is kept verbatim --
    /// short-name nodes carry no `@host` part -- rather than forced
    /// through a strict node-name grammar.
    Node(Atom),
    /// A registered name on a remote node (`{Name, Node}` shape).
    RegisteredOnNode {
        /// The registered name.
        name: Atom,
        /// The node.
        node: NodeName,
    },
}

// -- Display impls --

/// Writes a label per variant. The process and port contexts of the
/// shared `link`/`unlink`/`getting_linked`/`getting_unlinked` wire
/// tags get context-qualified labels here (`port_link`, `link_port`,
/// ...): OTP's tracer emits the same tag for both contexts
/// (`erts/preloaded/src/erl_tracer.erl`), and the typed variants are
/// the discriminator, so Display keeps the two contexts distinguishable
/// rather than collapsing them onto the wire tag.
impl fmt::Display for TraceEventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Send { .. } => f.write_str("send"),
            Self::SendToNonExistingProcess { .. } => f.write_str("send_to_non_existing_process"),
            Self::Receive { .. } => f.write_str("receive"),
            Self::Call { .. } => f.write_str("call"),
            Self::ReturnTo { .. } => f.write_str("return_to"),
            Self::ReturnFrom { .. } => f.write_str("return_from"),
            Self::ExceptionFrom { .. } => f.write_str("exception_from"),
            Self::Spawn { .. } => f.write_str("spawn"),
            Self::Spawned { .. } => f.write_str("spawned"),
            Self::Exit { .. } => f.write_str("exit"),
            Self::Link { .. } => f.write_str("link"),
            Self::Unlink { .. } => f.write_str("unlink"),
            Self::GettingLinked { .. } => f.write_str("getting_linked"),
            Self::GettingUnlinked { .. } => f.write_str("getting_unlinked"),
            Self::Register { .. } => f.write_str("register"),
            Self::Unregister { .. } => f.write_str("unregister"),
            Self::PortOpen { .. } => f.write_str("open"),
            Self::PortClosed { .. } => f.write_str("closed"),
            Self::PortLink { .. } => f.write_str("port_link"),
            Self::LinkPort { .. } => f.write_str("link_port"),
            Self::PortUnlink { .. } => f.write_str("port_unlink"),
            Self::UnlinkPort { .. } => f.write_str("unlink_port"),
            Self::PortGettingLinked { .. } => f.write_str("port_getting_linked"),
            Self::GettingLinkedPort { .. } => f.write_str("getting_linked_port"),
            Self::PortGettingUnlinked { .. } => f.write_str("port_getting_unlinked"),
            Self::GettingUnlinkedPort { .. } => f.write_str("getting_unlinked_port"),
            Self::ProcIn { .. } => f.write_str("in"),
            Self::ProcOut { .. } => f.write_str("out"),
            Self::ProcInExiting { .. } => f.write_str("in_exiting"),
            Self::ProcOutExiting { .. } => f.write_str("out_exiting"),
            Self::ProcOutExited { .. } => f.write_str("out_exited"),
            Self::PortIn { .. } => f.write_str("in"),
            Self::PortOut { .. } => f.write_str("out"),
            Self::PortInExiting { .. } => f.write_str("in_exiting"),
            Self::PortOutExiting { .. } => f.write_str("out_exiting"),
            Self::PortOutExited { .. } => f.write_str("out_exited"),
            Self::GcMinorStart { .. } => f.write_str("gc_minor_start"),
            Self::GcMinorEnd { .. } => f.write_str("gc_minor_end"),
            Self::GcMajorStart { .. } => f.write_str("gc_major_start"),
            Self::GcMajorEnd { .. } => f.write_str("gc_major_end"),
            Self::GcMaxHeapSize { .. } => f.write_str("gc_max_heap_size"),
        }
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NowStyle {
                mega_seconds,
                seconds,
                micro_seconds,
            } => {
                // The parser accepts the full u32 range; mega_seconds at
                // u32::MAX scales to ~4.29e21 us, which overflows u64
                // (~1.84e19). Compute the intermediate in u128 so no
                // accepted u32 input overflows.
                let total_us: u128 = (*mega_seconds as u128) * 1_000_000_000_000
                    + (*seconds as u128) * 1_000_000
                    + (*micro_seconds as u128);
                let secs = total_us / 1_000_000;
                let frac = total_us % 1_000_000;
                write!(f, "{secs}.{frac:06}")
            }
            Self::Monotonic(v) => write!(f, "mono({v})"),
            Self::StrictMonotonic { monotonic, unique } => {
                write!(f, "strict_mono({monotonic}, {unique})")
            }
        }
    }
}

impl fmt::Display for Tracee {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pid(pid) => write!(f, "{pid}"),
            Self::Port(port) => write!(f, "{port}"),
        }
    }
}

impl fmt::Display for ExceptionClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => f.write_str("error"),
            Self::Exit => f.write_str("exit"),
            Self::Throw => f.write_str("throw"),
            Self::Other(atom) => write!(f, "{atom}"),
        }
    }
}

impl fmt::Display for SendTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pid(pid) => write!(f, "{pid}"),
            Self::Port(port) => write!(f, "{port}"),
            Self::RegisteredName(name) => write!(f, "{name}"),
            Self::RegisteredOnNode { name, node } => write!(f, "{name}@{node}"),
            Self::Alias(r) => write!(f, "alias({r})"),
        }
    }
}
