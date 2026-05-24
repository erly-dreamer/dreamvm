use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rizer_etf::Term;
use rizer_symbols::{Atom, NodeName, Pid, Ref};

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
///
/// Construct via [`SpawnRequestHandle::new`] inside a [`SpawnHandler::handle`]
/// implementation when returning [`SpawnDecision::Defer`].
pub struct SpawnRequestHandle {
    /// The peer node to dispatch the SPAWN_REPLY to.
    pub(crate) peer: NodeName,
    /// The correlation reference from the original SPAWN_REQUEST.
    pub(crate) request_id: Ref,
    /// The pid on the requesting side to deliver the reply to.
    pub(crate) to: Pid,
    /// Whether the original SPAWN_REQUEST requested a link between the
    /// spawned process and the requester (erl_process.c:13099-13103).
    pub(crate) link: bool,
    /// Whether the original SPAWN_REQUEST requested a monitor from the
    /// requester on the spawned process (erl_process.c:13099-13103).
    pub(crate) monitor: bool,
}

impl SpawnRequestHandle {
    /// Build a deferred-reply handle from the fields of the inbound
    /// `SPAWN_REQUEST`.
    ///
    /// Called inside [`SpawnHandler::handle`] when the handler decides to
    /// return [`SpawnDecision::Defer`].  The `peer`, `request_id`, and `to`
    /// values come from the [`SpawnRequest`] passed to the handler; `link` and
    /// `monitor` come from [`SpawnRequest::opts`].
    pub fn new(peer: NodeName, request_id: Ref, to: Pid, link: bool, monitor: bool) -> Self {
        SpawnRequestHandle {
            peer,
            request_id,
            to,
            link,
            monitor,
        }
    }
}

/// A pending deferred reply queued by `NodeReplyHandle::reply_spawn_request`.
pub(crate) enum DeferredReply {
    Spawn {
        handle: SpawnRequestHandle,
        response: SpawnResponse,
    },
}

/// Clonable, `Send + Sync` side-handle for enqueuing deferred replies from
/// worker threads without holding `&mut Node`. Obtain via `Node::reply_handle`.
#[derive(Clone)]
pub struct NodeReplyHandle {
    pub(crate) queue: Arc<Mutex<VecDeque<DeferredReply>>>,
}

impl NodeReplyHandle {
    pub(crate) fn new() -> Self {
        Self {
            queue: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Enqueue a deferred SPAWN_REPLY. The next `Node::poll` call drains the
    /// queue and dispatches each reply through the appropriate peer's
    /// connection; if the peer disconnected between defer and reply, the
    /// resulting `PeerDisconnected` event is the signal (no error is returned
    /// here since the queue insert itself cannot fail).
    pub fn reply_spawn_request(&self, handle: SpawnRequestHandle, response: SpawnResponse) {
        let mut q = self.queue.lock().expect("reply queue lock poisoned");
        q.push_back(DeferredReply::Spawn { handle, response });
    }
}
