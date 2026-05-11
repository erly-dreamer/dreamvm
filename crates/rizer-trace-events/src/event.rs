//! Decoded trace event types.

use rizer_etf::Term;
use rizer_symbols::{Atom, NodeName, Pid, Port};

/// A decoded trace event.
#[derive(Debug, Clone)]
pub enum TraceEvent {
    /// A normal `{trace, ...}` or `{trace_ts, ...}` message.
    Trace(TraceMessage),
    /// A drop notification. Count of dropped messages.
    Drop(u32),
    /// A `{seq_trace, ...}` message.
    SeqTrace(SeqTraceMessage),
}

/// A normal `{trace, ...}` or `{trace_ts, ...}` message.
#[derive(Debug, Clone)]
pub struct TraceMessage {
    /// The process or port that was traced.
    pub tracee: Tracee,
    /// `Some` when the original tuple was `trace_ts`; `None` for `trace`.
    pub timestamp: Option<Timestamp>,
    /// The per-tag payload.
    pub event: TraceEventKind,
}

/// A `{seq_trace, Label, SeqInfo}` or `{seq_trace, Label, SeqInfo, Timestamp}`.
#[derive(Debug, Clone)]
pub struct SeqTraceMessage {
    /// The sequential trace label.
    pub label: SeqLabel,
    /// `Some` when the original tuple carried a timestamp.
    pub timestamp: Option<Timestamp>,
    /// The sequential trace info payload.
    pub info: SeqTraceInfo,
}

/// Either a process pid or a port.
#[derive(Debug, Clone)]
pub enum Tracee {
    /// A process.
    Pid(Pid),
    /// A port.
    Port(Port),
}

/// A timestamp as it appeared on the wire.
#[derive(Debug, Clone)]
pub enum Timestamp {
    /// `{MegaSec, Sec, MicroSec}` -- emitted under the `timestamp` flag.
    NowStyle {
        /// Mega-seconds component of `erlang:now()`.
        mega_seconds: u32,
        /// Seconds component.
        seconds: u32,
        /// Micro-seconds component.
        micro_seconds: u32,
    },
    /// Native-monotonic integer -- emitted under the `monotonic_timestamp` flag.
    Monotonic(i64),
    /// `{MonotonicTime, UniqueInteger}` -- emitted under the
    /// `strict_monotonic_timestamp` flag.
    StrictMonotonic {
        /// Native monotonic time value.
        monotonic: i64,
        /// Strictly monotonic unique integer.
        unique: i64,
    },
}

/// Per-tag trace event payload, one variant per `erl_tracer:trace_tag()`.
#[derive(Debug, Clone)]
pub enum TraceEventKind {
    // -- send group --
    /// `{trace, Pid, send, Msg, To}`.
    Send {
        /// The message sent.
        message: Term,
        /// The recipient.
        to: SendTarget,
    },
    /// `{trace, Pid, send_to_non_existing_process, Msg, To}`.
    SendToNonExistingProcess {
        /// The message sent.
        message: Term,
        /// The target that no longer exists.
        to: SendTarget,
    },

    // -- receive group --
    /// `{trace, Pid, receive, Msg}`.
    ///
    /// **Note:** ERTS emits this event in two distinct cases that
    /// are structurally indistinguishable at this layer:
    ///
    /// 1. A real message was matched and consumed from the mailbox
    ///    (`message` is the consumed term).
    /// 2. A `receive ... after N -> ... end` expression took its
    ///    timeout branch (no message consumed). `message` is the
    ///    literal atom `timeout` per
    ///    `erts/emulator/beam/emu/msg_instrs.tab:276`
    ///    (`trace_receive(c_p, am_clock_service, am_timeout)`).
    ///
    /// A sender writing the literal `timeout` atom (`Pid ! timeout`
    /// followed by `receive timeout -> ... end`) is byte-identical
    /// to the timeout-branch case in the standard event tuple. The
    /// `am_clock_service` discriminator is only available to match
    /// specs via `c_from`, not in the user-facing tuple.
    ///
    /// Consumers needing to distinguish the two cases either install
    /// a `c_from`-aware match spec at trace setup, or accept the
    /// false-positive risk for the literal-`timeout`-atom case
    /// (rare in real protocols).
    ///
    /// See `docs/upstream-issues.md` for the upstream analysis.
    Receive {
        /// The message received from the mailbox, OR the literal
        /// atom `timeout` for a `receive ... after N` timeout
        /// branch. See the variant doc-comment for disambiguation.
        message: Term,
    },

    // -- call group --
    /// `{trace, Pid, call, {M,F,Args}}` or with an extra value from a match
    /// spec `message` action.
    Call {
        /// The module:function(args) called.
        mfa: Mfa,
        /// Extra value from a match spec `message` action, if any.
        extra: Option<Term>,
    },
    /// `{trace, Pid, return_to, {M,F,A}}`. `None` when the MFA was integer 0
    /// (port boundary).
    ReturnTo {
        /// The function being returned to. `None` on a port boundary.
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
        /// The function the child was started with.
        mfa: Mfa,
    },
    /// `{trace, ChildPid, spawned, ParentPid, {M,F,Args}}`.
    Spawned {
        /// The parent that spawned this process.
        parent: Pid,
        /// The function this process was started with.
        mfa: Mfa,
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
    /// `{trace, Port, link, ToPid}` (ports context).
    PortLink {
        /// The pid that was linked.
        to: Pid,
    },
    /// `{trace, Port, unlink, ToPid}` (ports context).
    PortUnlink {
        /// The pid that was unlinked.
        to: Pid,
    },
    /// `{trace, Port, getting_linked, FromPid}` (ports context).
    PortGettingLinked {
        /// The pid that initiated the link.
        from: Pid,
    },
    /// `{trace, Port, getting_unlinked, FromPid}` (ports context).
    PortGettingUnlinked {
        /// The pid that initiated the unlink.
        from: Pid,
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
    /// `{trace, Port, in, AtomOrPort}`.
    PortIn {
        /// The driver callback or port that was scheduled in.
        what: PortRunningWhat,
    },
    /// `{trace, Port, out, AtomOrPort}`.
    PortOut {
        /// The driver callback or port that was scheduled out.
        what: PortRunningWhat,
    },
    /// `{trace, Port, in_exiting, AtomOrPort}`.
    PortInExiting {
        /// The driver callback or port during exit scheduling-in.
        what: PortRunningWhat,
    },
    /// `{trace, Port, out_exiting, AtomOrPort}`.
    PortOutExiting {
        /// The driver callback or port during exit scheduling-out.
        what: PortRunningWhat,
    },
    /// `{trace, Port, out_exited, AtomOrPort}`.
    PortOutExited {
        /// The driver callback or port after exit scheduling-out.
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
}

/// `M:F/A` (arity-only) or `M:F(Args)` (call group).
#[derive(Debug, Clone)]
pub struct Mfa {
    /// The module atom.
    pub module: Atom,
    /// The function atom.
    pub function: Atom,
    /// Arity integer or argument list, depending on the trace tag.
    pub arity_or_args: MfaArgs,
}

/// Arity-only or args-list form of the MFA.
#[derive(Debug, Clone)]
pub enum MfaArgs {
    /// Arity-only form: the integer arity of the function.
    Arity(u32),
    /// Args form: the argument list as the emulator emitted it.
    Args(Vec<Term>),
}

/// Target of a `send` or `send_to_non_existing_process` event.
#[derive(Debug, Clone)]
pub enum SendTarget {
    /// A live process.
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
}

/// What a port was running when the `in`/`out` event fired.
#[derive(Debug, Clone)]
pub enum PortRunningWhat {
    /// A driver-callback atom (e.g. `command`, `output`).
    Callback(Atom),
    /// Another port reference.
    Port(Port),
}

/// Exception class from `exception_from`.
#[derive(Debug, Clone)]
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
#[derive(Debug, Clone)]
pub struct GcInfo {
    /// Current heap size in words.
    pub heap_size: Option<u64>,
    /// Old-generation heap size in words.
    pub old_heap_size: Option<u64>,
    /// Stack size in words.
    pub stack_size: Option<u64>,
    /// Recently allocated data size in words.
    pub recent_size: Option<u64>,
    /// Mbufs (message buffer) size in words.
    pub mbuf_size: Option<u64>,
    /// Word size in bytes (present in OTP 26+ GC traces).
    pub wordsize: Option<u32>,
    /// Property-list entries not lifted into typed fields. Order preserved.
    pub extra: Vec<(Atom, Term)>,
}

/// Sequential trace label.
pub struct SeqLabel(pub i64);

impl std::fmt::Debug for SeqLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SeqLabel({})", self.0)
    }
}

impl Clone for SeqLabel {
    fn clone(&self) -> Self {
        SeqLabel(self.0)
    }
}

/// Body of a sequential trace event.
#[derive(Debug, Clone)]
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

/// `{PreviousSerial, ThisSerial}` -- the seq_trace serial pair.
#[derive(Debug, Clone)]
pub struct SeqSerial {
    /// The previous (incoming) serial.
    pub previous: u64,
    /// The current (outgoing) serial.
    pub current: u64,
}

/// A seq_trace From/To endpoint.
#[derive(Debug, Clone)]
pub enum SeqEndpoint {
    /// A process.
    Pid(Pid),
    /// A port.
    Port(Port),
    /// A registered name on the local node.
    RegisteredName(Atom),
    /// A registered name on a remote node (`{Name, Node}` shape).
    RegisteredOnNode {
        /// The registered name.
        name: Atom,
        /// The node.
        node: NodeName,
    },
}
