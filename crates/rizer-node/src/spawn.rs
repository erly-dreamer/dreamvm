use rizer_etf::Term;
use rizer_symbols::{Atom, Pid, Ref};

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
    /// Any option terms not recognised by rizer-node.
    pub other: Vec<Term>,
}

/// A fully-decoded inbound `SPAWN_REQUEST` or `SPAWN_REQUEST_TT` message.
pub struct SpawnRequest {
    /// The requesting process.
    pub from: Pid,
    /// The request reference (used as the SPAWN_REPLY correlation key).
    pub ref_: Ref,
    /// The requested MFA.
    pub mfa: SpawnMfa,
    /// The argument list.
    pub args: Vec<Term>,
    /// The spawn options.
    pub opts: SpawnOpts,
    /// The trace token term, if this was a `SPAWN_REQUEST_TT` (op 30).
    pub trace_token: Option<Term>,
}

/// Consumer-supplied handler for inbound `SPAWN_REQUEST` messages.
pub trait SpawnHandler: Send + Sync {
    /// Decide what to do with the incoming spawn request.
    ///
    /// Return `SpawnDecision::Reply` for an immediate answer from the
    /// poll-thread context, or `SpawnDecision::Defer` to take ownership of
    /// the reply and dispatch it later via
    /// `NodeReplyHandle::reply_spawn_request`. See ADR 0023.
    fn handle(&self, request: SpawnRequest) -> SpawnDecision;
}

/// The handler's decision for a `SPAWN_REQUEST`.
pub enum SpawnDecision {
    /// Reply now, from the poll-thread context.
    Reply(SpawnResponse),
    /// Take ownership of the reply. rizer-node holds the slot open until
    /// `NodeReplyHandle::reply_spawn_request` is called.
    Defer(SpawnRequestHandle),
}

/// The reply to a `SPAWN_REQUEST`.
pub enum SpawnResponse {
    /// Accepted: here is the local pid we spawned.
    Accepted {
        /// The freshly-spawned local pid.
        pid: Pid,
    },
    /// Refused: reply SPAWN_REPLY with this error reason atom.
    Refused {
        /// The refuse reason atom. OTP-canonical values: `system_limit`,
        /// `badopt`, `argument_list_decode_failure`. See scope doc.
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

/// Opaque handle for a deferred SPAWN_REQUEST reply.
///
/// Obtained via `SpawnDecision::Defer`. `Send + Sync` so worker threads can
/// hold and reply through it. If dropped without replying, the slot leaks
/// until the underlying dist connection drops.
pub struct SpawnRequestHandle {
    pub(crate) _private: (),
}

/// Clonable, `Send + Sync` side-handle for enqueuing deferred replies from
/// worker threads without holding `&mut Node`. Obtain via `Node::reply_handle`.
///
/// The inner reply queue is wired up in chunk 2 alongside `Node::start`.
#[derive(Clone)]
pub struct NodeReplyHandle {
    pub(crate) _private: (),
}

impl NodeReplyHandle {
    /// Enqueue a deferred SPAWN_REPLY.
    pub fn reply_spawn_request(
        &self,
        _handle: SpawnRequestHandle,
        _response: SpawnResponse,
    ) -> Result<(), ReplyError> {
        Err(ReplyError::PeerDisconnected)
    }
}

/// Error returned by `NodeReplyHandle::reply_spawn_request`.
#[derive(Debug)]
pub enum ReplyError {
    /// The peer disconnected before the reply could be dispatched.
    PeerDisconnected,
}

impl std::fmt::Display for ReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReplyError::PeerDisconnected => {
                f.write_str("peer disconnected before reply could be sent")
            }
        }
    }
}

impl std::error::Error for ReplyError {}
