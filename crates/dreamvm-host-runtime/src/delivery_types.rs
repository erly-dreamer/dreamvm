#![forbid(unsafe_code)]

//! Pure-Rust process delivery, reply, monitor, and exit vocabulary when `feature = "fiber"`
//! (`dreamvm-fiber` / `corosensei`) is disabled.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_DOWN, AtomTable, BrandWord, HDR_LOCAL_REF, HDR_SUBTAG_MASK, HDR_TUPLE, NodeIdentityTable,
    RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm_nif::ExceptionClass;
use dreamvm_nif::core_codec::{
    BeamDecode, CoreDecodeError, CoreEncodeError, DecodeFailure, OwnedTerm, TurnByteScratch,
    TurnDecoder,
};
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

/// Default coroutine stack size constant (`1 MiB`).
pub const DEFAULT_STACK_BYTES: usize = 1024 * 1024;

/// A process exit reason: an [`OwnedTerm`], or an atom given as [`Atom`] or text.
pub trait IntoStopReason {
    /// The reason as a term.
    fn into_stop_reason(self) -> OwnedTerm;
}

impl IntoStopReason for OwnedTerm {
    fn into_stop_reason(self) -> OwnedTerm {
        self
    }
}

impl IntoStopReason for Atom {
    fn into_stop_reason(self) -> OwnedTerm {
        OwnedTerm::from_atom(self)
    }
}

impl IntoStopReason for &Atom {
    fn into_stop_reason(self) -> OwnedTerm {
        OwnedTerm::from_atom(self.clone())
    }
}

impl IntoStopReason for &str {
    fn into_stop_reason(self) -> OwnedTerm {
        OwnedTerm::from_atom(Atom::known(self))
    }
}

impl IntoStopReason for String {
    fn into_stop_reason(self) -> OwnedTerm {
        self.as_str().into_stop_reason()
    }
}

/// Accepted exit-reason types for [`FiberExit::stop`] and [`FiberExit::shutdown`].
pub trait IntoFiberExitReason {
    /// Convert into an exit reason atom name.
    fn into_fiber_exit_reason(self) -> String;
}

impl IntoFiberExitReason for &str {
    fn into_fiber_exit_reason(self) -> String {
        self.to_owned()
    }
}

impl IntoFiberExitReason for String {
    fn into_fiber_exit_reason(self) -> String {
        self
    }
}

impl IntoFiberExitReason for Atom {
    fn into_fiber_exit_reason(self) -> String {
        self.as_str().to_owned()
    }
}

impl IntoFiberExitReason for &Atom {
    fn into_fiber_exit_reason(self) -> String {
        self.as_str().to_owned()
    }
}

impl IntoFiberExitReason for OwnedTerm {
    fn into_fiber_exit_reason(self) -> String {
        self.as_portable_atom()
            .map(|a| a.as_str().to_owned())
            .unwrap_or_else(|| "stopped".to_owned())
    }
}

/// Explicit exit reason returned by a process body (`Err(FiberExit)`).
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
#[error("fiber exited with reason '{reason_atom}'")]
pub struct FiberExit {
    /// Canonical exit reason atom name.
    pub reason_atom: String,
}

impl FiberExit {
    /// Normal OTP process exit (`:normal`).
    #[must_use]
    pub fn normal() -> Self {
        Self {
            reason_atom: "normal".to_owned(),
        }
    }

    /// Orderly OTP shutdown exit (`:shutdown`).
    #[must_use]
    pub fn shutdown(detail: impl IntoFiberExitReason) -> Self {
        let s = detail.into_fiber_exit_reason();
        Self {
            reason_atom: if s.is_empty() {
                "shutdown".to_owned()
            } else {
                s
            },
        }
    }

    /// Abnormal stop with an explicit reason (`&str`, `String`, `Atom`, or `OwnedTerm`).
    #[must_use]
    pub fn stop(reason: impl IntoFiberExitReason) -> Self {
        Self {
            reason_atom: reason.into_fiber_exit_reason(),
        }
    }
}

impl From<&str> for FiberExit {
    fn from(s: &str) -> Self {
        Self::stop(s)
    }
}

impl From<String> for FiberExit {
    fn from(s: String) -> Self {
        Self::stop(s)
    }
}

impl From<Atom> for FiberExit {
    fn from(a: Atom) -> Self {
        Self::stop(a.as_str())
    }
}

/// Why a link, monitor, exit, or timer operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ProcessEffectError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// `link/1` to a process that does not exist, from a process that does not trap exits.
    #[error("process {pid} does not exist")]
    NoProcess {
        /// The missing process.
        pid: ErlPid,
    },
    /// The process is on another node and this VM has no distribution.
    #[error("{pid} is on another node")]
    RemoteUnsupported {
        /// The remote process.
        pid: ErlPid,
    },
    /// The timer reference was not created by this VM.
    #[error("timer {0:?} does not belong to this VM")]
    ForeignTimer(ErlRef),
    /// The timer message or exit reason could not be encoded.
    #[error("encode error: {0}")]
    Encode(#[source] CoreEncodeError),
}

/// A monitor from a process context's `monitor`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProcessMonitor {
    reference: ErlRef,
    target: ErlPid,
    id: u64,
    target_raw: RawWord,
}

impl ProcessMonitor {
    /// A monitor of `target` (`target_raw` on this VM) under kernel reference `id`.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(reference: ErlRef, target: ErlPid, id: u64, target_raw: RawWord) -> Self {
        Self {
            reference,
            target,
            id,
            target_raw,
        }
    }

    /// The monitor reference.
    #[must_use]
    pub const fn reference(&self) -> &ErlRef {
        &self.reference
    }

    /// The monitored process.
    #[must_use]
    pub const fn target(&self) -> &ErlPid {
        &self.target
    }

    /// The kernel reference id behind [`Self::reference`].
    #[doc(hidden)]
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// The monitored process's pid word on this VM.
    #[doc(hidden)]
    #[must_use]
    pub const fn target_raw(&self) -> RawWord {
        self.target_raw
    }
}

/// Host-supplied one-shot timer service (`send_after`, `start_timer`, `read_timer`, `cancel_timer`).
#[allow(dead_code)]
pub trait FiberTimerProvider: Send + Sync {
    /// Arm a one-shot timer delivering `payload` (or `{timeout, Ref, payload}`) after `delay`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError`] if the VM has stopped or `payload` cannot be wrapped.
    fn arm_timer(
        &self,
        dest: FiberDest,
        delay: Duration,
        payload: DetachedTermSlab,
        wrap_timeout_tuple: bool,
    ) -> Result<ErlRef, FiberSendError>;

    /// Return remaining duration on `timer_ref`, or `Ok(None)` if already fired or cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError::VmStopped`] if the VM has stopped.
    fn read_timer(&self, timer_ref: &ErlRef) -> Result<Option<Duration>, FiberSendError>;

    /// Cancel `timer_ref`, returning its remaining duration or `Ok(None)` if already expired.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError::VmStopped`] if the VM has stopped.
    fn cancel_timer(&self, timer_ref: &ErlRef) -> Result<Option<Duration>, FiberSendError>;
}

/// Destination accepted by process send, call, link, monitor, and exit verbs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FiberDest {
    /// Immediate local `RawWord` PID.
    RawPid(RawWord),
    /// Canonical `erly_symbols::Pid`.
    Pid(ErlPid),
    /// Locally registered process name.
    Named(String),
}

impl From<RawWord> for FiberDest {
    fn from(w: RawWord) -> Self {
        Self::RawPid(w)
    }
}

impl From<ErlPid> for FiberDest {
    fn from(p: ErlPid) -> Self {
        Self::Pid(p)
    }
}

impl From<&ErlPid> for FiberDest {
    fn from(p: &ErlPid) -> Self {
        Self::Pid(p.clone())
    }
}

impl From<&str> for FiberDest {
    fn from(s: &str) -> Self {
        Self::Named(s.to_owned())
    }
}

impl From<String> for FiberDest {
    fn from(s: String) -> Self {
        Self::Named(s)
    }
}

impl From<Atom> for FiberDest {
    fn from(a: Atom) -> Self {
        Self::Named(a.as_str().to_owned())
    }
}

impl From<&Atom> for FiberDest {
    fn from(a: &Atom) -> Self {
        Self::Named(a.as_str().to_owned())
    }
}

/// Caller routing tag extracted from a `$gen_call` envelope (`{ClientPid, Tag}`).
pub struct ReplyTo {
    /// Canonical caller PID.
    pub client_pid: ErlPid,
    /// Immediate local caller `RawWord`, or `RawWord::nil()` for a caller on another node.
    pub raw_client: RawWord,
    /// Direct local/alias reference ID when `Tag` is `Ref` or `[alias | Ref]`.
    pub tag_ref_id: Option<u64>,
    /// Exact `Tag` term echoed in `{Tag, Reply}`.
    pub tag: dreamvm_core_actor::DetachedTerm,
}

impl std::fmt::Debug for ReplyTo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplyTo")
            .field("client_pid", &self.client_pid)
            .field("tag_ref_id", &self.tag_ref_id)
            .finish_non_exhaustive()
    }
}

/// Monitored entity reported in a `'DOWN'` message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownObject {
    /// Monitored by PID (`{'DOWN', Ref, process, Pid, Reason}`).
    Pid(ErlPid),
    /// Monitored by `{RegName, Node}` (`{'DOWN', Ref, process, {Name, Node}, Reason}`).
    Named {
        /// Registered process name.
        name: Atom,
        /// Node hosting the registered name.
        node: Atom,
    },
}

/// Classified OTP mailbox message delivered to a receive-loop process home.
pub enum Delivery<T> {
    /// Synchronous OTP `{'$gen_call', From, Msg}` request.
    Call {
        /// Decoded request payload.
        msg: T,
        /// Caller reply handle for `reply(from, value)`.
        from: ReplyTo,
    },
    /// Asynchronous OTP `{'$gen_cast', Msg}` message.
    Cast(T),
    /// Plain mailbox message decoded as `T`.
    Info(T),
    /// Trapped exit signal `{'EXIT', Pid, Reason}` (`trap_exit(true)`).
    Exit {
        /// Exiting linked peer PID.
        pid: ErlPid,
        /// Optional exit reason atom name.
        reason_atom: Option<String>,
        /// Exact detached exit reason term.
        reason: OwnedTerm,
    },
    /// Process monitor notification `{'DOWN', Ref, process, Object, Reason}`.
    Down {
        /// Monitor reference returned by `monitor`.
        mref: ErlRef,
        /// Monitored process PID or `{Name, Node}`.
        object: DownObject,
        /// Optional exit reason atom name.
        reason_atom: Option<String>,
        /// Exact detached exit reason term.
        reason: OwnedTerm,
    },
    /// `{nodeup, Node}` or `{nodeup, Node, Info}` from `net_kernel:monitor_nodes/1,2`.
    NodeUp {
        /// The node that connected.
        node: NodeName,
        /// What the subscription asked to include.
        info: NodeInfo,
    },
    /// `{nodedown, Node}` or `{nodedown, Node, Info}` from `net_kernel:monitor_nodes/1,2`.
    NodeDown {
        /// The node that disconnected.
        node: NodeName,
        /// What the subscription asked to include.
        info: NodeInfo,
        /// `nodedown_reason`, when requested.
        reason: Option<NodeDownReason>,
    },
    /// `{Ref, join, Group, Pids}` from `pg:monitor/1,2` or `pg:monitor_scope/0,1`.
    PgJoin {
        /// The reference the monitor call returned.
        monitor: ErlRef,
        /// The group the pids joined.
        group: OwnedTerm,
        /// The pids that joined.
        pids: Vec<ErlPid>,
    },
    /// `{Ref, leave, Group, Pids}` from `pg:monitor/1,2` or `pg:monitor_scope/0,1`.
    PgLeave {
        /// The reference the monitor call returned.
        monitor: ErlRef,
        /// The group the pids left.
        group: OwnedTerm,
        /// The pids that left.
        pids: Vec<ErlPid>,
    },
    /// An OS signal this process trapped with its context's `trap_signal`.
    Signal(dreamvm_resources::os_signal::OsSignal),
    /// Message that did not match `T` or any recognized system envelope.
    Foreign(OwnedTerm),
}

/// The `Info` of a `nodeup` or `nodedown` message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeInfo {
    /// `connection_id`, when requested.
    pub connection_id: Option<i64>,
    /// `node_type`, when requested.
    pub node_type: Option<NodeType>,
}

/// A connected node's `node_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeType {
    /// A visible node.
    Visible,
    /// A hidden node.
    Hidden,
}

/// A `nodedown_reason`.
#[derive(Clone, Debug)]
pub enum NodeDownReason {
    /// `connection_setup_failed`.
    ConnectionSetupFailed,
    /// `no_network`.
    NoNetwork,
    /// `net_kernel_terminated`.
    NetKernelTerminated,
    /// `shutdown`.
    Shutdown,
    /// `connection_closed`.
    ConnectionClosed,
    /// `disconnect`.
    Disconnect,
    /// `net_tick_timeout`.
    NetTickTimeout,
    /// `send_net_tick_failed`.
    SendNetTickFailed,
    /// `get_status_failed`.
    GetStatusFailed,
    /// Any other reason term.
    Other(OwnedTerm),
}

impl NodeDownReason {
    fn from_term(reason: OwnedTerm) -> Self {
        match reason.as_atom().as_ref().map(Atom::as_str) {
            Some("connection_setup_failed") => Self::ConnectionSetupFailed,
            Some("no_network") => Self::NoNetwork,
            Some("net_kernel_terminated") => Self::NetKernelTerminated,
            Some("shutdown") => Self::Shutdown,
            Some("connection_closed") => Self::ConnectionClosed,
            Some("disconnect") => Self::Disconnect,
            Some("net_tick_timeout") => Self::NetTickTimeout,
            Some("send_net_tick_failed") => Self::SendNetTickFailed,
            Some("get_status_failed") => Self::GetStatusFailed,
            _ => Self::Other(reason),
        }
    }
}

fn classify_kernel_event<'a, 'turn, T>(
    dec: &TurnDecoder<'a, 'turn>,
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    bw: BrandWord<'turn>,
) -> Option<Delivery<T>> {
    let first = read.tuple_element_1based(bw, 1)?;
    let second = read.tuple_element_1based(bw, 2)?;
    let third = read.tuple_element_1based(bw, 3);
    if let Ok(event) = Atom::decode_beam(dec, first)
        && matches!(event.as_str(), "nodeup" | "nodedown")
    {
        if read.tuple_element_1based(bw, 4).is_some() {
            return None;
        }
        let node = NodeName::from_atom(Atom::decode_beam(dec, second).ok()?).ok()?;
        let mut entries: Vec<(Atom, OwnedTerm)> = match third {
            None => Vec::new(),
            Some(info) => match BTreeMap::<Atom, OwnedTerm>::decode_beam(dec, info) {
                Ok(map) => map.into_iter().collect(),
                Err(_) => Vec::<(Atom, OwnedTerm)>::decode_beam(dec, info).ok()?,
            },
        };
        let mut take = |key: &str| {
            let at = entries.iter().position(|(k, _)| k.as_str() == key)?;
            Some(entries.swap_remove(at).1)
        };
        let info = NodeInfo {
            connection_id: take("connection_id").and_then(|id| id.decode::<i64>().ok()),
            node_type: take("node_type").and_then(|kind| kind.as_atom()).and_then(
                |kind| match kind.as_str() {
                    "visible" => Some(NodeType::Visible),
                    "hidden" => Some(NodeType::Hidden),
                    _ => None,
                },
            ),
        };
        return Some(if event.as_str() == "nodeup" {
            Delivery::NodeUp { node, info }
        } else {
            Delivery::NodeDown {
                node,
                info,
                reason: take("nodedown_reason").map(NodeDownReason::from_term),
            }
        });
    }
    let monitor = ErlRef::decode_beam(dec, first).ok()?;
    let event = Atom::decode_beam(dec, second).ok()?;
    let group = OwnedTerm::decode_beam(dec, third?).ok()?;
    let pids = Vec::<ErlPid>::decode_beam(dec, read.tuple_element_1based(bw, 4)?).ok()?;
    if read.tuple_element_1based(bw, 5).is_some() {
        return None;
    }
    match event.as_str() {
        "join" => Some(Delivery::PgJoin {
            monitor,
            group,
            pids,
        }),
        "leave" => Some(Delivery::PgLeave {
            monitor,
            group,
            pids,
        }),
        _ => None,
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Delivery<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call { msg, from } => f
                .debug_struct("Call")
                .field("msg", msg)
                .field("from", from)
                .finish(),
            Self::Cast(msg) => f.debug_tuple("Cast").field(msg).finish(),
            Self::Info(msg) => f.debug_tuple("Info").field(msg).finish(),
            Self::Exit {
                pid, reason_atom, ..
            } => f
                .debug_struct("Exit")
                .field("pid", pid)
                .field("reason_atom", reason_atom)
                .finish_non_exhaustive(),
            Self::Down {
                mref,
                object,
                reason_atom,
                ..
            } => f
                .debug_struct("Down")
                .field("mref", mref)
                .field("object", object)
                .field("reason_atom", reason_atom)
                .finish_non_exhaustive(),
            Self::NodeUp { node, info } => f
                .debug_struct("NodeUp")
                .field("node", node)
                .field("info", info)
                .finish(),
            Self::NodeDown { node, info, reason } => f
                .debug_struct("NodeDown")
                .field("node", node)
                .field("info", info)
                .field("reason", reason)
                .finish(),
            Self::PgJoin { monitor, pids, .. } => f
                .debug_struct("PgJoin")
                .field("monitor", monitor)
                .field("pids", pids)
                .finish_non_exhaustive(),
            Self::PgLeave { monitor, pids, .. } => f
                .debug_struct("PgLeave")
                .field("monitor", monitor)
                .field("pids", pids)
                .finish_non_exhaustive(),
            Self::Signal(signal) => f.debug_tuple("Signal").field(signal).finish(),
            Self::Foreign(_) => f.write_str("Foreign(..)"),
        }
    }
}

/// Timeout error returned by `recv_timeout`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
#[error("receive timed out")]
pub struct RecvTimeout;

/// Errors produced by process send, cast, reply, link, unlink, monitor, and exit operations.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub enum FiberSendError {
    /// Target VM or process has shut down.
    #[error("VM or process is stopped")]
    VmStopped,
    /// Target registered name or PID is not alive (`noproc`).
    #[error("destination process is not alive (noproc)")]
    NoProc,
    /// The pid belongs to another node and this VM has no distribution.
    #[error("{pid} is on another node and needs distribution")]
    RemoteUnsupported {
        /// The pid.
        pid: ErlPid,
    },
    /// Outgoing term failed `BeamEncode`.
    #[error("encode error: {0}")]
    Encode(CoreEncodeError),
}

/// Errors produced by synchronous call operations.
#[derive(thiserror::Error)]
pub enum FiberCallError {
    /// Target VM or process has shut down.
    #[error("VM or process is stopped")]
    VmStopped,
    /// Process attempted to `$gen_call` its own PID (`calling_self`).
    #[error("process attempted to gen_call itself (calling_self)")]
    CallingSelf,
    /// The server was gone or exited before replying: `noproc`, or its exit reason.
    #[error("server is down: {0:?}")]
    ServerDown(OwnedTerm),
    /// Call deadline expired before a reply arrived.
    #[error("call timed out")]
    Timeout,
    /// Request failed `BeamEncode`.
    #[error("request encode error: {0}")]
    Encode(CoreEncodeError),
    /// Reply failed `BeamDecode`.
    #[error("reply decode error: {0}")]
    Decode(CoreDecodeError),
}

impl std::fmt::Debug for FiberCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VmStopped => f.write_str("VmStopped"),
            Self::CallingSelf => f.write_str("CallingSelf"),
            Self::ServerDown(reason) => f.debug_tuple("ServerDown").field(reason).finish(),
            Self::Timeout => f.write_str("Timeout"),
            Self::Encode(e) => f.debug_tuple("Encode").field(e).finish(),
            Self::Decode(e) => f.debug_tuple("Decode").field(e).finish(),
        }
    }
}

/// Why a process could not trap an OS signal.
#[derive(Debug, thiserror::Error)]
pub enum TrapSignalError {
    /// This VM does not own the process's OS signals (`VmConfig::os_signals`).
    #[error("this VM does not own the process's OS signals")]
    NotOwner,
    /// No process can catch the signal (`SIGSTOP`).
    #[error("{0:?} cannot be caught")]
    Uncatchable(dreamvm_resources::os_signal::OsSignal),
    /// This system cannot manage the signal.
    #[error("{0:?} is not supported here")]
    Unsupported(dreamvm_resources::os_signal::OsSignal),
    /// The operating system refused the handler.
    #[error("cannot install the signal handler: {0}")]
    Install(#[source] std::io::Error),
}

impl From<dreamvm_resources::os_signal::SetError> for TrapSignalError {
    fn from(error: dreamvm_resources::os_signal::SetError) -> Self {
        match error {
            dreamvm_resources::os_signal::SetError::NotOwner => Self::NotOwner,
            dreamvm_resources::os_signal::SetError::Uncatchable(signal) => {
                Self::Uncatchable(signal)
            }
            dreamvm_resources::os_signal::SetError::Unsupported(signal) => {
                Self::Unsupported(signal)
            }
            dreamvm_resources::os_signal::SetError::Install(error) => Self::Install(error),
        }
    }
}

/// Errors produced by BEAM `apply` and `eval` operations.
#[derive(thiserror::Error)]
pub enum FiberApplyError {
    /// Current runtime was built or started without a `.beam` execution engine.
    #[error("BEAM execution engine is unavailable")]
    BeamUnavailable,
    /// Target VM or process has shut down.
    #[error("VM or process is stopped")]
    VmStopped,
    /// Module name is not a valid BEAM atom.
    #[error("invalid module name {name:?}: {source}")]
    InvalidModuleName {
        /// Rejected module string.
        name: String,
        /// Underlying atom validation failure.
        #[source]
        source: erly_symbols::AtomError,
    },
    /// Function name is not a valid BEAM atom.
    #[error("invalid function name {name:?}: {source}")]
    InvalidFunctionName {
        /// Rejected function string.
        name: String,
        /// Underlying atom validation failure.
        #[source]
        source: erly_symbols::AtomError,
    },
    /// Target `M:F/A` is not exported.
    #[error("undef: {module}:{function}/{arity} is not exported")]
    Undef {
        /// Module name.
        module: String,
        /// Function name.
        function: String,
        /// Arity.
        arity: u32,
    },
    /// Cohort tuple arity did not match `Mfa.arity`.
    #[error(
        "arity mismatch calling {module}:{function}/{expected}: cohort supplied {got} argument(s)"
    )]
    ArityMismatch {
        /// Module name.
        module: String,
        /// Function name.
        function: String,
        /// Expected `Mfa.arity`.
        expected: u32,
        /// Supplied cohort arity.
        got: u32,
    },
    /// Isolated `eval` deadline elapsed and its runner was killed.
    #[error("eval timed out")]
    Timeout,
    /// Target `.beam` function raised an uncaught exception.
    #[error("caught BEAM exception ({class}:{reason:?})")]
    Caught {
        /// Exception class (`Error`, `Exit`, or `Throw`).
        class: ExceptionClass,
        /// The exact exception reason.
        reason: OwnedTerm,
    },
    /// Argument failed `BeamEncode`.
    #[error("argument encode error: {0}")]
    Encode(CoreEncodeError),
    /// Return value failed `BeamDecode`.
    #[error("return decode error: {0}")]
    Decode(CoreDecodeError),
    /// Return value failed `BeamDecode`; retains the exact [`OwnedTerm`] and field path.
    #[error("return decode error: {0}")]
    ResultDecode(DecodeFailure),
}

impl FiberApplyError {
    /// Borrow the source-preserving [`DecodeFailure`] when this error is [`Self::ResultDecode`].
    #[must_use]
    pub const fn decode_failure(&self) -> Option<&DecodeFailure> {
        match self {
            Self::ResultDecode(failure) => Some(failure),
            _ => None,
        }
    }
}

impl std::fmt::Debug for FiberApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeamUnavailable => f.write_str("BeamUnavailable"),
            Self::VmStopped => f.write_str("VmStopped"),
            Self::Undef {
                module,
                function,
                arity,
            } => f
                .debug_struct("Undef")
                .field("module", module)
                .field("function", function)
                .field("arity", arity)
                .finish(),
            Self::ArityMismatch {
                module,
                function,
                expected,
                got,
            } => f
                .debug_struct("ArityMismatch")
                .field("module", module)
                .field("function", function)
                .field("expected", expected)
                .field("got", got)
                .finish(),
            Self::Timeout => f.write_str("Timeout"),
            Self::InvalidModuleName { name, source } => f
                .debug_struct("InvalidModuleName")
                .field("name", name)
                .field("source", source)
                .finish(),
            Self::InvalidFunctionName { name, source } => f
                .debug_struct("InvalidFunctionName")
                .field("name", name)
                .field("source", source)
                .finish(),
            Self::Caught { class, reason } => f
                .debug_struct("Caught")
                .field("class", class)
                .field("reason", reason)
                .finish(),
            Self::Encode(e) => f.debug_tuple("Encode").field(e).finish(),
            Self::Decode(e) => f.debug_tuple("Decode").field(e).finish(),
            Self::ResultDecode(failure) => f.debug_tuple("ResultDecode").field(failure).finish(),
        }
    }
}

fn subterm_to_slab(owner: &mut RegionOwner, raw: RawWord) -> Option<DetachedTermSlab> {
    owner
        .with_heap_mut(|h| DetachedTermSlab::from_heap(h, raw).ok())
        .and_then(|(opt, _)| opt)
}

fn materialize_slab_into_owner(
    owner: &mut RegionOwner,
    slab: &DetachedTermSlab,
) -> Option<RawWord> {
    loop {
        let saved_top = owner.young_top;
        let saved_vheap = owner.bin_vheap_young;
        let saved_gc = owner.needs_gc;
        let out = owner.with_heap_mut(|h| slab.copy_into_heap(h).ok())?;
        match out {
            (Some(w), None) => return Some(w),
            (_, Some(ov)) => {
                owner.young_top = saved_top;
                owner.bin_vheap_young = saved_vheap;
                owner.needs_gc = saved_gc;
                owner.grow_young(ov.words.len() + 64);
            }
            (None, None) => return None,
        }
    }
}

fn extract_local_or_alias_ref_id<'turn>(
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    bw: BrandWord<'turn>,
    alias_atom: Option<u32>,
) -> Option<u64> {
    let raw = bw.raw();
    if raw.tag() == TAG_BOXED {
        let rs = read.space_slice(raw.0);
        let ri = raw.ptr_index();
        if rs
            .get(ri)
            .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF)
        {
            return rs.get(ri + 1).map(|w| w.0);
        }
    } else if raw.tag() == TAG_CONS
        && let Some(a_atom) = alias_atom
        && let Some((head, tail)) = read.as_cons(bw)
        && head.as_atom() == Some(a_atom)
    {
        let candidate = if tail.raw().tag() == TAG_CONS {
            read.as_cons(tail).map(|(h2, _)| h2).unwrap_or(tail)
        } else {
            tail
        };
        if candidate.raw().tag() == TAG_BOXED {
            let rs = read.space_slice(candidate.raw().0);
            let ri = candidate.raw().ptr_index();
            if rs
                .get(ri)
                .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF)
            {
                return rs.get(ri + 1).map(|w| w.0);
            }
        }
    }
    None
}

fn lookup_existing_atom(atoms: &AtomTable, target: &str) -> Option<u32> {
    atoms.with_read_slice(|slice| {
        slice
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(idx, s)| (s == target).then_some(idx as u32))
    })
}

fn atom_name_of(atoms: &AtomTable, id: u32) -> Option<String> {
    dreamvm_core_word::erly_bridge::resolve_erly_atom(atoms, RawWord::atom(id))
        .ok()
        .map(|a| a.as_str().to_owned())
}

/// The tag of the message a trapped OS signal arrives as: `{'$dreamvm_signal', SigName}`.
pub const SIGNAL_TAG: &str = "$dreamvm_signal";

/// Classify a detached mailbox message slab into a typed [`Delivery<T>`].
#[allow(clippy::too_many_lines)]
pub fn classify_delivery_slab<T>(
    slab: DetachedTermSlab,
    atoms: &Arc<AtomTable>,
    resources: Option<&Arc<SharedColdResourceTable>>,
    nodes: Option<&Arc<NodeIdentityTable>>,
    local_node: &Atom,
    creation: u32,
) -> Delivery<T>
where
    T: for<'a> BeamDecode<'a>,
{
    let wrap_owned = |s: DetachedTermSlab| -> OwnedTerm {
        OwnedTerm::from_vm_slab(
            s,
            Arc::clone(atoms),
            resources.cloned(),
            nodes.cloned(),
            local_node.clone(),
            creation,
        )
    };

    let atom_gen_call = lookup_existing_atom(atoms, "$gen_call");
    let atom_gen_cast = lookup_existing_atom(atoms, "$gen_cast");
    let atom_exit = lookup_existing_atom(atoms, "EXIT");
    let atom_process = lookup_existing_atom(atoms, "process");
    let atom_alias = lookup_existing_atom(atoms, "alias");
    let atom_signal = lookup_existing_atom(atoms, SIGNAL_TAG);

    let mut temp = RegionOwner::with_capacity(32, 8);
    let Some(root_raw) = materialize_slab_into_owner(&mut temp, &slab) else {
        return Delivery::Foreign(wrap_owned(slab));
    };

    enum RawClass<M> {
        Call {
            msg: M,
            client_pid: ErlPid,
            raw_client: RawWord,
            tag_ref_id: Option<u64>,
            tag_raw: RawWord,
        },
        Cast(M),
        Exit {
            pid: ErlPid,
            reason_atom: Option<String>,
            reason_raw: RawWord,
        },
        Down {
            mref: ErlRef,
            object: DownObject,
            reason_atom: Option<String>,
            reason_raw: RawWord,
        },
        Info(M),
        Kernel(Delivery<M>),
        Signal(dreamvm_resources::os_signal::OsSignal),
        Foreign,
    }

    let classified = temp.with_turn_read(root_raw, |read, bw| {
        let scratch = TurnByteScratch::new();
        let mut dec = TurnDecoder::new(read, atoms, &scratch)
            .with_local_node(local_node, creation)
            .with_vm_arcs(atoms, resources, nodes);
        if let Some(res) = resources {
            dec = dec.with_shared_cold_table(res.as_ref());
        }
        if let Some(nt) = nodes {
            dec = dec.with_node_table(nt.as_ref());
        }

        if bw.raw().tag() == TAG_TUPLE {
            let s = read.space_slice(bw.raw().0);
            let idx = bw.raw().ptr_index();
            if let Some(hdr) = s.get(idx).map(|w| w.0)
                && (hdr & HDR_SUBTAG_MASK) == HDR_TUPLE
            {
                let arity = RawWord::header_payload(hdr);
                let first_atom = s.get(idx + 1).and_then(|w| w.as_atom());

                if arity == 3
                    && first_atom.is_some()
                    && first_atom == atom_gen_call
                    && let Some(from_bw) = read.tuple_element_1based(bw, 2)
                    && let Some(client_bw) = read.tuple_element_1based(from_bw, 1)
                    && let Some(tag_bw) = read.tuple_element_1based(from_bw, 2)
                    && let Some(req_bw) = read.tuple_element_1based(bw, 3)
                    && let Ok(client_pid) = ErlPid::decode_beam(&dec, client_bw)
                    && let Ok(decoded_req) = T::decode_beam(&dec, req_bw)
                {
                    let tag_ref_id = extract_local_or_alias_ref_id(read, tag_bw, atom_alias);
                    return RawClass::Call {
                        msg: decoded_req,
                        client_pid,
                        raw_client: client_bw.raw(),
                        tag_ref_id,
                        tag_raw: tag_bw.raw(),
                    };
                }

                if arity == 2
                    && first_atom.is_some()
                    && first_atom == atom_gen_cast
                    && let Some(cast_bw) = read.tuple_element_1based(bw, 2)
                    && let Ok(decoded_cast) = T::decode_beam(&dec, cast_bw)
                {
                    return RawClass::Cast(decoded_cast);
                }

                if arity == 3
                    && first_atom.is_some()
                    && first_atom == atom_exit
                    && let Some(pid_bw) = read.tuple_element_1based(bw, 2)
                    && let Some(reason_bw) = read.tuple_element_1based(bw, 3)
                    && let Ok(exit_pid) = ErlPid::decode_beam(&dec, pid_bw)
                {
                    let reason_atom = reason_bw.as_atom().and_then(|id| atom_name_of(atoms, id));
                    return RawClass::Exit {
                        pid: exit_pid,
                        reason_atom,
                        reason_raw: reason_bw.raw(),
                    };
                }

                if arity == 2
                    && first_atom.is_some()
                    && first_atom == atom_signal
                    && let Some(name) = s
                        .get(idx + 2)
                        .and_then(|w| w.as_atom())
                        .and_then(|id| atom_name_of(atoms, id))
                    && let Some(signal) =
                        dreamvm_resources::os_signal::OsSignal::from_set_signal_name(&name)
                {
                    return RawClass::Signal(signal);
                }

                if arity == 5
                    && first_atom == Some(ATOM_DOWN)
                    && let Some(ref_bw) = read.tuple_element_1based(bw, 2)
                    && let Some(type_bw) = read.tuple_element_1based(bw, 3)
                    && type_bw.as_atom() == atom_process
                    && let Some(obj_bw) = read.tuple_element_1based(bw, 4)
                    && let Some(reason_bw) = read.tuple_element_1based(bw, 5)
                    && let Ok(mref) = ErlRef::decode_beam(&dec, ref_bw)
                {
                    let object_opt = if let Ok(p) = ErlPid::decode_beam(&dec, obj_bw) {
                        Some(DownObject::Pid(p))
                    } else if let Ok((name, node)) = <(Atom, Atom)>::decode_beam(&dec, obj_bw) {
                        Some(DownObject::Named { name, node })
                    } else {
                        None
                    };
                    if let Some(object) = object_opt {
                        let reason_atom =
                            reason_bw.as_atom().and_then(|id| atom_name_of(atoms, id));
                        return RawClass::Down {
                            mref,
                            object,
                            reason_atom,
                            reason_raw: reason_bw.raw(),
                        };
                    }
                }
            }
        }

        if let Ok(info_val) = T::decode_beam(&dec, bw) {
            RawClass::Info(info_val)
        } else if bw.raw().tag() == TAG_TUPLE
            && let Some(event) = classify_kernel_event(&dec, read, bw)
        {
            RawClass::Kernel(event)
        } else {
            RawClass::Foreign
        }
    });

    match classified {
        Some(RawClass::Call {
            msg,
            client_pid,
            raw_client,
            tag_ref_id,
            tag_raw,
        }) => Delivery::Call {
            msg,
            from: ReplyTo {
                client_pid,
                raw_client: if raw_client.as_pid().is_some() {
                    raw_client
                } else {
                    RawWord::nil()
                },
                tag_ref_id,
                tag: dreamvm_core_actor::DetachedTerm::from_owner(&mut temp, tag_raw),
            },
        },
        Some(RawClass::Cast(msg)) => Delivery::Cast(msg),
        Some(RawClass::Signal(signal)) => Delivery::Signal(signal),
        Some(RawClass::Exit {
            pid,
            reason_atom,
            reason_raw,
        }) => {
            if let Some(reason) = subterm_to_slab(&mut temp, reason_raw) {
                Delivery::Exit {
                    pid,
                    reason_atom,
                    reason: wrap_owned(reason),
                }
            } else {
                Delivery::Foreign(wrap_owned(slab))
            }
        }
        Some(RawClass::Down {
            mref,
            object,
            reason_atom,
            reason_raw,
        }) => {
            if let Some(reason) = subterm_to_slab(&mut temp, reason_raw) {
                Delivery::Down {
                    mref,
                    object,
                    reason_atom,
                    reason: wrap_owned(reason),
                }
            } else {
                Delivery::Foreign(wrap_owned(slab))
            }
        }
        Some(RawClass::Info(msg)) => Delivery::Info(msg),
        Some(RawClass::Kernel(event)) => event,
        Some(RawClass::Foreign) | None => Delivery::Foreign(wrap_owned(slab)),
    }
}
