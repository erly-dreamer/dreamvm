//! Straight-line [`Fiber`] handle, OTP envelope [`Delivery`] classification,
//! and typed `#[beam_module]` import host implementations.

use std::sync::Arc;
use std::time::{Duration, Instant};

use corosensei::Yielder;
use dreamvm_core_actor::CallDeadline;
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_heap::term_cmp::{collect_map_pairs, map_size};
use dreamvm_core_word::{
    ATOM_DOWN, AtomTable, BrandWord, HDR_SUBTAG_MASK, HDR_TUPLE, NodeIdentityTable, RawWord,
    TAG_BOXED, TAG_TUPLE,
};
use dreamvm_nif::core_codec::{
    BeamCohortEncode, BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, DecodeFailure,
    OwnedTerm, TurnByteScratch, TurnDecoder, encode_to_detached_slab_with_node,
};
use dreamvm_nif::imports::{
    BeamModuleImportDeclaration, FiberImportHost, FiberProcessImportHost, ImportArgBuilder,
    ImportArgPack, ImportArgumentEncoder, ImportError, ImportReply, PrepareProcessImportHost,
    encode_arg_with_vm_tables,
};
use dreamvm_nif::{BeamException, ExceptionClass, Request};
use dreamvm_resources::core_resource::CoreResourceOwner;
use erly_symbols::{Atom, Mfa, NodeName, Pid as ErlPid, Ref as ErlRef};

use crate::channel::{self, FiberDesire, FiberResume};
use crate::coroutine::{FiberHostContext, FiberTimerProvider};
use crate::effects::{IntoStopReason, ProcessEffectError, ProcessMonitor};

struct Cancelled;
struct FiberCancelled;

fn unwind_cancelled() -> ! {
    std::panic::resume_unwind(Box::new(FiberCancelled))
}

/// Destination accepted by [`Fiber`] send, call, link, monitor, and exit verbs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FiberDest {
    /// Immediate local `RawWord` PID.
    RawPid(RawWord),
    /// Canonical `erly_symbols::Pid`.
    Pid(ErlPid),
    /// Locally registered process name.
    Named(String),
    /// VM-bound local PID carrying its owning VM's identity token so a foreign
    /// handle is rejected instead of colliding with a local PID slot.
    #[doc(hidden)]
    VmPid {
        /// Immediate local `RawWord` PID in the owning VM.
        raw_pid: RawWord,
        /// Canonical `erly_symbols::Pid` of the target process.
        pid: ErlPid,
        /// Owning VM identity token validated by the host driver.
        vm_id: u64,
    },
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
    /// Immediate local caller `RawWord`, or `RawWord::nil()` for a caller on
    /// another node, whose pid is a boxed term that does not outlive the turn.
    pub raw_client: RawWord,
    /// Direct local/alias reference ID when `Tag` is `Ref`, `[alias | Ref]`,
    /// `[alias, Ref]`, or `[[alias | Ref] | _]`.
    pub tag_ref_id: Option<u64>,
    /// Exact `Tag` term echoed in `{Tag, Reply}`; a reference tag is held
    /// inline without an allocation.
    pub tag: dreamvm_core_actor::DetachedTerm,
}

impl ReplyTo {
    /// The reply address in the call's `From` envelope. Always `Some`; the
    /// type matches `ServiceContext::client_pid`, which has none outside a call.
    #[inline]
    #[must_use]
    pub const fn client_pid(&self) -> Option<&ErlPid> {
        Some(&self.client_pid)
    }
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
        /// Optional exit reason atom name (e.g. `"normal"`, `"shutdown"`, `"killed"`).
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
        /// `nodedown_reason`, when the subscription asked for it.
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
    /// A message the VM could not copy out of the mailbox, because it is too
    /// large or malformed. It has left the mailbox and its content is lost.
    Unreadable,
}

/// The `Info` of a `nodeup` or `nodedown` message, from a map
/// (`monitor_nodes(true, #{...})`) or a list (`monitor_nodes(true, [...])`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeInfo {
    /// `connection_id`, when requested and numeric (`undefined` maps to `None`).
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

/// A `nodedown_reason`. The standard TCP distribution uses the named reasons;
/// another distribution module may report any term.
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
    fn from_atom_name(name: &str) -> Option<Self> {
        match name {
            "connection_setup_failed" => Some(Self::ConnectionSetupFailed),
            "no_network" => Some(Self::NoNetwork),
            "net_kernel_terminated" => Some(Self::NetKernelTerminated),
            "shutdown" => Some(Self::Shutdown),
            "connection_closed" => Some(Self::ConnectionClosed),
            "disconnect" => Some(Self::Disconnect),
            "net_tick_timeout" => Some(Self::NetTickTimeout),
            "send_net_tick_failed" => Some(Self::SendNetTickFailed),
            "get_status_failed" => Some(Self::GetStatusFailed),
            _ => None,
        }
    }
}

/// `{nodeup | nodedown, Node[, Info]}` or `{Ref, join | leave, Group, Pids}`,
/// recognized only after the message failed to decode as the process's `T`.
fn classify_kernel_event<'a, 'turn, T>(
    dec: &TurnDecoder<'a, 'turn>,
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    atoms: &AtomTable,
    bw: dreamvm_core_word::BrandWord<'turn>,
) -> Option<Delivery<T>> {
    let arity = read.tuple_arity(bw)?;
    if arity < 2 {
        return None;
    }
    let first = read.tuple_element_1based(bw, 1)?;
    let second = read.tuple_element_1based(bw, 2)?;
    if let Some(event_id) = first.as_atom()
        && let Some(event_name) = atoms.resolve(event_id)
        && matches!(event_name.as_str(), "nodeup" | "nodedown")
    {
        if arity > 3 {
            return None;
        }
        let node = NodeName::from_atom(Atom::decode_beam(dec, second).ok()?).ok()?;
        let mut connection_id_bw: Option<BrandWord<'turn>> = None;
        let mut node_type_bw: Option<BrandWord<'turn>> = None;
        let mut reason_bw: Option<BrandWord<'turn>> = None;
        if let Some(info_bw) = read.tuple_element_1based(bw, 3) {
            if map_size(read, info_bw.raw()).is_some() {
                for (k_raw, v_raw) in collect_map_pairs(read, info_bw.raw()) {
                    let k_name = atoms.resolve(k_raw.as_atom()?)?;
                    let v_bw = BrandWord::from_raw_unchecked_brand(v_raw);
                    match k_name.as_str() {
                        "connection_id" => {
                            connection_id_bw.get_or_insert(v_bw);
                        }
                        "node_type" => {
                            node_type_bw.get_or_insert(v_bw);
                        }
                        "nodedown_reason" => {
                            reason_bw.get_or_insert(v_bw);
                        }
                        _ => {}
                    }
                }
            } else {
                let mut cur = info_bw;
                while let Some((head, tail)) = read.as_cons(cur) {
                    if read.tuple_arity(head) != Some(2) {
                        return None;
                    }
                    let k_bw = read.tuple_element_1based(head, 1)?;
                    let v_bw = read.tuple_element_1based(head, 2)?;
                    let k_name = atoms.resolve(k_bw.as_atom()?)?;
                    match k_name.as_str() {
                        "connection_id" => {
                            connection_id_bw.get_or_insert(v_bw);
                        }
                        "node_type" => {
                            node_type_bw.get_or_insert(v_bw);
                        }
                        "nodedown_reason" => {
                            reason_bw.get_or_insert(v_bw);
                        }
                        _ => {}
                    }
                    cur = tail;
                }
                if !cur.raw().is_nil() {
                    return None;
                }
            }
        }
        let connection_id = match connection_id_bw {
            None => None,
            Some(id_bw) => {
                if let Ok(id) = i64::decode_beam(dec, id_bw) {
                    Some(id)
                } else if id_bw.as_atom().and_then(|id| atoms.resolve(id)).as_deref()
                    == Some("undefined")
                {
                    None
                } else {
                    return None;
                }
            }
        };
        let node_type = match node_type_bw {
            None => None,
            Some(kind_bw) => {
                let kind_name = atoms.resolve(kind_bw.as_atom()?)?;
                match kind_name.as_str() {
                    "visible" => Some(NodeType::Visible),
                    "hidden" => Some(NodeType::Hidden),
                    _ => return None,
                }
            }
        };
        let info = NodeInfo {
            connection_id,
            node_type,
        };
        return Some(if event_name == "nodeup" {
            Delivery::NodeUp { node, info }
        } else {
            let reason = match reason_bw {
                None => None,
                Some(r_bw) => {
                    if let Some(known) = r_bw
                        .as_atom()
                        .and_then(|id| atoms.resolve(id))
                        .and_then(|name| NodeDownReason::from_atom_name(&name))
                    {
                        Some(known)
                    } else {
                        Some(NodeDownReason::Other(
                            OwnedTerm::decode_beam(dec, r_bw).ok()?,
                        ))
                    }
                }
            };
            Delivery::NodeDown { node, info, reason }
        });
    }
    if arity != 4 {
        return None;
    }
    let event_name = second.as_atom().and_then(|id| atoms.resolve(id))?;
    let is_join = match event_name.as_str() {
        "join" => true,
        "leave" => false,
        _ => return None,
    };
    let monitor = ErlRef::decode_beam(dec, first).ok()?;
    let group = OwnedTerm::decode_beam(dec, read.tuple_element_1based(bw, 3)?).ok()?;
    let pids = Vec::<ErlPid>::decode_beam(dec, read.tuple_element_1based(bw, 4)?).ok()?;
    if is_join {
        Some(Delivery::PgJoin {
            monitor,
            group,
            pids,
        })
    } else {
        Some(Delivery::PgLeave {
            monitor,
            group,
            pids,
        })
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
            Self::Unreadable => f.write_str("Unreadable"),
        }
    }
}

/// Timeout deadline accepted by fiber wait operations (`Duration` or `infinity`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FiberTimeout {
    /// Bounded wait deadline.
    After(Duration),
    /// Wait indefinitely.
    Infinity,
}

impl FiberTimeout {
    /// Construct an unbounded (`infinity`) fiber timeout.
    #[must_use]
    pub const fn infinity() -> Self {
        Self::Infinity
    }
}

impl From<Duration> for FiberTimeout {
    fn from(d: Duration) -> Self {
        Self::After(d)
    }
}

/// Ordered per-peer outcome from fiber multi-call operations.
#[derive(Debug)]
pub struct FiberMultiCallOutcome<T> {
    /// Target peer PID.
    pub pid: ErlPid,
    /// Decoded reply or fiber call error.
    pub result: Result<T, FiberCallError>,
}

impl<T> FiberMultiCallOutcome<T> {
    /// Decompose into `(pid, result)`.
    pub fn into_parts(self) -> (ErlPid, Result<T, FiberCallError>) {
        (self.pid, self.result)
    }
}

/// Timeout error returned by [`Fiber::recv_timeout`] and [`Fiber::recv_timeout_raw`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
#[error("receive timed out")]
pub struct RecvTimeout;

/// A mailbox message the VM could not copy out, because it is too large or
/// malformed. [`Fiber::recv`] reports it as [`Delivery::Unreadable`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
#[error("the message could not be copied out of the mailbox")]
pub struct UnreadableMessage;

/// Errors produced by [`Fiber::send`], [`Fiber::cast`], [`Fiber::reply`],
/// [`Fiber::link`], [`Fiber::unlink`], [`Fiber::monitor`], and [`Fiber::exit`].
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub enum FiberSendError {
    /// Target VM or fiber has shut down.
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
    /// The target handle belongs to a different VM instance.
    #[error("process {pid} belongs to a different VM")]
    ForeignProcessHandle {
        /// The foreign process's PID.
        pid: ErlPid,
    },
    /// The host could not start the timer worker thread.
    #[error("timer worker thread failed to start: {0}")]
    TimerWorkerSpawn(String),
    /// Outgoing term failed `BeamEncode`.
    #[error("encode error: {0}")]
    Encode(CoreEncodeError),
}

impl From<Cancelled> for FiberSendError {
    fn from(Cancelled: Cancelled) -> Self {
        Self::VmStopped
    }
}

/// Errors produced by [`Fiber::call`] and [`Fiber::call_raw`].
#[derive(thiserror::Error)]
pub enum FiberCallError {
    /// Target VM or fiber has shut down.
    #[error("VM or process is stopped")]
    VmStopped,
    /// Fiber attempted to `$gen_call` its own PID (`calling_self`).
    #[error("process attempted to gen_call itself (calling_self)")]
    CallingSelf,
    /// The target handle belongs to a different VM instance.
    #[error("process {pid} belongs to a different VM")]
    ForeignProcessHandle {
        /// The foreign process's PID.
        pid: ErlPid,
    },
    /// The server was gone or exited before replying: `noproc`, or its exit reason.
    #[error("server is down: {0:?}")]
    ServerDown(OwnedTerm),
    /// Call deadline expired before a reply arrived.
    #[error("call timed out")]
    Timeout,
    /// Request failed `BeamEncode`, or the reply exceeds a system limit.
    #[error("encode error: {0}")]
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
            Self::ForeignProcessHandle { pid } => f
                .debug_struct("ForeignProcessHandle")
                .field("pid", pid)
                .finish(),
            Self::ServerDown(reason) => f.debug_tuple("ServerDown").field(reason).finish(),
            Self::Timeout => f.write_str("Timeout"),
            Self::Encode(e) => f.debug_tuple("Encode").field(e).finish(),
            Self::Decode(e) => f.debug_tuple("Decode").field(e).finish(),
        }
    }
}

impl From<Cancelled> for FiberCallError {
    fn from(Cancelled: Cancelled) -> Self {
        Self::VmStopped
    }
}

/// Rejects a module or function name that cannot be a BEAM atom, as `eval` does.
fn check_function_names(module: &str, function: &str) -> Result<(), FiberApplyError> {
    Atom::from_utf8(module.as_bytes()).map_err(|source| FiberApplyError::InvalidModuleName {
        name: module.to_owned(),
        source,
    })?;
    Atom::from_utf8(function.as_bytes()).map_err(|source| {
        FiberApplyError::InvalidFunctionName {
            name: function.to_owned(),
            source,
        }
    })?;
    Ok(())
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

/// Errors produced by [`Fiber::apply`], [`Fiber::apply_caught`], [`Fiber::eval`],
/// and [`Fiber::eval_mfa`].
#[derive(thiserror::Error)]
pub enum FiberApplyError {
    /// Current runtime was built or started without a `.beam` execution engine.
    #[error("BEAM execution engine is unavailable")]
    BeamUnavailable,
    /// Target VM or fiber has shut down.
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
    /// Cohort tuple arity did not match `Mfa.arity` (checked before encoding arguments).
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
        /// Symbolic BEAM stacktrace (`[]` when none).
        stacktrace: OwnedTerm,
    },
    /// Argument failed `BeamEncode`, or the returned value exceeds a system limit.
    #[error("encode error: {0}")]
    Encode(CoreEncodeError),
    /// Return value failed `BeamDecode`.
    #[error("return decode error: {0}")]
    Decode(CoreDecodeError),
    /// Return value failed `BeamDecode`; retains the exact [`OwnedTerm`] and field path.
    #[error("return decode error: {0}")]
    ResultDecode(DecodeFailure),
    /// The runtime's reply envelope around the returned value is malformed.
    #[error("invalid reply: {0}")]
    InvalidReply(String),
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
            Self::InvalidReply(msg) => f.debug_tuple("InvalidReply").field(msg).finish(),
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
            Self::Caught {
                class,
                reason,
                stacktrace,
            } => f
                .debug_struct("Caught")
                .field("class", class)
                .field("reason", reason)
                .field("stacktrace", stacktrace)
                .finish(),
            Self::Encode(e) => f.debug_tuple("Encode").field(e).finish(),
            Self::Decode(e) => f.debug_tuple("Decode").field(e).finish(),
            Self::ResultDecode(failure) => f.debug_tuple("ResultDecode").field(failure).finish(),
        }
    }
}

impl From<Cancelled> for FiberApplyError {
    fn from(Cancelled: Cancelled) -> Self {
        Self::VmStopped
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
        let mark = owner.young_mark();
        let out = owner.with_heap_mut(|h| slab.copy_into_heap(h).ok())?;
        match out {
            (Some(w), None) => return Some(w),
            (_, Some(ov)) => {
                owner.rewind_young(mark);
                owner.grow_young(ov.words.len() + 64);
            }
            (None, None) => return None,
        }
    }
}

fn local_ref_id<'turn>(
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    bw: BrandWord<'turn>,
) -> Option<u64> {
    let raw = bw.raw();
    if raw.tag() == TAG_BOXED {
        let rs = read.space_slice(raw.0);
        let ri = raw.ptr_index();
        return dreamvm_core_word::decode_vm_local_ref_id(rs.get(ri)?.0, rs.get(ri + 1)?.0);
    }
    None
}

fn extract_local_or_alias_ref_id<'turn>(
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    bw: BrandWord<'turn>,
    alias_atom: Option<u32>,
) -> Option<u64> {
    if let Some(id) = local_ref_id(read, bw) {
        return Some(id);
    }
    let a_atom = alias_atom?;
    let (head, tail) = read.as_cons(bw)?;
    if head.as_atom() == Some(a_atom) {
        // OTP 24+ `[alias | Ref]` improper list or exact 2-element `[alias, Ref]` proper list.
        if let Some((h2, t2)) = read.as_cons(tail) {
            return t2.raw().is_nil().then(|| local_ref_id(read, h2)).flatten();
        }
        return local_ref_id(read, tail);
    }
    // OTP `gen_server:multi_call` nested form `[[alias | Alias] | _]` (OTP `gen:reply/2`).
    if let Some((h2, t2)) = read.as_cons(head)
        && h2.as_atom() == Some(a_atom)
    {
        return local_ref_id(read, t2);
    }
    None
}

fn atom_name_of(atoms: &AtomTable, id: u32) -> Option<String> {
    dreamvm_core_word::erly_bridge::resolve_erly_atom(atoms, RawWord::atom(id))
        .ok()
        .map(|a| a.as_str().to_owned())
}

/// The tag of the message a trapped OS signal arrives as:
/// `{'$dreamvm_signal', SigName}`, with `SigName` as in `os:set_signal/2`.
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

    let atom_gen_call = atoms.lookup("$gen_call");
    let atom_gen_cast = atoms.lookup("$gen_cast");
    let atom_exit = atoms.lookup("EXIT");
    let atom_process = atoms.lookup("process");
    let atom_alias = atoms.lookup("alias");
    let atom_signal = atoms.lookup(SIGNAL_TAG);

    let mut temp = RegionOwner::with_capacity(slab.words.len().saturating_add(16).max(32), 8);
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

                // 1. `{'$gen_call', {ClientPid, Tag}, Req}`
                if arity == 3
                    && first_atom.is_some()
                    && first_atom == atom_gen_call
                    && let Some(from_bw) = read.tuple_element_1based(bw, 2)
                    && read.tuple_arity(from_bw) == Some(2)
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

                // 2. `{'$gen_cast', Msg}`
                if arity == 2
                    && first_atom.is_some()
                    && first_atom == atom_gen_cast
                    && let Some(cast_bw) = read.tuple_element_1based(bw, 2)
                    && let Ok(decoded_cast) = T::decode_beam(&dec, cast_bw)
                {
                    return RawClass::Cast(decoded_cast);
                }

                // 3. `{'EXIT', Pid, Reason}`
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

                // A trapped OS signal: `{'$dreamvm_signal', SigName}`.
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

                // 4. `{'DOWN', Ref, process, Object, Reason}`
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
            && let Some(event) = classify_kernel_event(&dec, read, atoms, bw)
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

/// Straight-line handle lent to a stackful fiber process body (`&mut Fiber<'_>`).
///
/// Deliberately `!Send` and `!'static`: a `Fiber` lives solely on its coroutine
/// stack on the pinned scheduler thread, so local variables across suspension
/// points may freely include `!Send` types such as `std::rc::Rc`.
pub struct Fiber<'y> {
    yielder: &'y Yielder<(), ()>,
    host: FiberHostContext,
}

impl<'y> Fiber<'y> {
    pub(crate) fn new(yielder: &'y Yielder<(), ()>, host: FiberHostContext) -> Self {
        Self { yielder, host }
    }

    fn check_live(&self) -> Result<(), Cancelled> {
        if !channel::is_installed() {
            if channel::step_teardown_verbs() {
                self.yielder.suspend(());
            }
            return Err(Cancelled);
        }
        Ok(())
    }

    fn park(&self, desire: FiberDesire) -> Result<FiberResume, Cancelled> {
        self.check_live()?;
        channel::record_desire(desire);
        self.yielder.suspend(());
        if !channel::is_installed() {
            unwind_cancelled();
        }
        Ok(channel::take_resume())
    }

    fn park_or_unwind(&self, desire: FiberDesire) -> FiberResume {
        let Ok(resume) = self.park(desire) else {
            unwind_cancelled();
        };
        resume
    }

    /// Low-level cooperative park helper for host-runtime reentrant fiber contexts.
    ///
    /// Returns `None` if this fiber is already in teardown cancellation without an
    /// active channel; resumes triggered during teardown still unwind cleanly.
    #[doc(hidden)]
    pub fn park_reentrant(&mut self, desire: FiberDesire) -> Option<FiberResume> {
        self.park(desire).ok()
    }

    /// Returns this fiber's immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub const fn raw_pid(&self) -> RawWord {
        self.host.raw_pid
    }

    /// Traps `signal` for this process: each occurrence arrives as
    /// [`Delivery::Signal`] until the process exits. Trapping it again changes
    /// nothing. A trapped signal never takes its default action.
    ///
    /// # Errors
    ///
    /// Returns [`TrapSignalError::NotOwner`] unless the VM owns the OS signals,
    /// and [`TrapSignalError::Uncatchable`] for SIGSTOP.
    pub fn trap_signal(
        &self,
        signal: dreamvm_resources::os_signal::OsSignal,
    ) -> Result<(), TrapSignalError> {
        let signals = self
            .host
            .signals
            .as_ref()
            .ok_or(TrapSignalError::NotOwner)?;
        Ok(signals.trap_signal(self.host.raw_pid, signal)?)
    }

    /// Returns this fiber's canonical `erly_symbols::Pid`, with the node's
    /// current creation.
    ///
    /// # Panics
    ///
    /// Never in practice: a fiber's own pid is always a local pid.
    #[must_use]
    pub fn self_pid(&self) -> ErlPid {
        dreamvm_core_word::erly_bridge::local_raw_word_to_erly_pid(
            self.host.raw_pid,
            &self.host.local_node,
            self.host.creation(),
        )
        .expect("a fiber's own pid is a local pid")
    }

    /// Borrows this fiber's `CoreResourceOwner` capability.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        &self.host.resource_owner
    }

    /// Encodes a `BeamEncode` value into a self-contained [`DetachedTermSlab`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if `val` cannot be encoded.
    pub fn encode_slab<T: BeamEncode>(&self, val: &T) -> Result<DetachedTermSlab, CoreEncodeError> {
        encode_to_detached_slab_with_node(
            val,
            Arc::clone(&self.host.atoms),
            Some(Arc::clone(&self.host.resources)),
            Some(self.host.nodes.as_ref()),
            &self.host.local_node,
            self.host.creation(),
        )
    }

    /// Decodes a `BeamDecode` value from a [`DetachedTermSlab`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] if `slab` does not match `T`.
    pub fn decode_slab<T>(&self, slab: &DetachedTermSlab) -> Result<T, CoreDecodeError>
    where
        T: for<'a> BeamDecode<'a>,
    {
        let scratch = TurnByteScratch::new();
        slab.with_turn_read(&[], |read, root| {
            let dec = TurnDecoder::new(read, &self.host.atoms, &scratch)
                .with_local_node(&self.host.local_node, self.host.creation())
                .with_shared_cold_table(&self.host.resources)
                .with_node_table(&self.host.nodes)
                .with_vm_arcs(
                    &self.host.atoms,
                    Some(&self.host.resources),
                    Some(&self.host.nodes),
                );
            T::decode_beam(&dec, root)
        })
    }

    fn classify<T>(&self, message: Result<DetachedTermSlab, UnreadableMessage>) -> Delivery<T>
    where
        T: for<'a> BeamDecode<'a>,
    {
        let Ok(slab) = message else {
            return Delivery::Unreadable;
        };
        classify_delivery_slab(
            slab,
            &self.host.atoms,
            Some(&self.host.resources),
            Some(&self.host.nodes),
            &self.host.local_node,
            self.host.creation(),
        )
    }

    /// Suspends until the next raw [`DetachedTermSlab`] arrives in the mailbox.
    ///
    /// # Errors
    ///
    /// Returns [`UnreadableMessage`] if the message could not be copied out.
    pub fn recv_raw(&mut self) -> Result<DetachedTermSlab, UnreadableMessage> {
        match self.park_or_unwind(FiberDesire::Recv { deadline: None }) {
            FiberResume::Message(message) => message.map(|slab| *slab),
            _ => unwind_cancelled(),
        }
    }

    /// Checks for an already-queued mailbox message without waiting.
    pub fn try_recv_raw(&mut self) -> Option<Result<DetachedTermSlab, UnreadableMessage>> {
        match self.park_or_unwind(FiberDesire::TryRecv) {
            FiberResume::MaybeMessage(opt) => opt.map(|message| message.map(|slab| *slab)),
            _ => unwind_cancelled(),
        }
    }

    /// Suspends up to `timeout` waiting for the next raw [`DetachedTermSlab`].
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout`] if `timeout` elapses with no message.
    pub fn recv_timeout_raw(
        &mut self,
        timeout: Duration,
    ) -> Result<Result<DetachedTermSlab, UnreadableMessage>, RecvTimeout> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        match self.park_or_unwind(FiberDesire::Recv {
            deadline: Some(deadline),
        }) {
            FiberResume::Message(message) => Ok(message.map(|slab| *slab)),
            FiberResume::TimedOut => Err(RecvTimeout),
            _ => unwind_cancelled(),
        }
    }

    /// Suspends until the next mailbox message arrives and classifies it into [`Delivery<T>`].
    pub fn recv<T>(&mut self) -> Delivery<T>
    where
        T: for<'a> BeamDecode<'a>,
    {
        let message = self.recv_raw();
        self.classify(message)
    }

    /// Non-blocking mailbox poll returning a classified [`Delivery<T>`] if available.
    pub fn try_recv<T>(&mut self) -> Option<Delivery<T>>
    where
        T: for<'a> BeamDecode<'a>,
    {
        let message = self.try_recv_raw()?;
        Some(self.classify(message))
    }

    /// Suspends up to `timeout` waiting for a mailbox message and classifies it into [`Delivery<T>`].
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout`] if `timeout` elapses before a message arrives.
    pub fn recv_timeout<T>(&mut self, timeout: Duration) -> Result<Delivery<T>, RecvTimeout>
    where
        T: for<'a> BeamDecode<'a>,
    {
        let message = self.recv_timeout_raw(timeout)?;
        Ok(self.classify(message))
    }

    /// Cooperatively parks the fiber for `duration` without blocking the scheduler OS thread.
    ///
    /// `Duration::ZERO` yields once (`delay_ms = 0`); sub-millisecond non-zero durations
    /// round up to `1 ms` and values above `u64::MAX` milliseconds saturate to `u64::MAX`.
    pub fn sleep(&mut self, duration: Duration) {
        let delay_ms = duration_to_sleep_ms(duration);
        match self.park_or_unwind(FiberDesire::Sleep { delay_ms }) {
            FiberResume::Slept => {}
            _ => unwind_cancelled(),
        }
    }

    /// Sends a typed fire-and-forget message to `dest`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError`] if encoding fails, `dest` is dead, or the VM stopped.
    pub fn send<M: BeamEncode>(
        &mut self,
        dest: impl Into<FiberDest>,
        msg: M,
    ) -> Result<(), FiberSendError> {
        self.check_live()?;
        let payload = self.encode_slab(&msg).map_err(FiberSendError::Encode)?;
        match self.park(FiberDesire::Send {
            dest: dest.into(),
            payload: Box::new(payload),
        })? {
            FiberResume::SendResult(res) => res,
            _ => unwind_cancelled(),
        }
    }

    /// Sends a typed OTP `{'$gen_cast', Msg}` envelope to `dest`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError`] if encoding fails, `dest` is dead, or the VM stopped.
    pub fn cast<M: BeamEncode>(
        &mut self,
        dest: impl Into<FiberDest>,
        msg: M,
    ) -> Result<(), FiberSendError> {
        self.check_live()?;
        let payload = self.encode_slab(&msg).map_err(FiberSendError::Encode)?;
        match self.park(FiberDesire::Cast {
            dest: dest.into(),
            payload: Box::new(payload),
        })? {
            FiberResume::SendResult(res) => res,
            _ => unwind_cancelled(),
        }
    }

    /// Replies to a caller from [`Delivery::Call`].
    ///
    /// # Errors
    ///
    /// Returns [`FiberSendError`] if encoding fails, the caller is gone, or the VM stopped.
    pub fn reply<R: BeamEncode>(&mut self, to: ReplyTo, reply: R) -> Result<(), FiberSendError> {
        self.check_live()?;
        let payload = self.encode_slab(&reply).map_err(FiberSendError::Encode)?;
        match self.park(FiberDesire::Reply {
            to,
            payload: Box::new(payload),
        })? {
            FiberResume::SendResult(res) => res,
            _ => unwind_cancelled(),
        }
    }

    /// Performs a cooperative OTP `$gen_call` for a [`Request`] type, inferring `R::Reply`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberCallError`] on timeout, `noproc`, server exit, self-call, or codec error.
    pub fn call<R: Request>(
        &mut self,
        dest: impl Into<FiberDest>,
        req: R,
        timeout: Duration,
    ) -> Result<R::Reply, FiberCallError> {
        self.call_raw(dest, req, timeout)
    }

    /// Performs a cooperative OTP `$gen_call` with explicit request and reply types.
    ///
    /// # Errors
    ///
    /// Returns [`FiberCallError`] on timeout, `noproc`, server exit, self-call, or codec error.
    pub fn call_raw<Req, Resp>(
        &mut self,
        dest: impl Into<FiberDest>,
        req: Req,
        timeout: Duration,
    ) -> Result<Resp, FiberCallError>
    where
        Req: BeamEncode,
        Resp: for<'a> BeamDecode<'a>,
    {
        self.check_live()?;
        // A fiber runs on its scheduler's thread, inside a simulation's clock scope.
        let deadline =
            CallDeadline::for_clock(timeout, dreamvm_core_heap::clock::is_virtual_clock_active());
        if deadline.is_expired(Instant::now()) {
            return Err(FiberCallError::Timeout);
        }
        let req_slab = self.encode_slab(&req).map_err(FiberCallError::Encode)?;
        match self.park(FiberDesire::Call {
            dest: dest.into(),
            req: Box::new(req_slab),
            deadline,
        })? {
            FiberResume::CallResult(Ok(reply_slab)) => self
                .decode_slab(&reply_slab)
                .map_err(FiberCallError::Decode),
            FiberResume::CallResult(Err(err)) => Err(err),
            _ => unwind_cancelled(),
        }
    }

    /// `link(Pid)`: links this fiber's process with `pid`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::NoProcess`] if `pid` does not exist and
    /// this process does not trap exits, as OTP's `link/1` raises `noproc`; a
    /// trapping process receives `{'EXIT', Pid, noproc}` instead.
    /// [`ProcessEffectError::RemoteUnsupported`] for a pid on another node when
    /// this VM runs no distribution. A link to a node that cannot be reached
    /// exits this process with `noconnection` through the link, as in OTP.
    pub fn link(&mut self, pid: &ErlPid) -> Result<(), ProcessEffectError> {
        self.effect(FiberDesire::Link {
            target: pid.clone(),
        })
    }

    /// `unlink(Pid)`: removes a link with `pid`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, or `pid` is on another node
    /// and this VM runs no distribution.
    pub fn unlink(&mut self, pid: &ErlPid) -> Result<(), ProcessEffectError> {
        self.effect(FiberDesire::Unlink {
            target: pid.clone(),
        })
    }

    /// `monitor(process, Pid)`: the `DOWN` arrives as `Delivery::Down`, or at
    /// once with `noproc` when `pid` is already gone.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, or `pid` is on another node
    /// and this VM runs no distribution.
    pub fn monitor(&mut self, pid: &ErlPid) -> Result<ProcessMonitor, ProcessEffectError> {
        match self.park(FiberDesire::Monitor {
            target: pid.clone(),
        }) {
            Ok(FiberResume::Monitored(res)) => res,
            Ok(_) => unwind_cancelled(),
            Err(Cancelled) => Err(ProcessEffectError::VmStopped),
        }
    }

    /// `demonitor(Ref)`: removes the monitor, as `erlang:demonitor/1` does. A
    /// `DOWN` already in the mailbox stays; one still in flight never arrives.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stopped.
    pub fn demonitor(&mut self, monitor: &ProcessMonitor) -> Result<(), ProcessEffectError> {
        self.effect(FiberDesire::Demonitor {
            monitor: monitor.clone(),
        })
    }

    /// Parks on a link, unlink, demonitor or exit effect.
    fn effect(&mut self, desire: FiberDesire) -> Result<(), ProcessEffectError> {
        match self.park(desire) {
            Ok(FiberResume::EffectResult(res)) => res,
            Ok(_) => unwind_cancelled(),
            Err(Cancelled) => Err(ProcessEffectError::VmStopped),
        }
    }

    /// `exit(Pid, Reason)`: sends an exit signal. `kill` cannot be trapped;
    /// a signal to a process that is already gone is dropped, as in OTP.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, `pid` is on another node
    /// and this VM runs no distribution, or
    /// `reason` cannot be encoded.
    pub fn exit(
        &mut self,
        pid: &ErlPid,
        reason: impl IntoStopReason,
    ) -> Result<(), ProcessEffectError> {
        self.check_live()
            .map_err(|_| ProcessEffectError::VmStopped)?;
        let reason = self
            .encode_slab(&reason.into_stop_reason())
            .map_err(ProcessEffectError::Encode)?;
        self.effect(FiberDesire::Exit {
            target: pid.clone(),
            reason: Box::new(reason),
        })
    }

    /// Terminates this fiber itself with an arbitrary stop reason term.
    #[doc(hidden)]
    pub fn exit_self(&mut self, reason: impl IntoStopReason) -> ! {
        let term = reason.into_stop_reason();
        if let Ok(slab) = self.encode_slab(&term) {
            let _ = self.park(FiberDesire::ExitSelf {
                reason: Box::new(slab),
            });
        }
        unwind_cancelled()
    }

    /// Enables or disables `trap_exit` on this fiber's own process.
    pub fn trap_exit(&mut self, enabled: bool) {
        if let Ok(FiberResume::EffectDone) = self.park(FiberDesire::TrapExit { enabled }) {}
    }

    /// Registers a local process name for this fiber's own PID.
    ///
    /// # Errors
    ///
    /// Returns `Err` if `name` is longer than an atom may be (255 characters),
    /// is `"undefined"`, or is already bound, or if it would be a new atom and
    /// the VM's atom table is full. An unrepresentable name is refused here,
    /// before it reaches that table.
    pub fn register(&mut self, name: &str) -> Result<(), String> {
        Atom::from_utf8(name.as_bytes()).map_err(|err| format!("invalid process name: {err}"))?;
        match self.park(FiberDesire::Register {
            name: name.to_owned(),
        }) {
            Ok(FiberResume::Registered(res)) => res,
            Ok(_) => unwind_cancelled(),
            Err(Cancelled) => Err("VM stopped".to_owned()),
        }
    }

    /// Calls `M:F(Args)` as this fiber: the same pid, mailbox, and process dictionary.
    ///
    /// It resolves as `erlang:apply/3` does: a loaded or BIF export, or a module
    /// autoloaded from the code path.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] if BEAM execution is disabled or codec conversion fails.
    pub fn apply<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, FiberApplyError>
    where
        A: BeamEncode,
        Resp: for<'a> BeamDecode<'a>,
    {
        if !self.host.beam_enabled {
            return Err(FiberApplyError::BeamUnavailable);
        }
        check_function_names(module, function)?;
        let encoded = self.pack_apply_args(args)?;
        match self.park(FiberDesire::ApplyBeam {
            module: module.to_owned(),
            function: function.to_owned(),
            args: encoded,
            catch_exceptions: false,
        })? {
            FiberResume::ApplyResult(Ok(slab)) => {
                self.decode_slab(&slab).map_err(FiberApplyError::Decode)
            }
            FiberResume::ApplyResult(Err(err)) => Err(err),
            _ => unwind_cancelled(),
        }
    }

    fn pack_apply_args<A: BeamEncode>(&self, args: &[A]) -> Result<ImportArgPack, FiberApplyError> {
        let mut builder = ImportArgBuilder::new(
            args.len(),
            &self.host.atoms,
            Some(&self.host.resources),
            Some(&self.host.nodes),
            &self.host.local_node,
            self.host.creation(),
        );
        for arg in args {
            builder.push(arg).map_err(|err| match err {
                ImportError::Encode(e) => FiberApplyError::Encode(e),
                _ => FiberApplyError::BeamUnavailable,
            })?;
        }
        builder.finish().map_err(|err| match err {
            ImportError::Encode(e) => FiberApplyError::Encode(e),
            _ => FiberApplyError::BeamUnavailable,
        })
    }

    fn decode_slab_detailed<Resp>(&self, slab: DetachedTermSlab) -> Result<Resp, FiberApplyError>
    where
        Resp: for<'a> BeamDecode<'a>,
    {
        let outcome = {
            let scratch = TurnByteScratch::new();
            slab.with_turn_read(&[], |read, root| {
                let dec = TurnDecoder::new(read, &self.host.atoms, &scratch)
                    .with_local_node(&self.host.local_node, self.host.creation())
                    .with_shared_cold_table(&self.host.resources)
                    .with_node_table(&self.host.nodes)
                    .with_vm_arcs(
                        &self.host.atoms,
                        Some(&self.host.resources),
                        Some(&self.host.nodes),
                    );
                match Resp::decode_beam(&dec, root) {
                    Ok(val) => Ok(val),
                    Err(error) => {
                        let (path, observed) = dec.take_err_summary(root, &error);
                        Err((path, observed, error))
                    }
                }
            })
        };
        match outcome {
            Ok(val) => Ok(val),
            Err((path, observed, error)) => Err(FiberApplyError::ResultDecode(DecodeFailure {
                raw_term: OwnedTerm::from_vm_slab(
                    slab,
                    Arc::clone(&self.host.atoms),
                    Some(Arc::clone(&self.host.resources)),
                    Some(Arc::clone(&self.host.nodes)),
                    self.host.local_node.clone(),
                    self.host.creation(),
                ),
                path,
                observed,
                error,
            })),
        }
    }

    /// Calls `M:F(Args)` as this fiber using a heterogeneous [`BeamCohortEncode`] tuple
    /// (`()`, `(a0,)`, ..., up to 16-tuples), catching BEAM exceptions and validating
    /// `Args::ARITY == target.arity` **before** encoding a single word.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on arity mismatch, disabled BEAM execution, uncaught
    /// BEAM exception, argument encode failure, or source-preserving [`DecodeFailure`].
    pub fn apply_typed_caught<Resp, Args>(
        &mut self,
        target: impl core::borrow::Borrow<Mfa>,
        cohort: Args,
    ) -> Result<Resp, FiberApplyError>
    where
        Args: BeamCohortEncode,
        Resp: for<'a> BeamDecode<'a>,
    {
        let mfa = target.borrow();
        if Args::ARITY != mfa.arity as usize {
            return Err(FiberApplyError::ArityMismatch {
                module: mfa.module.as_str().to_owned(),
                function: mfa.function.as_str().to_owned(),
                expected: mfa.arity,
                got: Args::ARITY as u32,
            });
        }
        if !self.host.beam_enabled {
            return Err(FiberApplyError::BeamUnavailable);
        }
        let encoded = ImportArgPack::from_cohort(
            &cohort,
            &self.host.atoms,
            Some(&self.host.resources),
            Some(&self.host.nodes),
            &self.host.local_node,
            self.host.creation(),
        )
        .map_err(FiberApplyError::Encode)?;
        drop(cohort);
        match self.park(FiberDesire::ApplyBeam {
            module: mfa.module.as_str().to_owned(),
            function: mfa.function.as_str().to_owned(),
            args: encoded,
            catch_exceptions: true,
        })? {
            FiberResume::ApplyResult(Ok(slab)) => self.decode_slab_detailed(*slab),
            FiberResume::ApplyResult(Err(err)) => Err(err),
            _ => unwind_cancelled(),
        }
    }

    /// Evaluates `M:F(Args)` from this fiber on a crash-isolated `.beam` runner using a
    /// heterogeneous [`BeamCohortEncode`] tuple (`()`, `(a0,)`, ..., up to 16-tuples),
    /// checking `Args::ARITY == target.arity` **before** encoding a single word.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on arity mismatch, timeout, raised exception, or codec failure.
    pub fn eval_args<Resp, Args>(
        &mut self,
        target: impl core::borrow::Borrow<Mfa>,
        cohort: Args,
        timeout: Duration,
    ) -> Result<Resp, FiberApplyError>
    where
        Args: BeamCohortEncode,
        Resp: for<'a> BeamDecode<'a>,
    {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let mfa = target.borrow();
        if Args::ARITY != mfa.arity as usize {
            return Err(FiberApplyError::ArityMismatch {
                module: mfa.module.as_str().to_owned(),
                function: mfa.function.as_str().to_owned(),
                expected: mfa.arity,
                got: Args::ARITY as u32,
            });
        }
        if !self.host.beam_enabled {
            return Err(FiberApplyError::BeamUnavailable);
        }
        let encoded = ImportArgPack::from_cohort(
            &cohort,
            &self.host.atoms,
            Some(&self.host.resources),
            Some(&self.host.nodes),
            &self.host.local_node,
            self.host.creation(),
        )
        .map_err(FiberApplyError::Encode)?;
        drop(cohort);
        match self.park(FiberDesire::EvalIsolated {
            module: mfa.module.as_str().to_owned(),
            function: mfa.function.as_str().to_owned(),
            args: encoded,
            deadline,
        })? {
            FiberResume::ApplyResult(Ok(slab)) => self.decode_slab_detailed(*slab),
            FiberResume::ApplyResult(Err(err)) => Err(err),
            _ => unwind_cancelled(),
        }
    }

    /// Calls `M:F(Args)` as this fiber, catching BEAM exceptions.
    ///
    /// It resolves as `erlang:apply/3` does: a loaded or BIF export, or a module
    /// autoloaded from the code path.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] if BEAM execution is disabled, the target raises, or codecs fail.
    pub fn apply_caught<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, FiberApplyError>
    where
        A: BeamEncode,
        Resp: for<'a> BeamDecode<'a>,
    {
        if !self.host.beam_enabled {
            return Err(FiberApplyError::BeamUnavailable);
        }
        check_function_names(module, function)?;
        let encoded = self.pack_apply_args(args)?;
        match self.park(FiberDesire::ApplyBeam {
            module: module.to_owned(),
            function: function.to_owned(),
            args: encoded,
            catch_exceptions: true,
        })? {
            FiberResume::ApplyResult(Ok(slab)) => {
                self.decode_slab(&slab).map_err(FiberApplyError::Decode)
            }
            FiberResume::ApplyResult(Err(err)) => Err(err),
            _ => unwind_cancelled(),
        }
    }

    /// Evaluates `M:F(Args)` on a crash-isolated `.beam` runner actor with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on timeout, raised exception, undef, or codec failure.
    pub fn eval<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<Resp, FiberApplyError>
    where
        A: BeamEncode,
        Resp: for<'a> BeamDecode<'a>,
    {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        if !self.host.beam_enabled {
            return Err(FiberApplyError::BeamUnavailable);
        }
        check_function_names(module, function)?;
        let encoded = self.pack_apply_args(args)?;
        match self.park(FiberDesire::EvalIsolated {
            module: module.to_owned(),
            function: function.to_owned(),
            args: encoded,
            deadline,
        })? {
            FiberResume::ApplyResult(Ok(slab)) => {
                self.decode_slab(&slab).map_err(FiberApplyError::Decode)
            }
            FiberResume::ApplyResult(Err(err)) => Err(err),
            _ => unwind_cancelled(),
        }
    }

    /// Evaluates a parsed [`Mfa`] on a crash-isolated `.beam` runner actor with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on arity mismatch, timeout, raised exception, or codec failure.
    pub fn eval_mfa<A, Resp>(
        &mut self,
        target: &Mfa,
        args: &[A],
        timeout: Duration,
    ) -> Result<Resp, FiberApplyError>
    where
        A: BeamEncode,
        Resp: for<'a> BeamDecode<'a>,
    {
        if args.len() != target.arity as usize {
            return Err(FiberApplyError::Undef {
                module: target.module.as_str().to_owned(),
                function: target.function.as_str().to_owned(),
                arity: args.len() as u32,
            });
        }
        self.eval(
            target.module.as_str(),
            target.function.as_str(),
            args,
            timeout,
        )
    }

    /// Evaluates a parsed [`Mfa`] with open [`OwnedTerm`] arguments on a crash-isolated runner.
    ///
    /// # Errors
    ///
    /// Returns [`FiberApplyError`] on arity mismatch, timeout, raised exception, or codec failure.
    pub fn eval_terms_mfa(
        &mut self,
        target: &Mfa,
        args: Vec<OwnedTerm>,
        timeout: Duration,
    ) -> Result<OwnedTerm, FiberApplyError> {
        self.eval_mfa(target, &args, timeout)
    }

    /// `erlang:send_after(Time, Dest, Msg)`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] if the VM stopped, the destination is
    /// remote, or `msg` cannot be encoded.
    pub fn send_after<M: BeamEncode>(
        &mut self,
        dest: impl Into<FiberDest>,
        msg: M,
        delay: Duration,
    ) -> Result<ErlRef, ProcessEffectError> {
        self.arm_timer(dest.into(), &msg, delay, false)
    }

    /// `erlang:start_timer(Time, Dest, Msg)`: delivers `{timeout, TimerRef, Msg}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError`] as [`Self::send_after`] does.
    pub fn start_timer<M: BeamEncode>(
        &mut self,
        dest: impl Into<FiberDest>,
        msg: M,
        delay: Duration,
    ) -> Result<ErlRef, ProcessEffectError> {
        self.arm_timer(dest.into(), &msg, delay, true)
    }

    /// `erlang:read_timer(TimerRef)`: the time left, or `None` if the timer
    /// already fired or was cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn read_timer(&mut self, timer: &ErlRef) -> Result<Option<Duration>, ProcessEffectError> {
        self.own_timers(timer)?
            .read_timer(timer)
            .map_err(|_| ProcessEffectError::VmStopped)
    }

    /// `erlang:cancel_timer(TimerRef)`: the time that was left, or `None` if
    /// the timer already fired or was cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ForeignTimer`] for another VM's timer.
    pub fn cancel_timer(&mut self, timer: &ErlRef) -> Result<Option<Duration>, ProcessEffectError> {
        self.own_timers(timer)?
            .cancel_timer(timer)
            .map_err(|_| ProcessEffectError::VmStopped)
    }

    fn arm_timer<M: BeamEncode>(
        &self,
        dest: FiberDest,
        msg: &M,
        delay: Duration,
        wrap_timeout_tuple: bool,
    ) -> Result<ErlRef, ProcessEffectError> {
        self.check_live()
            .map_err(|_| ProcessEffectError::VmStopped)?;
        if let FiberDest::Pid(pid) = &dest
            && pid.node() != &self.host.local_node
        {
            return Err(ProcessEffectError::RemoteUnsupported { pid: pid.clone() });
        }
        let timers = self
            .host
            .timers
            .as_ref()
            .ok_or(ProcessEffectError::VmStopped)?;
        let payload = self.encode_slab(msg).map_err(ProcessEffectError::Encode)?;
        timers
            .arm_timer(dest, delay, payload, wrap_timeout_tuple)
            .map_err(|err| match err {
                FiberSendError::VmStopped | FiberSendError::NoProc => ProcessEffectError::VmStopped,
                FiberSendError::RemoteUnsupported { pid } => {
                    ProcessEffectError::RemoteUnsupported { pid }
                }
                FiberSendError::ForeignProcessHandle { pid } => {
                    ProcessEffectError::ForeignProcessHandle { pid }
                }
                FiberSendError::TimerWorkerSpawn(msg) => ProcessEffectError::TimerWorkerSpawn(msg),
                FiberSendError::Encode(err) => ProcessEffectError::Encode(err),
            })
    }

    /// The VM's timers, when `timer` is one of them.
    fn own_timers(
        &self,
        timer: &ErlRef,
    ) -> Result<&Arc<dyn FiberTimerProvider>, ProcessEffectError> {
        self.check_live()
            .map_err(|_| ProcessEffectError::VmStopped)?;
        if timer.node() != &self.host.local_node {
            return Err(ProcessEffectError::ForeignTimer(timer.clone()));
        }
        self.host
            .timers
            .as_ref()
            .ok_or(ProcessEffectError::VmStopped)
    }

    fn apply_error_to_import_error(&self, err: FiberApplyError) -> ImportError {
        match err {
            FiberApplyError::BeamUnavailable => ImportError::Unavailable,
            FiberApplyError::VmStopped => ImportError::VmStopped,
            FiberApplyError::Undef {
                module,
                function,
                arity,
            } => ImportError::Undef {
                module,
                function,
                arity,
            },
            FiberApplyError::ArityMismatch {
                module,
                function,
                got,
                ..
            } => ImportError::Undef {
                module,
                function,
                arity: got,
            },
            FiberApplyError::Timeout => ImportError::Timeout,
            FiberApplyError::InvalidModuleName { name, .. } => ImportError::Undef {
                module: name,
                function: String::new(),
                arity: 0,
            },
            FiberApplyError::InvalidFunctionName { name, .. } => ImportError::Undef {
                module: String::new(),
                function: name,
                arity: 0,
            },
            FiberApplyError::Caught {
                class,
                reason,
                stacktrace,
            } => ImportError::Raised(BeamException::with_stacktrace(class, reason, stacktrace)),
            FiberApplyError::Encode(e) => ImportError::Encode(e),
            FiberApplyError::Decode(e) => ImportError::Decode(e),
            FiberApplyError::ResultDecode(f) => ImportError::ResultDecode(f),
            FiberApplyError::InvalidReply(_) => ImportError::InvalidReply,
        }
    }

    fn wrap_import_reply(&self, slab: DetachedTermSlab) -> ImportReply {
        ImportReply {
            slab,
            atoms: Arc::clone(&self.host.atoms),
            resources: Some(Arc::clone(&self.host.resources)),
            nodes: Some(Arc::clone(&self.host.nodes)),
            local_node: self.host.local_node.clone(),
            creation: self.host.creation(),
        }
    }
}

impl ImportArgumentEncoder for Fiber<'_> {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        Ok(ImportArgBuilder::new(
            arity,
            &self.host.atoms,
            Some(&self.host.resources),
            Some(self.host.nodes.as_ref()),
            &self.host.local_node,
            self.host.creation(),
        ))
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        encode_arg_with_vm_tables(
            value,
            Arc::clone(&self.host.atoms),
            Some(Arc::clone(&self.host.resources)),
            Some(self.host.nodes.as_ref()),
            &self.host.local_node,
            self.host.creation(),
        )
    }
}

impl FiberImportHost for Fiber<'_> {
    fn invoke_import_fiber(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        if !self.host.beam_enabled {
            return Err(ImportError::Unavailable);
        }
        match self.park(FiberDesire::EvalIsolated {
            module: registration.module.to_owned(),
            function: registration.function.to_owned(),
            args,
            deadline,
        }) {
            Ok(FiberResume::ApplyResult(Ok(slab))) => Ok(self.wrap_import_reply(*slab)),
            Ok(FiberResume::ApplyResult(Err(err))) => Err(self.apply_error_to_import_error(err)),
            Ok(_) => unwind_cancelled(),
            Err(Cancelled) => Err(ImportError::VmStopped),
        }
    }
}
impl PrepareProcessImportHost for Fiber<'_> {
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        if self.host.beam_enabled {
            Ok(())
        } else {
            Err(ImportError::Unavailable)
        }
    }
}

impl FiberProcessImportHost for Fiber<'_> {
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> Result<ImportReply, ImportError> {
        if !self.host.beam_enabled {
            return Err(ImportError::Unavailable);
        }
        match self.park(FiberDesire::ApplyBeam {
            module: registration.module.to_owned(),
            function: registration.function.to_owned(),
            args,
            catch_exceptions: true,
        }) {
            Ok(FiberResume::ApplyResult(Ok(slab))) => Ok(self.wrap_import_reply(*slab)),
            Ok(FiberResume::ApplyResult(Err(err))) => Err(self.apply_error_to_import_error(err)),
            Ok(_) => unwind_cancelled(),
            Err(Cancelled) => Err(ImportError::VmStopped),
        }
    }
}

fn duration_to_sleep_ms(duration: Duration) -> u64 {
    if duration.is_zero() {
        return 0;
    }
    let ms = duration.as_millis();
    let rem_nanos = duration.subsec_nanos() % 1_000_000;
    let rounded = if rem_nanos > 0 {
        ms.saturating_add(1)
    } else {
        ms
    };
    u64::try_from(rounded).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coroutine::{FiberBuild, FiberStepOutcome, PinnedCoroutine};
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE};
    use dreamvm_nif::core_codec::{
        BeamDecode, CoreDecodeError, TurnDecoder, encode_to_detached_slab,
    };
    use dreamvm_resources::core_resource::{CorePid, CoreResourceOwnerRegistry};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_host_ctx() -> (FiberHostContext, Arc<CoreResourceOwnerRegistry>) {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let nodes = Arc::new(NodeIdentityTable::new());
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        let cpid = CorePid::new(0, 1);
        let local_node = Atom::known("nonode@nohost");
        let ctx = FiberHostContext {
            raw_pid: cpid.raw(),
            resource_owner: owners.owner_for(cpid),
            atoms,
            resources,
            nodes,
            local_node,
            creation: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            beam_enabled: true,
            timers: None,
            signals: None,
        };
        (ctx, owners)
    }

    fn alloc_local_ref(owner: &mut RegionOwner, ref_id: u64) -> RawWord {
        owner.reserve_young(2);
        let idx = owner.young_top;
        owner.young[idx] = RawWord::local_ref_header();
        owner.young[idx + 1] = RawWord(ref_id);
        owner.young_top = idx + 2;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
    }

    fn alloc_cons(owner: &mut RegionOwner, head: RawWord, tail: RawWord) -> RawWord {
        owner.reserve_young(2);
        let idx = owner.young_top;
        owner.young[idx] = head;
        owner.young[idx + 1] = tail;
        owner.young_top = idx + 2;
        RawWord::direct(TAG_CONS, SPACE_YOUNG, idx)
    }

    fn alloc_tuple(owner: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
        owner.reserve_young(1 + elems.len());
        let idx = owner.young_top;
        owner.young[idx] = RawWord::tuple_header(elems.len());
        for (i, &w) in elems.iter().enumerate() {
            owner.young[idx + 1 + i] = w;
        }
        owner.young_top = idx + 1 + elems.len();
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
    }

    fn owner_word_to_slab(owner: &mut RegionOwner, raw: RawWord) -> DetachedTermSlab {
        owner
            .with_heap_mut(|h| DetachedTermSlab::from_heap(h, raw).unwrap())
            .unwrap()
            .0
    }

    #[test]
    fn classify_node_events_rejects_invalid_fields_and_accepts_undefined_conn_id() {
        let (ctx, _owners) = make_host_ctx();
        let peer = Atom::known("peer@host");

        // Valid map with numeric connection_id, node_type, and extra ignored field.
        let mut map = BTreeMap::new();
        map.insert(Atom::known("connection_id"), OwnedTerm::from_i64(7));
        map.insert(
            Atom::known("node_type"),
            OwnedTerm::from_atom(Atom::known("visible")),
        );
        map.insert(Atom::known("extra"), OwnedTerm::from_i64(99));
        let slab = encode_to_detached_slab(
            &(Atom::known("nodeup"), peer.clone(), map),
            Arc::clone(&ctx.atoms),
            None,
        )
        .unwrap();
        match classify_delivery_slab::<u64>(
            slab,
            &ctx.atoms,
            Some(&ctx.resources),
            Some(&ctx.nodes),
            &ctx.local_node,
            0,
        ) {
            Delivery::NodeUp { node, info } => {
                assert_eq!(node.as_str(), "peer@host");
                assert_eq!(
                    info,
                    NodeInfo {
                        connection_id: Some(7),
                        node_type: Some(NodeType::Visible),
                    }
                );
            }
            other => panic!("expected NodeUp, got {other:?}"),
        }

        // Valid proplist with OTP `undefined` connection_id sentinel and hidden node_type.
        let list = vec![
            (
                Atom::known("connection_id"),
                OwnedTerm::from_atom(Atom::known("undefined")),
            ),
            (
                Atom::known("node_type"),
                OwnedTerm::from_atom(Atom::known("hidden")),
            ),
        ];
        let slab = encode_to_detached_slab(
            &(Atom::known("nodeup"), peer.clone(), list),
            Arc::clone(&ctx.atoms),
            None,
        )
        .unwrap();
        match classify_delivery_slab::<u64>(
            slab,
            &ctx.atoms,
            Some(&ctx.resources),
            Some(&ctx.nodes),
            &ctx.local_node,
            0,
        ) {
            Delivery::NodeUp { info, .. } => {
                assert_eq!(
                    info,
                    NodeInfo {
                        connection_id: None,
                        node_type: Some(NodeType::Hidden),
                    }
                );
            }
            other => panic!("expected NodeUp, got {other:?}"),
        }

        // Invalid connection_id (non-integer, non-undefined) must fall through to Foreign.
        let mut bad_conn = BTreeMap::new();
        bad_conn.insert(
            Atom::known("connection_id"),
            OwnedTerm::from_atom(Atom::known("bogus")),
        );
        let slab = encode_to_detached_slab(
            &(Atom::known("nodeup"), peer.clone(), bad_conn),
            Arc::clone(&ctx.atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                slab,
                &ctx.atoms,
                Some(&ctx.resources),
                Some(&ctx.nodes),
                &ctx.local_node,
                0,
            ),
            Delivery::Foreign(_)
        ));

        // Invalid node_type must fall through to Foreign.
        let mut bad_type = BTreeMap::new();
        bad_type.insert(
            Atom::known("node_type"),
            OwnedTerm::from_atom(Atom::known("bogus")),
        );
        let slab = encode_to_detached_slab(
            &(Atom::known("nodeup"), peer.clone(), bad_type),
            Arc::clone(&ctx.atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                slab,
                &ctx.atoms,
                Some(&ctx.resources),
                Some(&ctx.nodes),
                &ctx.local_node,
                0,
            ),
            Delivery::Foreign(_)
        ));

        // NodeDown known and custom reasons.
        let mut down_map = BTreeMap::new();
        down_map.insert(
            Atom::known("nodedown_reason"),
            OwnedTerm::from_atom(Atom::known("connection_closed")),
        );
        let slab = encode_to_detached_slab(
            &(Atom::known("nodedown"), peer, down_map),
            Arc::clone(&ctx.atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                slab,
                &ctx.atoms,
                Some(&ctx.resources),
                Some(&ctx.nodes),
                &ctx.local_node,
                0,
            ),
            Delivery::NodeDown {
                reason: Some(NodeDownReason::ConnectionClosed),
                ..
            }
        ));
    }

    #[test]
    fn classify_call_validates_from_arity_and_alias_tag_shapes() {
        let (ctx, _owners) = make_host_ctx();
        let gen_call = RawWord::atom(ctx.atoms.intern("$gen_call"));
        let alias_atom = RawWord::atom(ctx.atoms.intern("alias"));
        let extra_atom = RawWord::atom(ctx.atoms.intern("extra"));
        let req_w = RawWord::small(42);
        let client_pid = ctx.raw_pid;
        let alias_id: u64 = 0x8000_0000_0000_0007;
        let mon_id: u64 = 0x0000_0000_0000_0011;

        // 1. 3-element `From` tuple must NOT match `Delivery::Call`.
        let mut owner = RegionOwner::with_capacity(64, 8);
        let ref_w = alloc_local_ref(&mut owner, alias_id);
        let from3 = alloc_tuple(&mut owner, &[client_pid, ref_w, extra_atom]);
        let env3 = alloc_tuple(&mut owner, &[gen_call, from3, req_w]);
        let slab3 = owner_word_to_slab(&mut owner, env3);
        assert!(matches!(
            classify_delivery_slab::<u64>(
                slab3,
                &ctx.atoms,
                Some(&ctx.resources),
                Some(&ctx.nodes),
                &ctx.local_node,
                0,
            ),
            Delivery::Foreign(_)
        ));

        // 2. `[alias, Ref, extra]` (3-element proper list) must NOT extract `tag_ref_id`.
        let mut owner = RegionOwner::with_capacity(64, 8);
        let ref_w = alloc_local_ref(&mut owner, alias_id);
        let l3 = alloc_cons(&mut owner, extra_atom, RawWord::nil());
        let l2 = alloc_cons(&mut owner, ref_w, l3);
        let tag_extra = alloc_cons(&mut owner, alias_atom, l2);
        let from = alloc_tuple(&mut owner, &[client_pid, tag_extra]);
        let env = alloc_tuple(&mut owner, &[gen_call, from, req_w]);
        let slab = owner_word_to_slab(&mut owner, env);
        match classify_delivery_slab::<u64>(
            slab,
            &ctx.atoms,
            Some(&ctx.resources),
            Some(&ctx.nodes),
            &ctx.local_node,
            0,
        ) {
            Delivery::Call { msg: 42, from } => {
                assert_eq!(from.tag_ref_id, None);
            }
            other => panic!("expected Call with tag_ref_id=None, got {other:?}"),
        }

        // 3. Exact 2-element proper list `[alias, Ref]` extracts `tag_ref_id`.
        let mut owner = RegionOwner::with_capacity(64, 8);
        let ref_w = alloc_local_ref(&mut owner, alias_id);
        let l2 = alloc_cons(&mut owner, ref_w, RawWord::nil());
        let tag_proper2 = alloc_cons(&mut owner, alias_atom, l2);
        let from = alloc_tuple(&mut owner, &[client_pid, tag_proper2]);
        let env = alloc_tuple(&mut owner, &[gen_call, from, req_w]);
        let slab = owner_word_to_slab(&mut owner, env);
        match classify_delivery_slab::<u64>(
            slab,
            &ctx.atoms,
            Some(&ctx.resources),
            Some(&ctx.nodes),
            &ctx.local_node,
            0,
        ) {
            Delivery::Call { msg: 42, from } => {
                assert_eq!(from.tag_ref_id, Some(alias_id));
            }
            other => panic!("expected Call with alias_id, got {other:?}"),
        }

        // 4. Nested `[[alias | Alias] | Mon]` from OTP `gen_server:multi_call` extracts `alias_id`.
        let mut owner = RegionOwner::with_capacity(64, 8);
        let ref_w = alloc_local_ref(&mut owner, alias_id);
        let mon_w = alloc_local_ref(&mut owner, mon_id);
        let inner = alloc_cons(&mut owner, alias_atom, ref_w);
        let nested = alloc_cons(&mut owner, inner, mon_w);
        let from = alloc_tuple(&mut owner, &[client_pid, nested]);
        let env = alloc_tuple(&mut owner, &[gen_call, from, req_w]);
        let slab = owner_word_to_slab(&mut owner, env);
        match classify_delivery_slab::<u64>(
            slab,
            &ctx.atoms,
            Some(&ctx.resources),
            Some(&ctx.nodes),
            &ctx.local_node,
            0,
        ) {
            Delivery::Call { msg: 42, from } => {
                assert_eq!(from.tag_ref_id, Some(alias_id));
            }
            other => panic!("expected Call with nested multi_call alias_id, got {other:?}"),
        }
    }

    #[test]
    fn materialize_slab_into_owner_retry_clears_abandoned_binary_slots() {
        let (ctx, _owners) = make_host_ctx();
        let payload = ("a".repeat(128), 1_u64, 2_u64, 3_u64, 4_u64, 5_u64, 6_u64);
        let slab = encode_to_detached_slab(&payload, Arc::clone(&ctx.atoms), None).unwrap();
        assert_eq!(slab.bins.active_count(), 1);

        // Deliberately tiny initial capacity so the first copy attempt overflows after
        // registering the refc binary backing slot.
        let mut owner = RegionOwner::with_capacity(4, 0);
        // A slot that predates the retry loop must survive the overflow rollback.
        owner.bins.alloc_shared_bytes(b"pre-existing");
        assert_eq!(owner.bins.active_count(), 1);
        assert!(materialize_slab_into_owner(&mut owner, &slab).is_some());
        assert_eq!(
            owner.bins.active_count(),
            2,
            "overflow retry must keep the pre-existing slot and not leave first-attempt \
             binary backing slots behind"
        );
        assert_eq!(owner.bins.slots.len(), 2);
        assert_eq!(
            owner.bins.get_slice(0, 12),
            Some(b"pre-existing".as_slice())
        );
    }

    #[test]
    fn send_cast_reply_call_and_exit_check_liveness_before_encoding() {
        let (ctx, _owners) = make_host_ctx();
        let results = Arc::new(std::sync::Mutex::new(Vec::<(&'static str, bool)>::new()));
        let results_clone = Arc::clone(&results);

        let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), move |fiber| {
            let pid = fiber.self_pid();
            let raw_pid = fiber.raw_pid();
            let results_drop = Arc::clone(&results_clone);

            // Park once, then trigger teardown by dropping `coro` from the owning thread.
            // Inside the destructor, `!channel::is_installed()` holds, so every verb must
            // report `VmStopped` BEFORE running `BeamEncode` (which fails on `f64::NAN`)
            // or `IntoStopReason` (which panics on a >255-char `&str`).
            struct TeardownCheck<'a, 'y> {
                fiber: &'a mut Fiber<'y>,
                pid: ErlPid,
                raw_pid: RawWord,
                results: Arc<std::sync::Mutex<Vec<(&'static str, bool)>>>,
            }
            impl Drop for TeardownCheck<'_, '_> {
                fn drop(&mut self) {
                    let mut log = self.results.lock().unwrap();
                    let send_ok = matches!(
                        self.fiber.send(self.raw_pid, f64::NAN),
                        Err(FiberSendError::VmStopped)
                    );
                    log.push(("send", send_ok));
                    let cast_ok = matches!(
                        self.fiber.cast(self.raw_pid, f64::NAN),
                        Err(FiberSendError::VmStopped)
                    );
                    log.push(("cast", cast_ok));
                    let reply_to = ReplyTo {
                        client_pid: self.pid.clone(),
                        raw_client: self.raw_pid,
                        tag_ref_id: None,
                        tag: dreamvm_core_actor::DetachedTerm::immediate(RawWord::nil()),
                    };
                    let reply_ok = matches!(
                        self.fiber.reply(reply_to, f64::NAN),
                        Err(FiberSendError::VmStopped)
                    );
                    log.push(("reply", reply_ok));
                    let call_ok = matches!(
                        self.fiber.call_raw::<f64, u64>(
                            self.raw_pid,
                            f64::NAN,
                            Duration::from_secs(1)
                        ),
                        Err(FiberCallError::VmStopped)
                    );
                    log.push(("call_raw", call_ok));
                    let overlong = "x".repeat(300);
                    let exit_ok = matches!(
                        self.fiber.exit(&self.pid, overlong.as_str()),
                        Err(ProcessEffectError::VmStopped)
                    );
                    log.push(("exit", exit_ok));
                }
            }

            let guard = TeardownCheck {
                fiber,
                pid,
                raw_pid,
                results: results_drop,
            };
            let _ = guard.fiber.recv_raw();
            Ok(())
        })
        .unwrap();
        coro.set_host_context(ctx);
        assert!(matches!(
            coro.step(FiberResume::Start),
            FiberStepOutcome::Yielded(ref d) if matches!(**d, FiberDesire::Recv { deadline: None })
        ));
        drop(coro);

        let recorded = results.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                ("send", true),
                ("cast", true),
                ("reply", true),
                ("call_raw", true),
                ("exit", true),
            ]
        );
    }

    #[test]
    fn register_refuses_names_that_cannot_be_atoms_without_parking() {
        let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), move |fiber| {
            for bad in ["n".repeat(256), "é".repeat(256)] {
                let err = fiber
                    .register(&bad)
                    .expect_err("an unrepresentable name must be refused locally");
                assert!(err.starts_with("invalid process name"), "{err}");
            }
            Ok(())
        })
        .unwrap();
        let (ctx, _owners) = make_host_ctx();
        coro.set_host_context(ctx);
        assert!(matches!(
            coro.step(FiberResume::Start),
            FiberStepOutcome::Completed(crate::coroutine::FiberTerminal::Normal)
        ));
    }

    #[test]
    fn register_forwards_a_valid_name_to_the_host() {
        let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), move |fiber| {
            fiber.register("worker").expect("host accepts the name");
            Ok(())
        })
        .unwrap();
        let (ctx, _owners) = make_host_ctx();
        coro.set_host_context(ctx);
        assert!(matches!(
            coro.step(FiberResume::Start),
            FiberStepOutcome::Yielded(ref d)
                if matches!(&**d, FiberDesire::Register { name } if name == "worker")
        ));
        assert!(matches!(
            coro.step(FiberResume::Registered(Ok(()))),
            FiberStepOutcome::Completed(crate::coroutine::FiberTerminal::Normal)
        ));
    }

    #[test]
    fn decode_slab_detailed_invokes_custom_decoder_once() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        CALLS.store(0, Ordering::SeqCst);

        struct FailFirstThenSucceed;
        impl<'a> BeamDecode<'a> for FailFirstThenSucceed {
            fn decode_beam<'turn>(
                _dec: &TurnDecoder<'a, 'turn>,
                _word: BrandWord<'turn>,
            ) -> Result<Self, CoreDecodeError> {
                let n = CALLS.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Err(CoreDecodeError::WrongType {
                        expected: "first_attempt",
                        actual: "integer",
                    })
                } else {
                    Ok(Self)
                }
            }
        }

        let (ctx, _owners) = make_host_ctx();
        let reply_slab = encode_to_detached_slab(&42_u64, Arc::clone(&ctx.atoms), None).unwrap();
        let saw_result_decode = Arc::new(AtomicUsize::new(0));
        let saw_clone = Arc::clone(&saw_result_decode);

        let mut coro = PinnedCoroutine::from_body(FiberBuild::default(), move |fiber| {
            let mfa = Mfa::new(Atom::known("demo"), Atom::known("run"), 0);
            let err = fiber
                .apply_typed_caught::<FailFirstThenSucceed, ()>(&mfa, ())
                .err()
                .expect("first decode failure must not be retried into Ok");
            if let FiberApplyError::ResultDecode(failure) = err {
                assert!(matches!(
                    failure.error,
                    CoreDecodeError::WrongType {
                        expected: "first_attempt",
                        ..
                    }
                ));
                assert_eq!(failure.raw_term.decode::<u64>().unwrap(), 42);
                saw_clone.fetch_add(1, Ordering::SeqCst);
            } else {
                panic!("expected ResultDecode, got {err:?}");
            }
            Ok(())
        })
        .unwrap();
        coro.set_host_context(ctx);
        assert!(matches!(
            coro.step(FiberResume::Start),
            FiberStepOutcome::Yielded(ref d) if matches!(**d, FiberDesire::ApplyBeam { .. })
        ));
        assert!(matches!(
            coro.step(FiberResume::ApplyResult(Ok(Box::new(reply_slab)))),
            FiberStepOutcome::Completed(crate::coroutine::FiberTerminal::Normal)
        ));
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(saw_result_decode.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn classify_pg_events_validates_arity_and_event_tag() {
        let (ctx, _owners) = make_host_ctx();
        let pid = dreamvm_core_word::erly_bridge::local_raw_word_to_erly_pid(
            ctx.raw_pid,
            &ctx.local_node,
            0,
        )
        .unwrap();
        let mref = ErlRef::new(ctx.local_node.clone(), 0, &[1, 0, 0]).unwrap();

        let join_slab = encode_to_detached_slab(
            &(
                mref.clone(),
                Atom::known("join"),
                Atom::known("grp"),
                vec![pid.clone()],
            ),
            Arc::clone(&ctx.atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                join_slab,
                &ctx.atoms,
                Some(&ctx.resources),
                Some(&ctx.nodes),
                &ctx.local_node,
                0,
            ),
            Delivery::PgJoin { .. }
        ));

        let extra_slab = encode_to_detached_slab(
            &(
                mref.clone(),
                Atom::known("join"),
                Atom::known("grp"),
                vec![pid.clone()],
                99_u64,
            ),
            Arc::clone(&ctx.atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                extra_slab,
                &ctx.atoms,
                Some(&ctx.resources),
                Some(&ctx.nodes),
                &ctx.local_node,
                0,
            ),
            Delivery::Foreign(_)
        ));

        let bad_tag_slab = encode_to_detached_slab(
            &(mref, Atom::known("other"), Atom::known("grp"), vec![pid]),
            Arc::clone(&ctx.atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                bad_tag_slab,
                &ctx.atoms,
                Some(&ctx.resources),
                Some(&ctx.nodes),
                &ctx.local_node,
                0,
            ),
            Delivery::Foreign(_)
        ));
    }
}
