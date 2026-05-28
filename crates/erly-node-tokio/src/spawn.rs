use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

use crate::error::NodeError;

/// The module, function, and arity of a spawn request.
pub struct SpawnMfa {
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Arity.
    pub arity: u32,
}

/// Spawn options extracted from a `SPAWN_REQUEST` message.
pub struct SpawnOpts {
    /// Whether to link the spawned process to the requester.
    pub link: bool,
    /// Whether to monitor the spawned process from the requester.
    pub monitor: bool,
    /// The group leader pid, if specified.
    pub group_leader: Option<Pid>,
    /// Requested priority option, if specified.
    pub priority: Option<Atom>,
    /// Requested max heap size option, if specified.
    pub max_heap_size: Option<u64>,
    /// Any option terms not recognised by erly-node-tokio.
    pub other: Vec<Term>,
}

/// A fully-decoded inbound `SPAWN_REQUEST` or `SPAWN_REQUEST_TT` message.
pub struct SpawnRequest {
    /// The requesting process.
    pub from: Pid,
    /// The request reference.
    pub ref_: Ref,
    /// The requested MFA.
    pub mfa: SpawnMfa,
    /// The spawn argument list as a single payload term.
    pub args: Term,
    /// The spawn options.
    pub opts: SpawnOpts,
    /// The trace token term, if this was a `SPAWN_REQUEST_TT` (op 30).
    pub trace_token: Option<Term>,
}

/// Consumer-supplied handler for inbound `SPAWN_REQUEST` messages.
///
/// Mode B/C nodes call this handler when a peer sends a spawn request.
/// Consumers either reply immediately or take ownership of the reply with
/// [`SpawnDecision::Defer`].
pub trait SpawnHandler: Send + Sync {
    /// Decide what to do with the incoming spawn request.
    fn handle(&self, request: SpawnRequest) -> SpawnDecision;
}

/// The handler's decision for a `SPAWN_REQUEST`.
pub enum SpawnDecision {
    /// Reply now.
    Reply(SpawnResponse),
    /// Take ownership of the reply. The consumer must reply later through
    /// [`NodeReplyHandle::reply_spawn_request`].
    Defer(SpawnRequestHandle),
}

/// The reply to a `SPAWN_REQUEST`.
pub enum SpawnResponse {
    /// Accepted: here is the local pid we spawned.
    Accepted {
        /// The freshly-spawned local pid.
        pid: Pid,
    },
    /// Refused.
    Refused {
        /// The refuse reason atom.
        reason: Atom,
    },
}

impl SpawnResponse {
    /// `SpawnResponse::Refused { reason: atom("system_limit") }`.
    pub fn default_refused() -> SpawnResponse {
        let reason = Atom::from_utf8(b"system_limit").expect("system_limit is valid UTF-8");
        SpawnResponse::Refused { reason }
    }
}

/// Opaque handle for a deferred `SPAWN_REQUEST` reply.
///
/// Construct this inside [`SpawnHandler::handle`] when returning
/// [`SpawnDecision::Defer`]. `peer`, `request_id`, and `to` come from the
/// inbound request; `link` and `monitor` come from [`SpawnRequest::opts`].
pub struct SpawnRequestHandle {
    pub(crate) peer: NodeName,
    pub(crate) request_id: Ref,
    pub(crate) to: Pid,
    pub(crate) link: bool,
    pub(crate) monitor: bool,
}

impl SpawnRequestHandle {
    /// Build a deferred-reply handle from the fields of the inbound
    /// `SPAWN_REQUEST`.
    pub fn new(peer: NodeName, request_id: Ref, to: Pid, link: bool, monitor: bool) -> Self {
        Self {
            peer,
            request_id,
            to,
            link,
            monitor,
        }
    }
}

/// Cloneable side-handle for sending deferred spawn replies.
#[derive(Clone)]
pub struct NodeReplyHandle {
    pub(crate) core: std::sync::Weak<tokio::sync::Mutex<crate::core::NodeCore>>,
}

impl NodeReplyHandle {
    pub(crate) fn new(core: std::sync::Weak<tokio::sync::Mutex<crate::core::NodeCore>>) -> Self {
        Self { core }
    }

    /// Send a deferred `SPAWN_REPLY` to the requesting peer.
    ///
    /// If the node or peer is gone, this is a silent no-op, matching fire-and-
    /// forget distribution send semantics.
    pub async fn reply_spawn_request(
        &self,
        handle: SpawnRequestHandle,
        response: SpawnResponse,
    ) -> Result<(), NodeError> {
        let Some(core) = self.core.upgrade() else {
            return Ok(());
        };
        let mut core = core.lock().await;
        core.send_spawn_reply(&handle, response);
        Ok(())
    }
}
