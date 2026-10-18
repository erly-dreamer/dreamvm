//! Trace and system-task reply recipes and their term-build plans.

use super::*;

/// Destination-built reply for one completed or failed system task.
///
/// The opaque request identifier remains an immutable owner until the
/// requester's scheduler installs the complete `{Tag, Id, Result}` tuple in
/// that requester's process heap. The recipe carries no resident word and can
/// be restored intact while holder inventory or root scratch is unavailable.
#[doc(hidden)]
#[must_use = "a system-task reply recipe must prepare, stage, or retire"]
#[derive(Debug)]
pub(super) enum ResidentSystemTaskReplyResult {
    SystemTask(bool),
    SuspensionTag(erly_symbols::Atom),
    ProcessFlag {
        reference: dreamvm_term::Ref,
        previous: Option<usize>,
    },
}

/// Canonical retained role for system-task or asynchronous suspension replies.
#[doc(hidden)]
#[must_use = "a caller reply recipe must prepare, stage, or retire"]
pub enum ResidentSystemTaskReplyRecipe {
    SystemTask {
        request_id: OwnedTerm,
        tag: erly_symbols::Atom,
        result: bool,
    },
    SuspensionTag {
        request_id: OwnedTerm,
        status: erly_symbols::Atom,
    },
    ProcessFlag {
        reference: dreamvm_term::Ref,
        previous: Option<usize>,
        inputs: Option<std::sync::Arc<dreamvm_term::OwnedTermCohort>>,
    },
}

/// Destination-built selected call-trace event.
///
/// The recipe retains portable identities and exact canonical owned argument
/// and result roles. The tracer builds `{trace, Tracee, call, {M, F, ArgsOrArity}}`
/// with the optional match-spec result after reserving the exact inbox route.
/// Source process words and execution coordinates never cross that boundary.
#[doc(hidden)]
#[must_use = "a call-trace recipe must prepare, stage, or retire"]
pub struct ResidentCallTraceRecipe {
    tracee: ResidentTraceIdentity,
    pub(super) timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    kind: ResidentCallTraceRecipeKind,
}

#[derive(Clone, Debug)]
pub(super) enum ResidentTraceIdentity {
    Process(dreamvm_term::Pid),
    Port(dreamvm_term::Port),
}

impl ResidentTraceIdentity {
    fn into_process(self) -> dreamvm_term::Pid {
        match self {
            Self::Process(pid) => pid,
            Self::Port(_) => unreachable!("process trace constructors retain process identities"),
        }
    }
}

impl ResidentTracePortParts {
    /// Complete the scalar clock while retaining the exact original Port roles.
    #[doc(hidden)]
    pub fn select_port_timestamp(
        &mut self,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) {
        match self {
            Self::PortSchedule {
                timestamp: original,
                ..
            }
            | Self::PortSendMessage {
                timestamp: original,
                ..
            }
            | Self::PortSendConnected {
                timestamp: original,
                ..
            }
            | Self::PortSendClosed {
                timestamp: original,
                ..
            }
            | Self::PortProcessEvent {
                timestamp: original,
                ..
            }
            | Self::PortNameEvent {
                timestamp: original,
                ..
            }
            | Self::PortOpen {
                timestamp: original,
                ..
            }
            | Self::PortClosed {
                timestamp: original,
                ..
            }
            | Self::PortReceive {
                timestamp: original,
                ..
            } => *original = timestamp,
            _ => unreachable!("clock completion retains a genuine Port recipe"),
        }
    }
}

/// Frozen OTP GC information, captured on one side of the collection.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ResidentGcTraceInfo {
    pub values: [usize; 12],
}

impl ResidentGcTraceInfo {
    pub const KEYS: [&'static str; 12] = [
        "wordsize",
        "old_heap_block_size",
        "heap_block_size",
        "mbuf_size",
        "recent_size",
        "stack_size",
        "old_heap_size",
        "heap_size",
        "bin_vheap_size",
        "bin_vheap_block_size",
        "bin_old_vheap_size",
        "bin_old_vheap_block_size",
    ];
}

/// Exact collection trace edge, including a refused prospective allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentGcTraceOperation {
    MinorStart,
    MinorEnd,
    MajorStart,
    MajorEnd,
    MaxHeapSize,
}

impl ResidentGcTraceOperation {
    #[must_use]
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::MinorStart => "gc_minor_start",
            Self::MinorEnd => "gc_minor_end",
            Self::MajorStart => "gc_major_start",
            Self::MajorEnd => "gc_major_end",
            Self::MaxHeapSize => "gc_max_heap_size",
        }
    }

    #[must_use]
    pub fn fields(
        self,
        info: ResidentGcTraceInfo,
    ) -> impl DoubleEndedIterator<Item = (&'static str, usize)> + ExactSizeIterator {
        ResidentGcTraceInfo::KEYS
            .into_iter()
            .zip(info.values)
            .skip(usize::from(self == Self::MaxHeapSize))
    }
}

/// One OTP process relationship event observed at its ordered publication.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum ResidentRelationshipTraceOperation {
    Link,
    Unlink,
    GettingLinked,
    GettingUnlinked,
}

impl ResidentRelationshipTraceOperation {
    #[must_use]
    pub fn atom_name(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Unlink => "unlink",
            Self::GettingLinked => "getting_linked",
            Self::GettingUnlinked => "getting_unlinked",
        }
    }
}

/// An admitted relationship identity or the exact authored lexical argument.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentRelationshipTraceTarget {
    Pid(dreamvm_term::Pid),
    Owned(OwnedTerm),
}

/// Exact scheduler observation at a Port callback boundary.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum ResidentPortScheduleWhere {
    /// Immediate driver callback or driver start/flush operation.
    Operation(erly_symbols::Atom),
    /// The actual queued Port task execution boundary (`0` in OTP).
    Queued,
}

#[derive(Debug)]
pub(super) enum ResidentCallTraceRecipeKind {
    PortSchedule {
        operation: erly_symbols::Atom,
        location: ResidentPortScheduleWhere,
    },
    PortSendMessage {
        receiver: dreamvm_term::Pid,
        message: OwnedTerm,
        recipient_exists: bool,
    },
    PortSendConnected {
        receiver: dreamvm_term::Pid,
    },
    PortSendClosed {
        receiver: dreamvm_term::Pid,
    },
    PortProcessEvent {
        operation: erly_symbols::Atom,
        peer: dreamvm_term::Pid,
    },
    PortNameEvent {
        operation: erly_symbols::Atom,
        name: erly_symbols::Atom,
    },
    PortOpen {
        owner: dreamvm_term::Pid,
        driver_name: erly_symbols::Atom,
    },
    PortClosed {
        reason: OwnedTerm,
    },
    PortReceive {
        message: OwnedTerm,
    },

    Spawn {
        spawned: bool,
        child: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: OwnedTerm,
    },
    GarbageCollection {
        operation: ResidentGcTraceOperation,
        info: ResidentGcTraceInfo,
    },
    Schedule {
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: Option<u32>,
    },
    Call {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        arguments: Option<OwnedTerm>,
        result: Option<OwnedTerm>,
    },
    Return {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        value: Option<OwnedTerm>,
    },
    ExceptionFrom {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        class: dreamvm_error::Class,
        value: OwnedTerm,
    },
    Name {
        name: erly_symbols::Atom,
        registered: bool,
    },
    Relationship {
        operation: ResidentRelationshipTraceOperation,
        target: ResidentRelationshipTraceTarget,
    },
}

#[derive(Clone, Debug)]
pub(super) enum ResidentCallTraceShape {
    PortSchedule {
        operation: erly_symbols::Atom,
        location: ResidentPortScheduleWhere,
    },
    PortSendMessage {
        receiver: dreamvm_term::Pid,
        recipient_exists: bool,
    },
    PortSendConnected {
        receiver: dreamvm_term::Pid,
    },
    PortSendClosed {
        receiver: dreamvm_term::Pid,
    },
    PortProcessEvent {
        operation: erly_symbols::Atom,
        peer: dreamvm_term::Pid,
    },
    PortNameEvent {
        operation: erly_symbols::Atom,
        name: erly_symbols::Atom,
    },
    PortOpen {
        owner: dreamvm_term::Pid,
        driver_name: erly_symbols::Atom,
    },
    PortClosed,
    PortReceive,

    Spawn {
        spawned: bool,
        child: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
    },
    GarbageCollection {
        operation: ResidentGcTraceOperation,
        info: ResidentGcTraceInfo,
    },
    Schedule {
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: Option<u32>,
    },
    Call {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        arguments: bool,
        result: bool,
    },
    Return {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        value: bool,
    },
    ExceptionFrom {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        class: dreamvm_error::Class,
    },
    Name {
        name: erly_symbols::Atom,
        registered: bool,
    },
    Relationship {
        operation: ResidentRelationshipTraceOperation,
        target: Option<dreamvm_term::Pid>,
    },
}

/// Destination-built selected `exception_from` event.
///
/// The arbitrary exception value stays an immutable named owner until the
/// exact tracer scheduler installs `{trace, Tracee, exception_from, MFA,
/// {Class, Value}}` in the destination heap. The recipe carries no source
/// process word or executable authority.
#[doc(hidden)]
#[must_use = "an exception-from recipe must prepare, stage, or retire"]
pub struct ResidentExceptionFromTraceRecipe {
    inner: ResidentCallTraceRecipe,
}

/// Rootless authored target reported by one selected ordinary send event.
///
/// This is the exact source-level destination shape observed by OTP's ordinary
/// send tracing. It deliberately stays distinct from the resolved receiver
/// used by sequential tracing: a registered name is authored as an atom or
/// `{Name, Node}` while its successful sequential SEND event names the
/// resolved process or port.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSendTraceTarget {
    Pid(dreamvm_term::Pid),
    /// Any authored BEAM reference identity, including one projected from a
    /// MagicRef without retaining its payload.
    Alias(dreamvm_term::Ref),
    Port(dreamvm_term::Port),
    Registered(erly_symbols::Atom),
    RegisteredAtNode {
        name: erly_symbols::Atom,
        node: erly_symbols::Atom,
    },
}

/// Rootless resolved receiver reported by one selected sequential SEND event.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSeqTraceSendReceiver {
    Pid(dreamvm_term::Pid),
    /// Distributed spawn sends its synthetic request or reply to a node.
    Node(erly_symbols::Atom),
    /// Any resolved BEAM reference identity, including a MagicRef identity.
    Alias(dreamvm_term::Ref),
    Port(dreamvm_term::Port),
    RegisteredAtNode {
        name: erly_symbols::Atom,
        node: erly_symbols::Atom,
    },
}

/// OTP operation selected by the target-liveness observation made before one
/// ordinary send event is published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSendTraceOperation {
    Send,
    SendToNonExistingProcess,
    Receive,
}

/// Destination-built ordinary selected send trace.
#[doc(hidden)]
#[must_use = "a send-trace recipe must prepare, stage, or retire"]
pub struct ResidentSendTraceRecipe {
    message: OwnedTerm,
    match_spec_result: Option<OwnedTerm>,
    tracee: dreamvm_term::Pid,
    target: ResidentSendTraceRecipeTarget,
    operation: ResidentSendTraceOperation,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

pub(super) type ResidentSendTracePreparedParts = (
    Vec<OwnedTerm>,
    PreparedTermBuildPlan,
    dreamvm_term::Pid,
    Option<ResidentSendTraceTarget>,
    ResidentSendTraceOperation,
    dreamvm_trace::message::TraceTimestampSnapshot,
);

impl ResidentSendTraceRecipe {
    /// The exact source process used for built-in tracer self suppression.
    pub fn tracee(&self) -> &dreamvm_term::Pid {
        &self.tracee
    }
}

/// Exact move-only parts of a selected trace event for an IP tracer port.
///
/// The port encoder receives canonical identities and scalar observations,
/// while arbitrary message, target, and exception values remain named owned
/// sources. No process word or destination heap authority crosses this seam.
#[doc(hidden)]
#[must_use = "port trace parts must encode, publish, or retire"]
pub enum ResidentTracePortParts {
    /// `{trace, Port, in | out, Where}` with an optional timestamp.
    PortSchedule {
        tracee: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        location: ResidentPortScheduleWhere,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, send, Message, Receiver}` with the exact authored message.
    PortSendMessage {
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
        recipient_exists: bool,
    },
    /// `{trace, Port, send, {Port, connected}, Receiver}` with an optional timestamp.
    PortSendConnected {
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, send, closed, Receiver}` with an optional timestamp.
    PortSendClosed {
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, Operation, Peer}` for an exact process relationship.
    PortProcessEvent {
        tracee: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        peer: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, Operation, Name}` for exact registration metadata.
    PortNameEvent {
        tracee: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        name: erly_symbols::Atom,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, open, Owner, DriverAtom}` with an optional timestamp.
    PortOpen {
        tracee: dreamvm_term::Port,
        owner: dreamvm_term::Pid,
        driver_name: erly_symbols::Atom,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Port, closed, Reason}` with the exact original reason source.
    PortClosed {
        tracee: dreamvm_term::Port,
        reason: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    PortReceive {
        tracee: dreamvm_term::Port,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },

    /// `{trace, Parent, spawn, Child, {Module, Function, Arguments}}`.
    Spawn {
        spawned: bool,
        tracee: dreamvm_term::Pid,
        child: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// Frozen GC event and its physical heap counters.
    GarbageCollection {
        tracee: dreamvm_term::Pid,
        operation: ResidentGcTraceOperation,
        info: ResidentGcTraceInfo,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// Exact scheduler event with its canonical current MFA, or zero.
    Schedule {
        tracee: dreamvm_term::Pid,
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: Option<u32>,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, link | unlink | getting_linked | getting_unlinked, Target}`.
    Relationship {
        tracee: dreamvm_term::Pid,
        operation: ResidentRelationshipTraceOperation,
        target: ResidentRelationshipTraceTarget,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, register | unregister, Name}` and its timestamped form.
    Name {
        tracee: dreamvm_term::Pid,
        name: erly_symbols::Atom,
        registered: bool,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, exit, Reason}` and its timestamped form.
    Exit {
        tracee: dreamvm_term::Pid,
        reason: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, call, MFA}` with optional match-spec result and timestamp.
    Call {
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        arguments: Option<OwnedTerm>,
        result: Option<OwnedTerm>,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, return_from, MFA, Value}`.
    ReturnFrom {
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        value: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, return_to, MFA}`.
    ReturnTo {
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, exception_from, MFA, {Class, Value}}`.
    ExceptionFrom {
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        class: dreamvm_error::Class,
        value: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, send, Message, Target}` or its dead-target variant.
    Send {
        tracee: dreamvm_term::Pid,
        message: OwnedTerm,
        match_spec_result: Option<OwnedTerm>,
        target: ResidentTracePortTarget,
        operation: ResidentSendTraceOperation,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
    /// `{trace, Tracee, 'receive', Message}` and its timestamped form.
    Receive {
        tracee: dreamvm_term::Pid,
        message: OwnedTerm,
        match_spec_result: Option<OwnedTerm>,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    },
}

/// The exact authored target named in a selected send trace.
#[doc(hidden)]
#[must_use = "an authored trace target must encode or retire"]
pub enum ResidentTracePortTarget {
    /// Identity or registered name observed before routing.
    Rootless(ResidentSendTraceTarget),
    /// Invalid authored target detached from the sender's heap.
    Owned(OwnedTerm),
}

#[derive(Clone, Debug)]
pub(super) enum ResidentSendTraceRecipeTarget {
    Rootless(ResidentSendTraceTarget),
    Owned(OwnedTerm),
    None,
}

/// Destination-built selected sequential SEND event.
#[doc(hidden)]
#[must_use = "a sequential-trace send recipe must prepare, stage, or retire"]
pub struct ResidentSeqTraceSendRecipe {
    pub(super) generation: Option<crate::SeqTraceGenerationStamp>,
    message: OwnedTerm,
    label: OwnedTerm,
    last_count: i64,
    serial: i64,
    sender: dreamvm_resources::SeqTraceSender,
    receiver: ResidentSeqTraceSendReceiver,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

/// Destination-built process-exit trace message.
///
/// The exact selected owner-exit reason remains an immutable named owner until
/// the tracer scheduler installs `{trace, Tracee, exit, Reason}` (or its
/// timestamped `trace_ts` form) in the tracer's process heap. The recipe never
/// carries a raw source-heap word.
#[doc(hidden)]
#[must_use = "an exit-trace recipe must prepare, stage, or retire"]
pub struct ResidentExitTraceRecipe {
    pub(super) reason: OwnedTerm,
    tracee: dreamvm_term::Pid,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ResidentSeqTraceEventTarget {
    Receive(dreamvm_resources::SeqTraceSender),
    Print,
}

/// Destination-built sequential-trace receive or print event.
///
/// The arbitrary message and token label remain two immutable named owners
/// until the tracer installs the canonical event. Receive events carry their
/// destination PID; print events carry nil. Retries preserve the timestamp,
/// serial metadata, and exact VM reset stamp without a resident word.
#[doc(hidden)]
#[must_use = "a sequential-trace event recipe must prepare, stage, or retire"]
pub struct ResidentSeqTraceReceiveRecipe {
    pub(super) generation: Option<crate::SeqTraceGenerationStamp>,
    message: OwnedTerm,
    label: OwnedTerm,
    last_count: i64,
    serial: i64,
    sender: Option<dreamvm_resources::SeqTraceSender>,
    receiver: ResidentSeqTraceEventTarget,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

impl std::fmt::Debug for ResidentSendTraceRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentSendTraceRecipe")
            .field("tracee", &self.tracee)
            .field("target", &self.target)
            .field("operation", &self.operation)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ResidentSeqTraceSendRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentSeqTraceSendRecipe")
            .field("last_count", &self.last_count)
            .field("serial", &self.serial)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

pub(super) enum ResidentSendTracePlanPreparationFailure {
    Retry(ResidentSendTraceRecipe),
    Fatal(ResidentSendTraceRecipe),
}

pub(super) enum ResidentSeqTraceSendPlanPreparationFailure {
    Retry(ResidentSeqTraceSendRecipe),
    Fatal(ResidentSeqTraceSendRecipe),
}

impl ResidentSendTraceRecipe {
    /// Consume the exact source recipe for a source-free IP port encoder.
    #[doc(hidden)]
    pub fn into_selected_port_parts(self) -> ResidentTracePortParts {
        if self.operation == ResidentSendTraceOperation::Receive {
            return ResidentTracePortParts::Receive {
                tracee: self.tracee,
                message: self.message,
                match_spec_result: self.match_spec_result,
                timestamp: self.timestamp,
            };
        }
        ResidentTracePortParts::Send {
            tracee: self.tracee,
            message: self.message,
            match_spec_result: self.match_spec_result,
            target: match self.target {
                ResidentSendTraceRecipeTarget::Rootless(target) => {
                    ResidentTracePortTarget::Rootless(target)
                }
                ResidentSendTraceRecipeTarget::Owned(target) => {
                    ResidentTracePortTarget::Owned(target)
                }
                ResidentSendTraceRecipeTarget::None => {
                    unreachable!("a send trace has an authored target")
                }
            },
            operation: self.operation,
            timestamp: self.timestamp,
        }
    }

    #[doc(hidden)]
    pub fn new(
        message: OwnedTerm,
        tracee: dreamvm_term::Pid,
        target: ResidentSendTraceTarget,
        operation: ResidentSendTraceOperation,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        assert_ne!(operation, ResidentSendTraceOperation::Receive);
        Self {
            message,
            match_spec_result: None,
            tracee,
            target: ResidentSendTraceRecipeTarget::Rootless(target),
            operation,
            timestamp,
        }
    }

    /// Keep a copied receiver message for one ordinary enqueue trace.
    #[doc(hidden)]
    pub fn receive(
        message: OwnedTerm,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            message,
            match_spec_result: None,
            tracee,
            target: ResidentSendTraceRecipeTarget::None,
            operation: ResidentSendTraceOperation::Receive,
            timestamp,
        }
    }

    /// Form the trace event for an arbitrary invalid authored target detached
    /// from the scheduler's named target-argument source role.
    ///
    /// This is the only ordinary-send recipe shape that owns the target term.
    /// It exists for OTP's trace-before-`badarg` non-tuple path and never
    /// supplies a sequential SEND receiver.
    #[doc(hidden)]
    pub fn with_owned_target(
        message: OwnedTerm,
        tracee: dreamvm_term::Pid,
        target: OwnedTerm,
        operation: ResidentSendTraceOperation,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        assert_ne!(operation, ResidentSendTraceOperation::Receive);
        Self {
            message,
            match_spec_result: None,
            tracee,
            target: ResidentSendTraceRecipeTarget::Owned(target),
            operation,
            timestamp,
        }
    }

    /// Retain the non-default result selected by this event's match program.
    #[doc(hidden)]
    pub fn with_match_spec_result(mut self, result: Option<OwnedTerm>) -> Self {
        self.match_spec_result = result;
        self
    }

    /// Prepare the exact `[Target, Message]` arguments for this send event.
    /// The original recipe retains both sources until its filter completes.
    ///
    /// # Errors
    /// Returns the original allocation or term-plan construction rejection.
    #[doc(hidden)]
    pub fn match_spec_arguments(
        &self,
    ) -> Result<(Vec<OwnedTerm>, PreparedTermBuildPlan), RegionSetTermBuildRejection> {
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(2)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        sources.push(self.message.clone());
        let target = self.target.clone();
        if let ResidentSendTraceRecipeTarget::Owned(target) = &target {
            sources.push(target.clone());
        }
        let plan = PreparedTermBuildPlan::build(sources.len(), move |builder, roots| {
            let message = builder.existing(
                roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let target = match target {
                ResidentSendTraceRecipeTarget::Rootless(target) => match target {
                    ResidentSendTraceTarget::Pid(pid) => builder.pid(pid)?,
                    ResidentSendTraceTarget::Alias(reference) => builder.reference(reference)?,
                    ResidentSendTraceTarget::Port(port) => builder.port(port)?,
                    ResidentSendTraceTarget::Registered(atom) => builder.atom(atom)?,
                    ResidentSendTraceTarget::RegisteredAtNode { name, node } => {
                        let name = builder.atom(name)?;
                        let node = builder.atom(node)?;
                        builder.tuple(&[name, node])?
                    }
                },
                ResidentSendTraceRecipeTarget::Owned(_) => builder.existing(
                    roots
                        .get(1)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?,
                ResidentSendTraceRecipeTarget::None => {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
            };
            let tail = builder.nil()?;
            let tail = builder.cons(message, tail)?;
            let arguments = builder.cons(target, tail)?;
            builder.select_result(arguments)
        })?;
        Ok((sources, plan))
    }

    /// Retain the timestamp observed after this event's filter completes.
    #[doc(hidden)]
    pub fn set_timestamp(&mut self, timestamp: dreamvm_trace::message::TraceTimestampSnapshot) {
        self.timestamp = timestamp;
    }

    fn root_count(&self) -> usize {
        1 + usize::from(self.match_spec_result.is_some())
            + usize::from(matches!(
                &self.target,
                ResidentSendTraceRecipeTarget::Owned(_)
            ))
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry and fatal preparation failures retain the complete immutable trace recipe"
    )]
    pub(super) fn into_prepared_parts(
        self,
    ) -> Result<ResidentSendTracePreparedParts, ResidentSendTracePlanPreparationFailure> {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let root_count = self.root_count();
        let target = match &self.target {
            ResidentSendTraceRecipeTarget::Rootless(target) => Some(target.clone()),
            ResidentSendTraceRecipeTarget::Owned(_) | ResidentSendTraceRecipeTarget::None => None,
        };
        let has_result = self.match_spec_result.is_some();
        let result_index = root_count - 1;
        let operation = self.operation;
        let timestamp = self.timestamp;
        let plan_tracee = self.tracee.clone();
        let plan_target = target.clone();
        let plan = match PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let trace = builder.atom(erly_symbols::Atom::known(match timestamp {
                TraceTimestampSnapshot::None => "trace",
                _ => "trace_ts",
            }))?;
            let tracee = builder.pid(plan_tracee)?;
            let operation_atom = builder.atom(erly_symbols::Atom::known(match operation {
                ResidentSendTraceOperation::Send => "send",
                ResidentSendTraceOperation::SendToNonExistingProcess => {
                    "send_to_non_existing_process"
                }
                ResidentSendTraceOperation::Receive => "receive",
            }))?;
            let message = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let target = match (operation, plan_target) {
                (ResidentSendTraceOperation::Receive, _) => None,
                (_, Some(ResidentSendTraceTarget::Pid(pid))) => Some(builder.pid(pid)?),
                (_, Some(ResidentSendTraceTarget::Alias(alias))) => Some(builder.reference(alias)?),
                (_, Some(ResidentSendTraceTarget::Port(port))) => Some(builder.port(port)?),
                (_, Some(ResidentSendTraceTarget::Registered(atom))) => Some(builder.atom(atom)?),
                (_, Some(ResidentSendTraceTarget::RegisteredAtNode { name, node })) => {
                    let name = builder.atom(name)?;
                    let node = builder.atom(node)?;
                    Some(builder.tuple(&[name, node])?)
                }
                (_, None) => Some(
                    builder.existing(
                        roots
                            .get(1)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                ),
            };
            let mut fields = [message; 7];
            fields[..4].copy_from_slice(&[trace, tracee, operation_atom, message]);
            let mut field_count = 4;
            if let Some(target) = target {
                fields[field_count] = target;
                field_count += 1;
            }
            if has_result {
                fields[field_count] = builder.existing(
                    roots
                        .get(result_index)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                field_count += 1;
            }
            let timestamp = match timestamp {
                TraceTimestampSnapshot::None => None,
                TraceTimestampSnapshot::Now {
                    mega_seconds,
                    seconds,
                    microseconds,
                } => {
                    let mega_seconds = builder.signed_integer(mega_seconds)?;
                    let seconds = builder.signed_integer(seconds)?;
                    let microseconds = builder.signed_integer(microseconds)?;
                    Some(builder.tuple(&[mega_seconds, seconds, microseconds])?)
                }
                TraceTimestampSnapshot::Monotonic(time) => Some(builder.signed_integer(time)?),
                TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                    let time = builder.signed_integer(time)?;
                    let unique = builder.signed_integer(unique)?;
                    Some(builder.tuple(&[time, unique])?)
                }
            };
            if let Some(timestamp) = timestamp {
                fields[field_count] = timestamp;
                field_count += 1;
            }
            let event = builder.tuple(&fields[..field_count])?;
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSendTracePlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentSendTracePlanPreparationFailure::Fatal(self)),
        };
        let mut roots = Vec::new();
        if roots.try_reserve_exact(root_count).is_err() {
            return Err(ResidentSendTracePlanPreparationFailure::Retry(self));
        }
        let Self {
            message,
            match_spec_result,
            tracee,
            target: recipe_target,
            operation,
            timestamp,
        } = self;
        roots.push(message);
        if let ResidentSendTraceRecipeTarget::Owned(target) = recipe_target {
            roots.push(target);
        }
        if let Some(result) = match_spec_result {
            roots.push(result);
        }
        Ok((roots, plan, tracee, target, operation, timestamp))
    }

    pub(super) fn from_prepared_parts(
        roots: Vec<OwnedTerm>,
        tracee: dreamvm_term::Pid,
        target: Option<ResidentSendTraceTarget>,
        operation: ResidentSendTraceOperation,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut roots = roots.into_iter();
        let message = roots
            .next()
            .expect("one send trace retains its message root");
        let target = match target {
            Some(target) => ResidentSendTraceRecipeTarget::Rootless(target),
            None if operation == ResidentSendTraceOperation::Receive => {
                ResidentSendTraceRecipeTarget::None
            }
            None => ResidentSendTraceRecipeTarget::Owned(
                roots
                    .next()
                    .expect("one authored send trace retains its target root"),
            ),
        };
        let match_spec_result = roots.next();
        debug_assert!(roots.next().is_none());
        Self {
            message,
            match_spec_result,
            tracee,
            target,
            operation,
            timestamp,
        }
    }
}

pub(super) type ResidentSeqTraceSendPreparedParts = (
    Vec<OwnedTerm>,
    PreparedTermBuildPlan,
    i64,
    i64,
    dreamvm_resources::SeqTraceSender,
    ResidentSeqTraceSendReceiver,
    dreamvm_trace::message::TraceTimestampSnapshot,
);

impl ResidentSeqTraceSendRecipe {
    /// Keep the token's immutable reset stamp through event retries.
    #[doc(hidden)]
    pub fn with_generation(mut self, generation: Option<crate::SeqTraceGenerationStamp>) -> Self {
        self.generation = generation;
        self
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new(
        message: OwnedTerm,
        label: OwnedTerm,
        last_count: i64,
        serial: i64,
        sender: dreamvm_resources::SeqTraceSender,
        receiver: ResidentSeqTraceSendReceiver,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry and fatal preparation failures retain the complete immutable trace recipe"
    )]
    pub(super) fn into_prepared_parts(
        self,
    ) -> Result<ResidentSeqTraceSendPreparedParts, ResidentSeqTraceSendPlanPreparationFailure> {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let sender = self.sender.clone();
        let receiver = self.receiver.clone();
        let last_count = self.last_count;
        let serial = self.serial;
        let timestamp = self.timestamp;
        let plan = match PreparedTermBuildPlan::build(2, move |builder, roots| {
            let seq_trace = builder.atom(erly_symbols::Atom::known("seq_trace"))?;
            let label = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let send = builder.atom(erly_symbols::Atom::known("send"))?;
            let last_count = builder.signed_integer(last_count)?;
            let serial = builder.signed_integer(serial)?;
            let counters = builder.tuple(&[last_count, serial])?;
            let sender = match sender {
                dreamvm_resources::SeqTraceSender::Pid(pid) => builder.pid(pid)?,
                dreamvm_resources::SeqTraceSender::Node(node) => builder.atom(node)?,
            };
            let receiver = match receiver {
                ResidentSeqTraceSendReceiver::Pid(pid) => builder.pid(pid)?,
                ResidentSeqTraceSendReceiver::Node(node) => builder.atom(node)?,
                ResidentSeqTraceSendReceiver::Alias(alias) => builder.reference(alias)?,
                ResidentSeqTraceSendReceiver::Port(port) => builder.port(port)?,
                ResidentSeqTraceSendReceiver::RegisteredAtNode { name, node } => {
                    let name = builder.atom(name)?;
                    let node = builder.atom(node)?;
                    builder.tuple(&[name, node])?
                }
            };
            let message = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let info = builder.tuple(&[send, counters, sender, receiver, message])?;
            let event = match timestamp {
                TraceTimestampSnapshot::None => builder.tuple(&[seq_trace, label, info])?,
                TraceTimestampSnapshot::Now {
                    mega_seconds,
                    seconds,
                    microseconds,
                } => {
                    let mega_seconds = builder.signed_integer(mega_seconds)?;
                    let seconds = builder.signed_integer(seconds)?;
                    let microseconds = builder.signed_integer(microseconds)?;
                    let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
                TraceTimestampSnapshot::Monotonic(time) => {
                    let timestamp = builder.signed_integer(time)?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
                TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                    let time = builder.signed_integer(time)?;
                    let unique = builder.signed_integer(unique)?;
                    let timestamp = builder.tuple(&[time, unique])?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
            };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSeqTraceSendPlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentSeqTraceSendPlanPreparationFailure::Fatal(self)),
        };
        let mut roots = Vec::new();
        if roots.try_reserve_exact(2).is_err() {
            return Err(ResidentSeqTraceSendPlanPreparationFailure::Retry(self));
        }
        roots.push(self.message);
        roots.push(self.label);
        Ok((
            roots,
            plan,
            self.last_count,
            self.serial,
            self.sender,
            self.receiver,
            self.timestamp,
        ))
    }

    pub(super) fn from_prepared_parts(
        roots: Vec<OwnedTerm>,
        last_count: i64,
        serial: i64,
        sender: dreamvm_resources::SeqTraceSender,
        receiver: ResidentSeqTraceSendReceiver,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut roots = roots.into_iter();
        let message = roots
            .next()
            .expect("one seq SEND trace retains its message root");
        let label = roots
            .next()
            .expect("one seq SEND trace retains its label root");
        debug_assert!(roots.next().is_none());
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
        }
    }
}

/// Failure to seal one selected ordinary send-trace recipe.
#[doc(hidden)]
pub struct ResidentSendTraceRecipeFailure {
    pub(super) recipe: ResidentSendTraceRecipe,
}

impl ResidentSendTraceRecipeFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> ResidentSendTraceRecipe {
        self.recipe
    }
}

pub(super) enum ResidentSendTracePublicationPreparationFailure {
    Retry(ResidentSendTraceRecipe),
    Fatal(ResidentSendTraceRecipe),
}

/// Failure to seal one selected sequential SEND recipe.
#[doc(hidden)]
pub struct ResidentSeqTraceSendRecipeFailure {
    pub(super) recipe: ResidentSeqTraceSendRecipe,
}

impl ResidentSeqTraceSendRecipeFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> ResidentSeqTraceSendRecipe {
        self.recipe
    }
}

pub(super) enum ResidentSeqTraceSendPublicationPreparationFailure {
    Retry(ResidentSeqTraceSendRecipe),
    Fatal(ResidentSeqTraceSendRecipe),
}

impl std::fmt::Debug for ResidentSeqTraceReceiveRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentSeqTraceReceiveRecipe")
            .field("last_count", &self.last_count)
            .field("serial", &self.serial)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Failure to seal one selected sequential-trace receive recipe.
#[doc(hidden)]
pub struct ResidentSeqTraceReceiveRecipeFailure {
    pub(super) recipe: ResidentSeqTraceReceiveRecipe,
}

pub(super) enum ResidentSeqTraceReceivePlanPreparationFailure {
    Retry(ResidentSeqTraceReceiveRecipe),
    Fatal(ResidentSeqTraceReceiveRecipe),
}

pub(super) enum ResidentSeqTraceReceivePublicationPreparationFailure {
    Retry(ResidentSeqTraceReceiveRecipe),
    Fatal(ResidentSeqTraceReceiveRecipe),
}

impl ResidentSeqTraceReceiveRecipeFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> ResidentSeqTraceReceiveRecipe {
        self.recipe
    }
}

pub(super) type ResidentSeqTraceReceivePreparedParts = (
    Vec<OwnedTerm>,
    PreparedTermBuildPlan,
    i64,
    i64,
    Option<dreamvm_resources::SeqTraceSender>,
    ResidentSeqTraceEventTarget,
    dreamvm_trace::message::TraceTimestampSnapshot,
);

impl ResidentSeqTraceReceiveRecipe {
    /// Keep the token's immutable reset stamp through event retries.
    #[doc(hidden)]
    pub fn with_generation(mut self, generation: Option<crate::SeqTraceGenerationStamp>) -> Self {
        self.generation = generation;
        self
    }

    /// Bind two selected roots to one destination-built receive event.
    #[doc(hidden)]
    pub fn new(
        message: OwnedTerm,
        label: OwnedTerm,
        last_count: i64,
        serial: i64,
        sender: Option<dreamvm_resources::SeqTraceSender>,
        receiver: impl Into<dreamvm_resources::SeqTraceSender>,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender,
            receiver: ResidentSeqTraceEventTarget::Receive(receiver.into()),
            timestamp,
        }
    }

    /// Bind unrestricted message and label roots to a print event with nil receiver.
    #[doc(hidden)]
    pub fn new_print(
        message: OwnedTerm,
        label: OwnedTerm,
        last_count: i64,
        serial: i64,
        sender: dreamvm_resources::SeqTraceSender,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender: Some(sender),
            receiver: ResidentSeqTraceEventTarget::Print,
            timestamp,
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry and fatal preparation failures retain the complete immutable trace recipe"
    )]
    pub(super) fn into_prepared_parts(
        self,
    ) -> Result<ResidentSeqTraceReceivePreparedParts, ResidentSeqTraceReceivePlanPreparationFailure>
    {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let last_count = self.last_count;
        let serial = self.serial;
        let timestamp = self.timestamp;
        let plan_sender = self.sender.clone();
        let plan_receiver = self.receiver.clone();
        let plan = match PreparedTermBuildPlan::build(2, move |builder, roots| {
            let seq_trace = builder.atom(erly_symbols::Atom::known("seq_trace"))?;
            let label = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let operation = builder.atom(erly_symbols::Atom::known(match &plan_receiver {
                ResidentSeqTraceEventTarget::Receive(_) => "receive",
                ResidentSeqTraceEventTarget::Print => "print",
            }))?;
            let last_count = builder.signed_integer(last_count)?;
            let serial = builder.signed_integer(serial)?;
            let counters = builder.tuple(&[last_count, serial])?;
            let sender = match plan_sender {
                Some(dreamvm_resources::SeqTraceSender::Pid(pid)) => builder.pid(pid)?,
                Some(dreamvm_resources::SeqTraceSender::Node(node)) => builder.atom(node)?,
                None => builder.atom(erly_symbols::Atom::known("undefined"))?,
            };
            let receiver = match plan_receiver {
                ResidentSeqTraceEventTarget::Receive(dreamvm_resources::SeqTraceSender::Pid(
                    pid,
                )) => builder.pid(pid)?,
                ResidentSeqTraceEventTarget::Receive(dreamvm_resources::SeqTraceSender::Node(
                    node,
                )) => builder.atom(node)?,
                ResidentSeqTraceEventTarget::Print => builder.nil()?,
            };
            let message = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let info = builder.tuple(&[operation, counters, sender, receiver, message])?;
            let event = match timestamp {
                TraceTimestampSnapshot::None => builder.tuple(&[seq_trace, label, info])?,
                TraceTimestampSnapshot::Now {
                    mega_seconds,
                    seconds,
                    microseconds,
                } => {
                    let mega_seconds = builder.signed_integer(mega_seconds)?;
                    let seconds = builder.signed_integer(seconds)?;
                    let microseconds = builder.signed_integer(microseconds)?;
                    let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
                TraceTimestampSnapshot::Monotonic(time) => {
                    let timestamp = builder.signed_integer(time)?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
                TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                    let time = builder.signed_integer(time)?;
                    let unique = builder.signed_integer(unique)?;
                    let timestamp = builder.tuple(&[time, unique])?;
                    builder.tuple(&[seq_trace, label, info, timestamp])?
                }
            };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSeqTraceReceivePlanPreparationFailure::Retry(self));
            }
            Err(_) => {
                return Err(ResidentSeqTraceReceivePlanPreparationFailure::Fatal(self));
            }
        };
        let mut roots = Vec::new();
        if roots.try_reserve_exact(2).is_err() {
            return Err(ResidentSeqTraceReceivePlanPreparationFailure::Retry(self));
        }
        roots.push(self.message);
        roots.push(self.label);
        Ok((
            roots,
            plan,
            self.last_count,
            self.serial,
            self.sender,
            self.receiver,
            self.timestamp,
        ))
    }

    pub(super) fn from_prepared_parts(
        roots: Vec<OwnedTerm>,
        last_count: i64,
        serial: i64,
        sender: Option<dreamvm_resources::SeqTraceSender>,
        receiver: ResidentSeqTraceEventTarget,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut roots = roots.into_iter();
        let message = roots
            .next()
            .expect("one receive trace retains its message root");
        let label = roots
            .next()
            .expect("one receive trace retains its label root");
        debug_assert!(roots.next().is_none());
        Self {
            generation: None,
            message,
            label,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
        }
    }
}

impl std::fmt::Debug for ResidentCallTraceRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentCallTraceRecipe")
            .field("tracee", &self.tracee)
            .field("kind", &self.kind)
            .field("timestamp", &self.timestamp)
            .finish()
    }
}

/// Failure to seal one selected call-trace recipe.
#[doc(hidden)]
pub struct ResidentCallTraceRecipeFailure {
    pub(super) recipe: ResidentCallTraceRecipe,
}

pub(super) enum ResidentCallTracePlanPreparationFailure {
    Retry(ResidentCallTraceRecipe),
    Fatal(ResidentCallTraceRecipe),
}

pub(super) enum ResidentCallTracePublicationPreparationFailure {
    Retry(ResidentCallTraceRecipe),
    Fatal(ResidentCallTraceRecipe),
}

impl ResidentCallTraceRecipeFailure {
    /// Recover the exact unconsumed event recipe.
    #[doc(hidden)]
    pub fn into_recipe(self) -> ResidentCallTraceRecipe {
        self.recipe
    }
}

impl ResidentCallTraceRecipe {
    /// Select the event clock at an unpublished process-tracer delivery attempt.
    ///
    /// The scheduler retains the captured timestamp mode and exact recipe on
    /// refusal. A committed event never passes this boundary again.
    #[doc(hidden)]
    pub fn select_timestamp(&mut self, timestamp: dreamvm_trace::message::TraceTimestampSnapshot) {
        self.timestamp = timestamp;
    }

    /// Exact process identity used by the selected tracer destination check.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_tracee(&self) -> Option<&dreamvm_term::Pid> {
        match &self.tracee {
            ResidentTraceIdentity::Process(pid) => Some(pid),
            ResidentTraceIdentity::Port(_) => None,
        }
    }

    /// Exact Port subject used by the built-in tracer self check.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_port_tracee(&self) -> Option<&dreamvm_term::Port> {
        match &self.tracee {
            ResidentTraceIdentity::Process(_) => None,
            ResidentTraceIdentity::Port(port) => Some(port),
        }
    }

    /// Consume the exact event for the existing source-free IP port encoder.
    #[doc(hidden)]
    pub fn into_selected_port_parts(self) -> ResidentTracePortParts {
        match self.kind {
            ResidentCallTraceRecipeKind::PortSchedule {
                operation,
                location,
            } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("Port scheduling retains its exact subject");
                };
                ResidentTracePortParts::PortSchedule {
                    tracee,
                    operation,
                    location,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortProcessEvent { operation, peer } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortProcessEvent {
                    tracee,
                    operation,
                    peer,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortNameEvent { operation, name } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortNameEvent {
                    tracee,
                    operation,
                    name,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortSendConnected { receiver } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("Port SEND retains its original subject")
                };
                ResidentTracePortParts::PortSendConnected {
                    tracee,
                    receiver,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortSendMessage {
                receiver,
                message,
                recipient_exists,
            } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("Port SEND retains its original subject")
                };
                ResidentTracePortParts::PortSendMessage {
                    tracee,
                    receiver,
                    message,
                    recipient_exists,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortSendClosed { receiver } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("Port SEND retains its original subject")
                };
                ResidentTracePortParts::PortSendClosed {
                    tracee,
                    receiver,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortOpen { owner, driver_name } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortOpen {
                    tracee,
                    owner,
                    driver_name,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortClosed { reason } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortClosed {
                    tracee,
                    reason,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::PortReceive { message } => {
                let ResidentTraceIdentity::Port(tracee) = self.tracee else {
                    unreachable!("port event constructors retain port identities")
                };
                ResidentTracePortParts::PortReceive {
                    tracee,
                    message,
                    timestamp: self.timestamp,
                }
            }

            ResidentCallTraceRecipeKind::GarbageCollection { operation, info } => {
                ResidentTracePortParts::GarbageCollection {
                    tracee: self.tracee.into_process(),
                    operation,
                    info,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::Schedule {
                operation,
                mfa,
                scheduler_id,
            } => ResidentTracePortParts::Schedule {
                tracee: self.tracee.into_process(),
                operation,
                mfa,
                scheduler_id,
                timestamp: self.timestamp,
            },
            ResidentCallTraceRecipeKind::Call {
                module,
                function,
                arity,
                arguments,
                result,
            } => ResidentTracePortParts::Call {
                tracee: self.tracee.into_process(),
                module,
                function,
                arity,
                arguments,
                result,
                timestamp: self.timestamp,
            },
            ResidentCallTraceRecipeKind::Return {
                module,
                function,
                arity,
                value,
            } => match value {
                Some(value) => ResidentTracePortParts::ReturnFrom {
                    tracee: self.tracee.into_process(),
                    module,
                    function,
                    arity,
                    value,
                    timestamp: self.timestamp,
                },
                None => ResidentTracePortParts::ReturnTo {
                    tracee: self.tracee.into_process(),
                    module,
                    function,
                    arity,
                    timestamp: self.timestamp,
                },
            },
            ResidentCallTraceRecipeKind::ExceptionFrom {
                module,
                function,
                arity,
                class,
                value,
            } => ResidentTracePortParts::ExceptionFrom {
                tracee: self.tracee.into_process(),
                module,
                function,
                arity,
                class,
                value,
                timestamp: self.timestamp,
            },
            ResidentCallTraceRecipeKind::Name { name, registered } => {
                ResidentTracePortParts::Name {
                    tracee: self.tracee.into_process(),
                    name,
                    registered,
                    timestamp: self.timestamp,
                }
            }
            ResidentCallTraceRecipeKind::Spawn {
                spawned,
                child,
                module,
                function,
                arguments,
            } => ResidentTracePortParts::Spawn {
                spawned,
                tracee: self.tracee.into_process(),
                child,
                module,
                function,
                arguments,
                timestamp: self.timestamp,
            },
            ResidentCallTraceRecipeKind::Relationship { operation, target } => {
                ResidentTracePortParts::Relationship {
                    tracee: self.tracee.into_process(),
                    operation,
                    target,
                    timestamp: self.timestamp,
                }
            }
        }
    }

    /// Retain one exact Port relationship event without creating a term graph.
    #[doc(hidden)]
    pub fn port_process_event(
        port: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        peer: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(port),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortProcessEvent { operation, peer },
        }
    }

    /// Retain the actual Port scheduler entry/exit observation without graph roles.
    #[doc(hidden)]
    pub fn port_schedule(
        port: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        location: ResidentPortScheduleWhere,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(port),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortSchedule {
                operation,
                location,
            },
        }
    }

    /// Retain one exact Port registration event without creating a term graph.
    #[doc(hidden)]
    pub fn port_name_event(
        port: dreamvm_term::Port,
        operation: erly_symbols::Atom,
        name: erly_symbols::Atom,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(port),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortNameEvent { operation, name },
        }
    }

    /// Freeze the original connected acknowledgement's Port and receiver.
    #[doc(hidden)]
    pub fn port_send_connected(
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortSendConnected { receiver },
        }
    }

    /// Retain the original Port, receiver and exact message for one SEND event.
    #[doc(hidden)]
    pub fn port_send_message(
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self::port_send_message_with_recipient(tracee, receiver, message, true, timestamp)
    }

    /// Retain the exact recipient lookup result for one Port SEND event.
    #[doc(hidden)]
    pub fn port_send_message_with_recipient(
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        message: OwnedTerm,
        recipient_exists: bool,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortSendMessage {
                receiver,
                message,
                recipient_exists,
            },
        }
    }

    /// Freeze the original close acknowledgement's Port and receiver.
    #[doc(hidden)]
    pub fn port_send_closed(
        tracee: dreamvm_term::Port,
        receiver: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortSendClosed { receiver },
        }
    }

    /// Freeze the canonical Port, creator, and driver atom for one open event.
    #[doc(hidden)]
    pub fn port_open(
        tracee: dreamvm_term::Port,
        owner: dreamvm_term::Pid,
        driver_name: erly_symbols::Atom,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortOpen { owner, driver_name },
        }
    }

    /// Retain the exact detached reason for one canonical Port closed event.
    #[doc(hidden)]
    pub fn port_closed(
        tracee: dreamvm_term::Port,
        reason: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortClosed { reason },
        }
    }

    /// Retain the original callback input for one canonical Port RECEIVE event.
    #[doc(hidden)]
    pub fn port_receive(
        tracee: dreamvm_term::Port,
        message: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Port(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::PortReceive { message },
        }
    }

    /// Retain the exact detached argument list for one published local child.
    #[doc(hidden)]
    pub fn spawn_event(
        tracee: dreamvm_term::Pid,
        child: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let spawned = false;
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Spawn {
                spawned,
                child,
                module,
                function,
                arguments,
            },
        }
    }

    /// Retain the exact MFA for the child's selected `spawned` event.
    #[doc(hidden)]
    pub fn spawned_event(
        tracee: dreamvm_term::Pid,
        parent: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut recipe = Self::spawn_event(tracee, parent, module, function, arguments, timestamp);
        let ResidentCallTraceRecipeKind::Spawn { spawned, .. } = &mut recipe.kind else {
            unreachable!("the spawn constructor retains its exact recipe kind")
        };
        *spawned = true;
        recipe
    }

    /// Freeze one collection edge without retaining source process words.
    #[doc(hidden)]
    pub fn garbage_collection(
        tracee: dreamvm_term::Pid,
        major: bool,
        start: bool,
        info: ResidentGcTraceInfo,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let operation = match (major, start) {
            (true, true) => ResidentGcTraceOperation::MajorStart,
            (true, false) => ResidentGcTraceOperation::MajorEnd,
            (false, true) => ResidentGcTraceOperation::MinorStart,
            (false, false) => ResidentGcTraceOperation::MinorEnd,
        };
        Self::garbage_collection_edge(tracee, operation, info, timestamp)
    }

    /// Freeze a collection edge on its original publication routes.
    #[doc(hidden)]
    pub fn garbage_collection_edge(
        tracee: dreamvm_term::Pid,
        operation: ResidentGcTraceOperation,
        info: ResidentGcTraceInfo,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::GarbageCollection { operation, info },
        }
    }

    /// Retain a source-free scheduler context event for destination-owned publication.
    #[doc(hidden)]
    pub fn schedule_event(
        tracee: dreamvm_term::Pid,
        operation: dreamvm_trace::registry::SelectedScheduleTraceOperation,
        mfa: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
        scheduler_id: Option<u32>,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Schedule {
                operation,
                mfa,
                scheduler_id,
            },
        }
    }

    /// Retain one detached return value for an exact frozen call route.
    #[doc(hidden)]
    pub fn return_from(
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        value: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Return {
                module,
                function,
                arity,
                value: Some(value),
            },
        }
    }

    /// Freeze the actual caller MFA for one selected return-to event.
    #[doc(hidden)]
    pub fn return_to(
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Return {
                module,
                function,
                arity,
                value: None,
            },
        }
    }

    /// Freeze the exact peer or authored argument for an OTP process event.
    #[doc(hidden)]
    pub fn relationship_event(
        tracee: dreamvm_term::Pid,
        operation: ResidentRelationshipTraceOperation,
        target: ResidentRelationshipTraceTarget,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Relationship { operation, target },
        }
    }

    /// Freeze one selected arity-only call event.
    #[doc(hidden)]
    pub fn new(
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Call {
                module,
                function,
                arity,
                arguments: None,
                result: None,
            },
        }
    }

    /// Retain the exact observed argument list and optional match-spec result.
    /// Both roles use canonical owned fragments and survive route retries.
    #[doc(hidden)]
    pub fn with_call_payload(
        mut self,
        arguments: Option<OwnedTerm>,
        result: Option<OwnedTerm>,
    ) -> Self {
        let ResidentCallTraceRecipeKind::Call {
            arguments: destination_arguments,
            result: destination_result,
            ..
        } = &mut self.kind
        else {
            panic!("only call recipes admit call payloads");
        };
        assert!(destination_arguments.is_none() && destination_result.is_none());
        *destination_arguments = arguments;
        *destination_result = result;
        self
    }

    /// Freeze one rootless registration event on the process gaining or losing its name.
    #[doc(hidden)]
    pub fn name_event(
        tracee: dreamvm_term::Pid,
        name: erly_symbols::Atom,
        registered: bool,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            tracee: ResidentTraceIdentity::Process(tracee),
            timestamp,
            kind: ResidentCallTraceRecipeKind::Name { name, registered },
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "retry and fatal preparation failures retain the complete immutable trace recipe"
    )]
    pub(super) fn into_prepared_parts(
        self,
    ) -> Result<
        (
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
            ResidentTraceIdentity,
            dreamvm_trace::message::TraceTimestampSnapshot,
            ResidentCallTraceShape,
        ),
        ResidentCallTracePlanPreparationFailure,
    > {
        use dreamvm_trace::message::TraceTimestampSnapshot;
        let timestamp = self.timestamp;
        let shape = match &self.kind {
            ResidentCallTraceRecipeKind::PortSchedule {
                operation,
                location,
            } => ResidentCallTraceShape::PortSchedule {
                operation: operation.clone(),
                location: location.clone(),
            },
            ResidentCallTraceRecipeKind::PortProcessEvent { operation, peer } => {
                ResidentCallTraceShape::PortProcessEvent {
                    operation: operation.clone(),
                    peer: peer.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortNameEvent { operation, name } => {
                ResidentCallTraceShape::PortNameEvent {
                    operation: operation.clone(),
                    name: name.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortSendConnected { receiver } => {
                ResidentCallTraceShape::PortSendConnected {
                    receiver: receiver.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortSendClosed { receiver } => {
                ResidentCallTraceShape::PortSendClosed {
                    receiver: receiver.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortOpen { owner, driver_name } => {
                ResidentCallTraceShape::PortOpen {
                    owner: owner.clone(),
                    driver_name: driver_name.clone(),
                }
            }
            ResidentCallTraceRecipeKind::PortSendMessage {
                receiver,
                recipient_exists,
                ..
            } => ResidentCallTraceShape::PortSendMessage {
                receiver: receiver.clone(),
                recipient_exists: *recipient_exists,
            },
            ResidentCallTraceRecipeKind::PortReceive { .. } => ResidentCallTraceShape::PortReceive,
            ResidentCallTraceRecipeKind::PortClosed { .. } => ResidentCallTraceShape::PortClosed,
            ResidentCallTraceRecipeKind::GarbageCollection { operation, info } => {
                ResidentCallTraceShape::GarbageCollection {
                    operation: *operation,
                    info: *info,
                }
            }
            ResidentCallTraceRecipeKind::Schedule {
                operation,
                mfa,
                scheduler_id,
            } => ResidentCallTraceShape::Schedule {
                operation: *operation,
                mfa: mfa.clone(),
                scheduler_id: *scheduler_id,
            },
            ResidentCallTraceRecipeKind::Call {
                module,
                function,
                arity,
                arguments,
                result,
            } => ResidentCallTraceShape::Call {
                module: module.clone(),
                function: function.clone(),
                arity: *arity,
                arguments: arguments.is_some(),
                result: result.is_some(),
            },
            ResidentCallTraceRecipeKind::Return {
                module,
                function,
                arity,
                value,
            } => ResidentCallTraceShape::Return {
                module: module.clone(),
                function: function.clone(),
                arity: *arity,
                value: value.is_some(),
            },
            ResidentCallTraceRecipeKind::ExceptionFrom {
                module,
                function,
                arity,
                class,
                ..
            } => ResidentCallTraceShape::ExceptionFrom {
                module: module.clone(),
                function: function.clone(),
                arity: *arity,
                class: *class,
            },
            ResidentCallTraceRecipeKind::Name { name, registered } => {
                ResidentCallTraceShape::Name {
                    name: name.clone(),
                    registered: *registered,
                }
            }
            ResidentCallTraceRecipeKind::Spawn {
                spawned,
                child,
                module,
                function,
                ..
            } => ResidentCallTraceShape::Spawn {
                spawned: *spawned,
                child: child.clone(),
                module: module.clone(),
                function: function.clone(),
            },
            ResidentCallTraceRecipeKind::Relationship { operation, target } => {
                ResidentCallTraceShape::Relationship {
                    operation: *operation,
                    target: match target {
                        ResidentRelationshipTraceTarget::Pid(pid) => Some(pid.clone()),
                        ResidentRelationshipTraceTarget::Owned(_) => None,
                    },
                }
            }
        };
        let plan_tracee = self.tracee.clone();
        let plan_shape = shape.clone();
        let root_count = match &shape {
            ResidentCallTraceShape::Call {
                arguments, result, ..
            } => usize::from(*arguments) + usize::from(*result),
            ResidentCallTraceShape::Spawn { .. }
            | ResidentCallTraceShape::Return { value: true, .. }
            | ResidentCallTraceShape::ExceptionFrom { .. }
            | ResidentCallTraceShape::Relationship { target: None, .. }
            | ResidentCallTraceShape::PortClosed
            | ResidentCallTraceShape::PortReceive
            | ResidentCallTraceShape::PortSendMessage { .. } => 1,
            _ => 0,
        };
        let plan = match PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let tag = builder.atom(erly_symbols::Atom::known(
                if matches!(timestamp, TraceTimestampSnapshot::None) {
                    "trace"
                } else {
                    "trace_ts"
                },
            ))?;
            let tracee = match plan_tracee {
                ResidentTraceIdentity::Process(pid) => builder.pid(pid)?,
                ResidentTraceIdentity::Port(port) => builder.port(port)?,
            };
            let operation = builder.atom(erly_symbols::Atom::known(match &plan_shape {
                ResidentCallTraceShape::PortProcessEvent { operation, .. }
                | ResidentCallTraceShape::PortNameEvent { operation, .. }
                | ResidentCallTraceShape::PortSchedule { operation, .. } => operation.as_str(),
                ResidentCallTraceShape::PortSendConnected { .. }
                | ResidentCallTraceShape::PortSendClosed { .. } => "send",
                ResidentCallTraceShape::PortSendMessage {
                    recipient_exists, ..
                } => {
                    if *recipient_exists {
                        "send"
                    } else {
                        "send_to_non_existing_process"
                    }
                }
                ResidentCallTraceShape::PortOpen { .. } => "open",
                ResidentCallTraceShape::PortClosed => "closed",
                ResidentCallTraceShape::PortReceive => "receive",
                ResidentCallTraceShape::GarbageCollection { operation, .. } => {
                    operation.atom_name()
                }
                ResidentCallTraceShape::Schedule { operation, .. } => operation.atom_name(),
                ResidentCallTraceShape::Spawn { spawned, .. } => {
                    if *spawned {
                        "spawned"
                    } else {
                        "spawn"
                    }
                }
                ResidentCallTraceShape::Call { .. } => "call",
                ResidentCallTraceShape::Return { value, .. } => {
                    if *value {
                        "return_from"
                    } else {
                        "return_to"
                    }
                }
                ResidentCallTraceShape::ExceptionFrom { .. } => "exception_from",
                ResidentCallTraceShape::Name {
                    registered: true, ..
                } => "register",
                ResidentCallTraceShape::Name {
                    registered: false, ..
                } => "unregister",
                ResidentCallTraceShape::Relationship { operation, .. } => operation.atom_name(),
            }))?;
            if roots.len() != root_count {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let data = match &plan_shape {
                ResidentCallTraceShape::PortProcessEvent { peer, .. } => {
                    builder.pid(peer.clone())?
                }
                ResidentCallTraceShape::PortSchedule { location, .. } => match location {
                    ResidentPortScheduleWhere::Operation(operation) => {
                        builder.atom(operation.clone())?
                    }
                    ResidentPortScheduleWhere::Queued => builder.small(0)?,
                },
                ResidentCallTraceShape::PortNameEvent { name, .. } => builder.atom(name.clone())?,
                ResidentCallTraceShape::PortSendConnected { .. } => {
                    let connected = builder.atom(erly_symbols::Atom::known("connected"))?;
                    builder.tuple(&[tracee, connected])?
                }
                ResidentCallTraceShape::PortSendClosed { .. } => {
                    builder.atom(erly_symbols::Atom::known("closed"))?
                }
                ResidentCallTraceShape::PortOpen { owner, .. } => builder.pid(owner.clone())?,
                ResidentCallTraceShape::PortClosed
                | ResidentCallTraceShape::PortReceive
                | ResidentCallTraceShape::PortSendMessage { .. } => builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?,
                ResidentCallTraceShape::Spawn { child, .. } => builder.pid(child.clone())?,
                ResidentCallTraceShape::GarbageCollection { operation, info } => {
                    let mut list = builder.nil()?;
                    for (key, value) in operation.fields(*info).rev() {
                        let key = builder.atom(erly_symbols::Atom::known(key))?;
                        let value = builder.unsigned_integer(value as u64)?;
                        let pair = builder.tuple(&[key, value])?;
                        list = builder.cons(pair, list)?;
                    }
                    list
                }
                ResidentCallTraceShape::Schedule { mfa, .. } => match mfa {
                    Some((module, function, arity)) => {
                        let module = builder.atom(module.clone())?;
                        let function = builder.atom(function.clone())?;
                        let arity = builder.unsigned_integer(u64::from(*arity))?;
                        builder.tuple(&[module, function, arity])?
                    }
                    None => builder.small(0)?,
                },
                ResidentCallTraceShape::Call {
                    module,
                    function,
                    arity,
                    arguments,
                    ..
                } => {
                    let module = builder.atom(module.clone())?;
                    let function = builder.atom(function.clone())?;
                    let arguments = if *arguments {
                        builder.existing(
                            roots
                                .first()
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?
                    } else {
                        builder.unsigned_integer(u64::from(*arity))?
                    };
                    builder.tuple(&[module, function, arguments])?
                }
                ResidentCallTraceShape::Return {
                    module,
                    function,
                    arity,
                    ..
                }
                | ResidentCallTraceShape::ExceptionFrom {
                    module,
                    function,
                    arity,
                    ..
                } => {
                    let module = builder.atom(module.clone())?;
                    let function = builder.atom(function.clone())?;
                    let arity = builder.unsigned_integer(u64::from(*arity))?;
                    builder.tuple(&[module, function, arity])?
                }
                ResidentCallTraceShape::Name { name, .. } => builder.atom(name.clone())?,
                ResidentCallTraceShape::Relationship { target, .. } => match target {
                    Some(pid) => builder.pid(pid.clone())?,
                    None => builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                },
            };
            let payload = if let ResidentCallTraceShape::PortSendConnected { receiver }
            | ResidentCallTraceShape::PortSendClosed { receiver }
            | ResidentCallTraceShape::PortSendMessage { receiver, .. } =
                &plan_shape
            {
                Some(builder.pid(receiver.clone())?)
            } else if let ResidentCallTraceShape::PortOpen { driver_name, .. } = &plan_shape {
                Some(builder.atom(driver_name.clone())?)
            } else if let ResidentCallTraceShape::Spawn {
                module, function, ..
            } = &plan_shape
            {
                let module = builder.atom(module.clone())?;
                let function = builder.atom(function.clone())?;
                let arguments = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                Some(builder.tuple(&[module, function, arguments])?)
            } else if let ResidentCallTraceShape::ExceptionFrom { class, .. } = plan_shape {
                let class = builder.atom(erly_symbols::Atom::known(class.as_str()))?;
                let value = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                Some(builder.tuple(&[class, value])?)
            } else if matches!(
                &plan_shape,
                ResidentCallTraceShape::Return { value: true, .. }
            ) {
                Some(
                    builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                )
            } else if let ResidentCallTraceShape::Call {
                arguments,
                result: true,
                ..
            } = &plan_shape
            {
                Some(
                    builder.existing(
                        roots
                            .get(usize::from(*arguments))
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?,
                )
            } else if let ResidentCallTraceShape::Schedule {
                scheduler_id: Some(id),
                ..
            } = &plan_shape
            {
                Some(builder.unsigned_integer(u64::from(*id))?)
            } else {
                None
            };
            let event =
                match timestamp {
                    TraceTimestampSnapshot::None => match payload {
                        Some(payload) => builder.tuple(&[tag, tracee, operation, data, payload])?,
                        None => builder.tuple(&[tag, tracee, operation, data])?,
                    },
                    TraceTimestampSnapshot::Now {
                        mega_seconds,
                        seconds,
                        microseconds,
                    } => {
                        let mega_seconds = builder.signed_integer(mega_seconds)?;
                        let seconds = builder.signed_integer(seconds)?;
                        let microseconds = builder.signed_integer(microseconds)?;
                        let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                        match payload {
                            Some(payload) => builder
                                .tuple(&[tag, tracee, operation, data, payload, timestamp])?,
                            None => builder.tuple(&[tag, tracee, operation, data, timestamp])?,
                        }
                    }
                    TraceTimestampSnapshot::Monotonic(time) => {
                        let timestamp = builder.signed_integer(time)?;
                        match payload {
                            Some(payload) => builder
                                .tuple(&[tag, tracee, operation, data, payload, timestamp])?,
                            None => builder.tuple(&[tag, tracee, operation, data, timestamp])?,
                        }
                    }
                    TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                        let time = builder.signed_integer(time)?;
                        let unique = builder.signed_integer(unique)?;
                        let timestamp = builder.tuple(&[time, unique])?;
                        match payload {
                            Some(payload) => builder
                                .tuple(&[tag, tracee, operation, data, payload, timestamp])?,
                            None => builder.tuple(&[tag, tracee, operation, data, timestamp])?,
                        }
                    }
                };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentCallTracePlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentCallTracePlanPreparationFailure::Fatal(self)),
        };
        let mut roots = Vec::new();
        if root_count != 0 && roots.try_reserve_exact(root_count).is_err() {
            return Err(ResidentCallTracePlanPreparationFailure::Retry(self));
        }
        match self.kind {
            ResidentCallTraceRecipeKind::PortReceive { message }
            | ResidentCallTraceRecipeKind::PortSendMessage { message, .. } => roots.push(message),
            ResidentCallTraceRecipeKind::PortClosed { reason } => roots.push(reason),
            ResidentCallTraceRecipeKind::Spawn { arguments, .. } => roots.push(arguments),
            ResidentCallTraceRecipeKind::Call {
                arguments, result, ..
            } => {
                roots.extend(arguments);
                roots.extend(result);
            }
            ResidentCallTraceRecipeKind::Return { value, .. } => roots.extend(value),
            ResidentCallTraceRecipeKind::ExceptionFrom { value, .. } => roots.push(value),
            ResidentCallTraceRecipeKind::Relationship {
                target: ResidentRelationshipTraceTarget::Owned(value),
                ..
            } => roots.push(value),
            _ => {}
        }
        Ok((roots, plan, self.tracee, timestamp, shape))
    }

    pub(super) fn from_prepared_parts(
        roots: Vec<OwnedTerm>,
        tracee: ResidentTraceIdentity,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
        shape: ResidentCallTraceShape,
    ) -> Self {
        let kind = match shape {
            ResidentCallTraceShape::PortProcessEvent { operation, peer } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortProcessEvent { operation, peer }
            }
            ResidentCallTraceShape::PortSchedule {
                operation,
                location,
            } => {
                assert!(roots.is_empty(), "Port scheduling retains no graph role");
                ResidentCallTraceRecipeKind::PortSchedule {
                    operation,
                    location,
                }
            }
            ResidentCallTraceShape::PortNameEvent { operation, name } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortNameEvent { operation, name }
            }
            ResidentCallTraceShape::PortSendConnected { receiver } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortSendConnected { receiver }
            }
            ResidentCallTraceShape::PortSendClosed { receiver } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortSendClosed { receiver }
            }
            ResidentCallTraceShape::PortOpen { owner, driver_name } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::PortOpen { owner, driver_name }
            }
            ResidentCallTraceShape::PortClosed => {
                let mut roots = roots.into_iter();
                let reason = roots.next().expect("one Port closed reason is retained");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::PortClosed { reason }
            }
            ResidentCallTraceShape::PortSendMessage {
                receiver,
                recipient_exists,
            } => {
                let mut roots = roots.into_iter();
                let message = roots.next().expect("one exact Port SEND message");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::PortSendMessage {
                    receiver,
                    message,
                    recipient_exists,
                }
            }
            ResidentCallTraceShape::PortReceive => {
                let mut roots = roots.into_iter();
                let message = roots
                    .next()
                    .expect("one Port receive input message is retained");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::PortReceive { message }
            }
            ResidentCallTraceShape::Spawn {
                spawned,
                child,
                module,
                function,
            } => {
                let mut roots = roots.into_iter();
                let arguments = roots.next().expect("one spawn argument list is retained");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::Spawn {
                    spawned,
                    child,
                    module,
                    function,
                    arguments,
                }
            }
            ResidentCallTraceShape::GarbageCollection { operation, info } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::GarbageCollection { operation, info }
            }
            ResidentCallTraceShape::Schedule {
                operation,
                mfa,
                scheduler_id,
            } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::Schedule {
                    operation,
                    mfa,
                    scheduler_id,
                }
            }
            ResidentCallTraceShape::Call {
                module,
                function,
                arity,
                arguments,
                result,
            } => {
                let mut roots = roots.into_iter();
                let arguments =
                    arguments.then(|| roots.next().expect("one call argument root is retained"));
                let result =
                    result.then(|| roots.next().expect("one call result root is retained"));
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::Call {
                    module,
                    function,
                    arity,
                    arguments,
                    result,
                }
            }
            ResidentCallTraceShape::Return {
                module,
                function,
                arity,
                value,
            } => {
                let mut roots = roots.into_iter();
                let value = value.then(|| roots.next().expect("one return value root is retained"));
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::Return {
                    module,
                    function,
                    arity,
                    value,
                }
            }
            ResidentCallTraceShape::ExceptionFrom {
                module,
                function,
                arity,
                class,
            } => {
                let mut roots = roots.into_iter();
                let value = roots
                    .next()
                    .expect("one exception-from event retains its value root");
                debug_assert!(roots.next().is_none());
                ResidentCallTraceRecipeKind::ExceptionFrom {
                    module,
                    function,
                    arity,
                    class,
                    value,
                }
            }
            ResidentCallTraceShape::Name { name, registered } => {
                debug_assert!(roots.is_empty());
                ResidentCallTraceRecipeKind::Name { name, registered }
            }
            ResidentCallTraceShape::Relationship { operation, target } => {
                let target = match target {
                    Some(pid) => {
                        debug_assert!(roots.is_empty());
                        ResidentRelationshipTraceTarget::Pid(pid)
                    }
                    None => {
                        let mut roots = roots.into_iter();
                        let target = roots.next().expect("one authored relationship trace role");
                        debug_assert!(roots.next().is_none());
                        ResidentRelationshipTraceTarget::Owned(target)
                    }
                };
                ResidentCallTraceRecipeKind::Relationship { operation, target }
            }
        };
        Self {
            tracee,
            timestamp,
            kind,
        }
    }
}

impl ResidentExceptionFromTraceRecipe {
    /// Select the clock for the same unpublished exception event.
    #[doc(hidden)]
    pub fn select_timestamp(&mut self, timestamp: dreamvm_trace::message::TraceTimestampSnapshot) {
        self.inner.select_timestamp(timestamp);
    }

    /// Consume the exact exception source for a source-free IP port encoder.
    #[doc(hidden)]
    pub fn into_selected_port_parts(self) -> ResidentTracePortParts {
        self.inner.into_selected_port_parts()
    }

    /// Freeze one selected exception event and its exact reason owner.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new(
        tracee: dreamvm_term::Pid,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arity: u32,
        class: dreamvm_error::Class,
        value: OwnedTerm,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            inner: ResidentCallTraceRecipe {
                tracee: ResidentTraceIdentity::Process(tracee),
                timestamp,
                kind: ResidentCallTraceRecipeKind::ExceptionFrom {
                    module,
                    function,
                    arity,
                    class,
                    value,
                },
            },
        }
    }

    pub(crate) fn into_call_trace(self) -> ResidentCallTraceRecipe {
        self.inner
    }

    pub(crate) fn from_call_trace(inner: ResidentCallTraceRecipe) -> Self {
        debug_assert!(matches!(
            inner.kind,
            ResidentCallTraceRecipeKind::ExceptionFrom { .. }
        ));
        Self { inner }
    }
}

impl std::fmt::Debug for ResidentExitTraceRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentExitTraceRecipe")
            .field("tracee", &self.tracee)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Failure to prebuild one selected process-exit trace recipe.
#[doc(hidden)]
pub struct ResidentExitTraceRecipeFailure {
    pub(super) reason: OwnedTerm,
}

pub(super) enum ResidentExitTracePlanPreparationFailure {
    Retry(ResidentExitTraceRecipe),
    Fatal(ResidentExitTraceRecipe),
}

pub(super) enum ResidentExitTracePublicationPreparationFailure {
    Retry(ResidentExitTraceRecipe),
    Fatal(ResidentExitTraceRecipe),
}

impl ResidentExitTraceRecipeFailure {
    /// Recover the exact unconsumed trace reason.
    #[doc(hidden)]
    pub fn into_reason(self) -> OwnedTerm {
        self.reason
    }
}

impl ResidentExitTraceRecipe {
    /// Bind one exact selected reason to its destination-built exit event.
    #[doc(hidden)]
    pub fn new(
        reason: OwnedTerm,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        Self {
            reason,
            tracee,
            timestamp,
        }
    }

    pub(super) fn into_reason(self) -> OwnedTerm {
        self.reason
    }

    pub(super) fn into_prepared_parts(
        self,
    ) -> Result<
        (
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
            dreamvm_term::Pid,
            dreamvm_trace::message::TraceTimestampSnapshot,
        ),
        ResidentExitTracePlanPreparationFailure,
    > {
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let timestamp = self.timestamp;
        let plan_tracee = self.tracee.clone();
        let plan = match PreparedTermBuildPlan::build(1, move |builder, roots| {
            let tag = builder.atom(erly_symbols::Atom::known(
                if matches!(timestamp, TraceTimestampSnapshot::None) {
                    "trace"
                } else {
                    "trace_ts"
                },
            ))?;
            let tracee = builder.pid(plan_tracee)?;
            let exit = builder.atom(erly_symbols::Atom::known("exit"))?;
            let reason = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let event = match timestamp {
                TraceTimestampSnapshot::None => builder.tuple(&[tag, tracee, exit, reason])?,
                TraceTimestampSnapshot::Now {
                    mega_seconds,
                    seconds,
                    microseconds,
                } => {
                    let mega_seconds = builder.signed_integer(mega_seconds)?;
                    let seconds = builder.signed_integer(seconds)?;
                    let microseconds = builder.signed_integer(microseconds)?;
                    let timestamp = builder.tuple(&[mega_seconds, seconds, microseconds])?;
                    builder.tuple(&[tag, tracee, exit, reason, timestamp])?
                }
                TraceTimestampSnapshot::Monotonic(time) => {
                    let timestamp = builder.signed_integer(time)?;
                    builder.tuple(&[tag, tracee, exit, reason, timestamp])?
                }
                TraceTimestampSnapshot::StrictMonotonic { time, unique } => {
                    let time = builder.signed_integer(time)?;
                    let unique = builder.signed_integer(unique)?;
                    let timestamp = builder.tuple(&[time, unique])?;
                    builder.tuple(&[tag, tracee, exit, reason, timestamp])?
                }
            };
            builder.select_result(event)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentExitTracePlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentExitTracePlanPreparationFailure::Fatal(self)),
        };
        let mut reasons = Vec::new();
        if reasons.try_reserve_exact(1).is_err() {
            return Err(ResidentExitTracePlanPreparationFailure::Retry(self));
        }
        reasons.push(self.reason);
        Ok((reasons, plan, self.tracee, timestamp))
    }

    pub(super) fn from_prepared_parts(
        reason: Vec<OwnedTerm>,
        tracee: dreamvm_term::Pid,
        timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    ) -> Self {
        let mut reasons = reason.into_iter();
        let reason = reasons
            .next()
            .expect("one exit trace retains one selected reason");
        debug_assert!(reasons.next().is_none());
        Self {
            reason,
            tracee,
            timestamp,
        }
    }
}

impl std::fmt::Debug for ResidentSystemTaskReplyRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::SystemTask { .. } => "SystemTaskReply",
            Self::SuspensionTag { .. } => "SuspensionTagReply",
            Self::ProcessFlag { .. } => "ProcessFlagReply",
        })
    }
}

/// Failure to prebuild one selected system-task reply recipe.
#[doc(hidden)]
pub struct ResidentSystemTaskReplyRecipeFailure {
    pub(super) request_id: OwnedTerm,
}

pub(super) enum ResidentSystemTaskReplyPlanPreparationFailure {
    Retry(ResidentSystemTaskReplyRecipe),
    Fatal(ResidentSystemTaskReplyRecipe),
}

pub(super) enum ResidentSystemTaskReplyPublicationPreparationFailure {
    Retry(ResidentSystemTaskReplyRecipe),
    Fatal(ResidentSystemTaskReplyRecipe),
}

impl ResidentSystemTaskReplyRecipeFailure {
    /// Recover the exact unconsumed request identifier.
    #[doc(hidden)]
    pub fn into_request_id(self) -> OwnedTerm {
        self.request_id
    }
}

impl ResidentSystemTaskReplyRecipe {
    /// Prepare the exact `{Tag, RequestId, Result}` destination build.
    #[doc(hidden)]
    pub fn try_new(
        request_id: OwnedTerm,
        kind: &SystemTaskKind,
        result: bool,
    ) -> Result<Self, ResidentSystemTaskReplyRecipeFailure> {
        let tag = match kind {
            SystemTaskKind::GarbageCollect { .. } => erly_symbols::Atom::known("garbage_collect"),
            SystemTaskKind::CheckProcessCode { .. } => {
                erly_symbols::Atom::known("check_process_code")
            }
        };
        Ok(Self::SystemTask {
            request_id,
            tag,
            result,
        })
    }

    pub(super) fn into_request_id(self) -> OwnedTerm {
        match self {
            Self::SystemTask { request_id, .. } | Self::SuspensionTag { request_id, .. } => {
                request_id
            }
            Self::ProcessFlag { .. } => {
                unreachable!("a rootless flag reply has no owned request identifier")
            }
        }
    }

    pub(super) fn into_prepared_parts(
        self,
    ) -> Result<
        (
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
            erly_symbols::Atom,
            ResidentSystemTaskReplyResult,
        ),
        ResidentSystemTaskReplyPlanPreparationFailure,
    > {
        let (tag, result, roots_len) = match &self {
            Self::SystemTask { tag, result, .. } => (
                tag.clone(),
                ResidentSystemTaskReplyResult::SystemTask(*result),
                1,
            ),
            Self::SuspensionTag { status, .. } => (
                erly_symbols::Atom::known("system"),
                ResidentSystemTaskReplyResult::SuspensionTag(status.clone()),
                1,
            ),
            Self::ProcessFlag {
                reference,
                previous,
                inputs,
            } => {
                assert!(
                    inputs.is_none(),
                    "flag input retirement precedes reply materialization"
                );
                (
                    erly_symbols::Atom::known("system"),
                    ResidentSystemTaskReplyResult::ProcessFlag {
                        reference: reference.clone(),
                        previous: *previous,
                    },
                    0,
                )
            }
        };
        let plan = match PreparedTermBuildPlan::build(roots_len, |builder, roots| {
            let reply = match &result {
                ResidentSystemTaskReplyResult::ProcessFlag {
                    reference,
                    previous,
                } => {
                    let reference = builder.reference(reference.clone())?;
                    let value = match previous {
                        Some(depth) => builder.unsigned_integer(*depth as u64)?,
                        None => builder.atom(erly_symbols::Atom::known("badarg"))?,
                    };
                    builder.tuple(&[reference, value])?
                }
                ResidentSystemTaskReplyResult::SystemTask(value) => {
                    let tag = builder.atom(tag.clone())?;
                    let request_id = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let value = builder.atom(erly_symbols::Atom::known(if *value {
                        "true"
                    } else {
                        "false"
                    }))?;
                    builder.tuple(&[tag, request_id, value])?
                }
                ResidentSystemTaskReplyResult::SuspensionTag(status) => {
                    let request_id = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let value = builder.atom(status.clone())?;
                    builder.tuple(&[request_id, value])?
                }
            };
            builder.select_result(reply)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Err(ResidentSystemTaskReplyPlanPreparationFailure::Retry(self));
            }
            Err(_) => return Err(ResidentSystemTaskReplyPlanPreparationFailure::Fatal(self)),
        };
        let mut request_ids = Vec::new();
        if request_ids.try_reserve_exact(roots_len).is_err() {
            return Err(ResidentSystemTaskReplyPlanPreparationFailure::Retry(self));
        }
        match self {
            Self::SystemTask { request_id, .. } | Self::SuspensionTag { request_id, .. } => {
                request_ids.push(request_id)
            }
            Self::ProcessFlag { .. } => {}
        }
        Ok((request_ids, plan, tag, result))
    }

    pub(super) fn from_prepared_parts(
        request_id: Vec<OwnedTerm>,
        tag: erly_symbols::Atom,
        result: ResidentSystemTaskReplyResult,
    ) -> Self {
        let mut request_ids = request_id.into_iter();
        let recipe = match result {
            ResidentSystemTaskReplyResult::ProcessFlag {
                reference,
                previous,
            } => Self::ProcessFlag {
                reference,
                previous,
                inputs: None,
            },
            ResidentSystemTaskReplyResult::SystemTask(result) => Self::SystemTask {
                request_id: request_ids
                    .next()
                    .expect("one system reply retains its request identifier"),
                tag,
                result,
            },
            ResidentSystemTaskReplyResult::SuspensionTag(status) => Self::SuspensionTag {
                request_id: request_ids
                    .next()
                    .expect("one tag reply retains its request identifier"),
                status,
            },
        };
        debug_assert!(request_ids.next().is_none());
        recipe
    }
}
