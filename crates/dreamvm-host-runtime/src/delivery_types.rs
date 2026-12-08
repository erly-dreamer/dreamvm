#![forbid(unsafe_code)]

//! Pure-Rust process delivery, reply, monitor, and exit vocabulary when `feature = "fiber"`
//! (`dreamvm-fiber` / `corosensei`) is disabled.

use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_heap::term_cmp::{collect_map_pairs, map_size};
use dreamvm_core_word::{
    ATOM_DOWN, AtomTable, BrandWord, HDR_SUBTAG_MASK, HDR_TUPLE, NodeIdentityTable, RawWord,
    TAG_BOXED, TAG_TUPLE,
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

/// Accepted exit-reason types for [`ProcessExit::stop`] and [`ProcessExit::shutdown_with`].
pub trait IntoProcessExitReason {
    /// Convert into an exit reason atom name.
    fn into_process_exit_reason(self) -> String;
}

impl IntoProcessExitReason for &str {
    fn into_process_exit_reason(self) -> String {
        self.to_owned()
    }
}

impl IntoProcessExitReason for String {
    fn into_process_exit_reason(self) -> String {
        self
    }
}

impl IntoProcessExitReason for Atom {
    fn into_process_exit_reason(self) -> String {
        self.as_str().to_owned()
    }
}

impl IntoProcessExitReason for &Atom {
    fn into_process_exit_reason(self) -> String {
        self.as_str().to_owned()
    }
}

impl IntoProcessExitReason for OwnedTerm {
    fn into_process_exit_reason(self) -> String {
        self.as_portable_atom()
            .map(|a| a.as_str().to_owned())
            .unwrap_or_else(|| "stopped".to_owned())
    }
}

/// Explicit exit reason returned by a process body (`Err(ProcessExit)`).
///
/// OTP recognises three graceful exit reasons that do not trigger `transient`
/// supervisor restarts: `:normal`, bare `:shutdown`, and `{:shutdown, Detail}`.
/// Use [`ProcessExit::normal`], [`ProcessExit::shutdown`], and
/// [`ProcessExit::shutdown_with`] respectively.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub struct ProcessExit {
    /// Canonical exit reason atom name (`"normal"`, `"shutdown"`, or a custom
    /// stop reason). When [`shutdown_detail`](Self::shutdown_detail) is `Some`,
    /// this is always `"shutdown"`.
    pub reason_atom: String,
    /// When present, the exit reason is `{shutdown, detail}` rather than a
    /// bare atom. OTP supervisors treat this as a graceful (non-restartable)
    /// shutdown.
    shutdown_detail: Option<String>,
}

impl std::fmt::Display for ProcessExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.shutdown_detail {
            Some(detail) => write!(f, "process exited with reason '{{shutdown, {detail}}}'"),
            None => write!(f, "process exited with reason '{}'", self.reason_atom),
        }
    }
}

impl ProcessExit {
    /// Normal OTP process exit (`:normal`).
    #[must_use]
    pub fn normal() -> Self {
        Self {
            reason_atom: "normal".to_owned(),
            shutdown_detail: None,
        }
    }

    /// Bare orderly OTP shutdown exit (`:shutdown`).
    #[must_use]
    pub fn shutdown() -> Self {
        Self {
            reason_atom: "shutdown".to_owned(),
            shutdown_detail: None,
        }
    }

    /// Orderly OTP shutdown with a detail reason (`{:shutdown, detail}`).
    ///
    /// OTP supervisors treat `{shutdown, _}` as a graceful exit that does not
    /// trigger `transient` restarts. Empty detail and the detail `"shutdown"`
    /// are preserved. Detail beyond the 255-character atom limit is a UTF-8
    /// binary.
    #[must_use]
    pub fn shutdown_with(detail: impl IntoProcessExitReason) -> Self {
        Self {
            reason_atom: "shutdown".to_owned(),
            shutdown_detail: Some(detail.into_process_exit_reason()),
        }
    }

    /// Abnormal stop with an explicit reason (`&str`, `String`, `Atom`, or `OwnedTerm`).
    #[must_use]
    pub fn stop(reason: impl IntoProcessExitReason) -> Self {
        Self {
            reason_atom: reason.into_process_exit_reason(),
            shutdown_detail: None,
        }
    }

    /// Whether this exit is graceful (`normal`, `shutdown`, or `{shutdown, _}`).
    #[must_use]
    pub fn is_graceful(&self) -> bool {
        matches!(self.reason_atom.as_str(), "normal" | "shutdown")
    }

    /// The shutdown detail, if this is a `{shutdown, detail}` exit.
    #[must_use]
    pub fn shutdown_detail(&self) -> Option<&str> {
        self.shutdown_detail.as_deref()
    }
}

impl From<&str> for ProcessExit {
    fn from(s: &str) -> Self {
        Self::stop(s)
    }
}

impl From<String> for ProcessExit {
    fn from(s: String) -> Self {
        Self::stop(s)
    }
}

impl From<Atom> for ProcessExit {
    fn from(a: Atom) -> Self {
        Self::stop(a.as_str())
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn shutdown_bare_is_graceful() {
        let exit = ProcessExit::shutdown();
        assert_eq!(exit.reason_atom, "shutdown");
        assert!(exit.shutdown_detail.is_none());
        assert!(exit.is_graceful());
    }

    #[test]
    fn shutdown_with_detail_is_graceful() {
        let exit = ProcessExit::shutdown_with("drain_timeout");
        assert_eq!(exit.reason_atom, "shutdown");
        assert_eq!(exit.shutdown_detail(), Some("drain_timeout"));
        assert!(exit.is_graceful());
    }

    #[test]
    fn shutdown_with_preserves_empty_and_literal_shutdown_details() {
        for detail in ["", "shutdown"] {
            let exit = ProcessExit::shutdown_with(detail);
            assert_eq!(exit.reason_atom, "shutdown");
            assert_eq!(exit.shutdown_detail(), Some(detail));
        }
    }

    #[test]
    fn stop_is_not_graceful() {
        let exit = ProcessExit::stop("killed");
        assert!(!exit.is_graceful());
        assert!(exit.shutdown_detail.is_none());
    }

    #[test]
    fn normal_is_graceful() {
        assert!(ProcessExit::normal().is_graceful());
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
    /// The target handle belongs to a different VM instance.
    #[error("process {pid} belongs to a different VM")]
    ForeignProcessHandle {
        /// The foreign process's PID.
        pid: ErlPid,
    },
    /// The host could not start the timer worker thread.
    #[error("timer worker thread failed to start: {0}")]
    TimerWorkerSpawn(String),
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
    /// VM that accepted the call, including calls from remote nodes.
    #[doc(hidden)]
    pub vm_id: u64,
    /// Canonical caller PID.
    pub client_pid: ErlPid,
    /// Immediate local caller `RawWord`, or `RawWord::nil()` for a caller on another node.
    pub raw_client: RawWord,
    /// Direct local/alias reference ID when `Tag` is `Ref`, `[alias | Ref]`,
    /// `[alias, Ref]`, or `[[alias | Ref] | _]`.
    pub tag_ref_id: Option<u64>,
    /// Exact `Tag` term echoed in `{Tag, Reply}`.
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
    /// A message the VM could not copy out of the mailbox, because it is too
    /// large or malformed. It has left the mailbox and its content is lost.
    Unreadable,
}

/// The `Info` of a `nodeup` or `nodedown` message.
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

fn classify_kernel_event<'a, 'turn, T>(
    dec: &TurnDecoder<'a, 'turn>,
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    atoms: &AtomTable,
    bw: BrandWord<'turn>,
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

/// Errors produced by synchronous call operations.
#[derive(thiserror::Error)]
pub enum FiberCallError {
    /// Target VM or process has shut down.
    #[error("VM or process is stopped")]
    VmStopped,
    /// Process attempted to `$gen_call` its own PID (`calling_self`).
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

/// The tag of the message a trapped OS signal arrives as: `{'$dreamvm_signal', SigName}`.
pub const SIGNAL_TAG: &str = "$dreamvm_signal";

/// Classify a detached mailbox message slab into a typed [`Delivery<T>`].
#[allow(clippy::too_many_lines)]
pub fn classify_delivery_slab<T>(
    slab: DetachedTermSlab,
    vm_id: u64,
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
                vm_id,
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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_nif::core_codec::encode_to_detached_slab;

    fn test_tables() -> (
        Arc<AtomTable>,
        Arc<SharedColdResourceTable>,
        Arc<NodeIdentityTable>,
        Atom,
    ) {
        (
            Arc::new(AtomTable::with_bootstrap()),
            Arc::new(SharedColdResourceTable::new()),
            Arc::new(NodeIdentityTable::new()),
            Atom::known("nonode@nohost"),
        )
    }

    #[test]
    fn classify_gen_call_rejects_non_pair_from_and_extracts_nested_multi_call_alias() {
        let (atoms, resources, nodes, local_node) = test_tables();
        let pid = ErlPid::new(local_node.clone(), 1, 0, 0);
        let alias_id: u64 = dreamvm_core_actor::ALIAS_REF_FLAG | 42;
        let alias_ref = crate::core_host::homes::local_erl_ref(&local_node, 0, alias_id);

        // 3-tuple From must not classify as Delivery::Call.
        let bad_from = encode_to_detached_slab(
            &(
                Atom::known("$gen_call"),
                (pid.clone(), alias_ref.clone(), 99_u64),
                7_u64,
            ),
            Arc::clone(&atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                bad_from,
                1,
                &atoms,
                Some(&resources),
                Some(&nodes),
                &local_node,
                0,
            ),
            Delivery::Foreign(_)
        ));

        // Nested `[[alias | Alias] | Node]` multi_call tag extracts alias id.
        let mut owner = RegionOwner::with_capacity(64, 8);
        let root = {
            let alias_atom = RawWord::atom(atoms.intern("alias"));
            let gen_call_atom = RawWord::atom(atoms.intern("$gen_call"));
            let node_atom = RawWord::atom(atoms.intern("nonode@nohost"));
            let client_raw = RawWord::local_pid(0, 1, 0);
            let ref_w = owner
                .with_heap_mut(|h| {
                    let idx = h.young_top;
                    h.young[idx] = RawWord::local_ref_header();
                    h.young[idx + 1] = RawWord(alias_id);
                    h.young_top = idx + 2;
                    RawWord::direct(TAG_BOXED, dreamvm_core_word::SPACE_YOUNG, idx)
                })
                .unwrap()
                .0;
            let inner = owner.try_alloc_cons(alias_atom, ref_w).unwrap();
            let outer = owner.try_alloc_cons(inner, node_atom).unwrap();
            let from = owner.try_alloc_tuple2(client_raw, outer).unwrap();
            owner.reserve_young(4);
            let idx = owner.young_top;
            owner.young[idx] = RawWord::tuple_header(3);
            owner.young[idx + 1] = gen_call_atom;
            owner.young[idx + 2] = from;
            owner.young[idx + 3] = RawWord::small(11);
            owner.young_top = idx + 4;
            RawWord::direct(TAG_TUPLE, dreamvm_core_word::SPACE_YOUNG, idx)
        };
        let slab = subterm_to_slab(&mut owner, root).unwrap();
        match classify_delivery_slab::<u64>(
            slab,
            1,
            &atoms,
            Some(&resources),
            Some(&nodes),
            &local_node,
            0,
        ) {
            Delivery::Call { msg, from } => {
                assert_eq!(msg, 11);
                assert_eq!(from.tag_ref_id, Some(alias_id));
            }
            other => panic!("expected Delivery::Call, got {other:?}"),
        }
    }

    #[test]
    fn classify_pg_and_node_events_validate_arity_and_fields() {
        let (atoms, resources, nodes, local_node) = test_tables();
        let pid = ErlPid::new(local_node.clone(), 1, 0, 0);
        let mref = ErlRef::new(local_node.clone(), 0, &[5, 0, 0]).unwrap();

        let join_slab = encode_to_detached_slab(
            &(
                mref.clone(),
                Atom::known("join"),
                Atom::known("grp"),
                vec![pid.clone()],
            ),
            Arc::clone(&atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                join_slab,
                1,
                &atoms,
                Some(&resources),
                Some(&nodes),
                &local_node,
                0,
            ),
            Delivery::PgJoin { .. }
        ));

        let extra_pg = encode_to_detached_slab(
            &(
                mref,
                Atom::known("join"),
                Atom::known("grp"),
                vec![pid],
                1_u64,
            ),
            Arc::clone(&atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                extra_pg,
                1,
                &atoms,
                Some(&resources),
                Some(&nodes),
                &local_node,
                0,
            ),
            Delivery::Foreign(_)
        ));

        let bad_nodeup = encode_to_detached_slab(
            &(
                Atom::known("nodeup"),
                Atom::known("a@host"),
                vec![(Atom::known("node_type"), Atom::known("bogus"))],
            ),
            Arc::clone(&atoms),
            None,
        )
        .unwrap();
        assert!(matches!(
            classify_delivery_slab::<u64>(
                bad_nodeup,
                1,
                &atoms,
                Some(&resources),
                Some(&nodes),
                &local_node,
                0,
            ),
            Delivery::Foreign(_)
        ));
    }
}
