use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};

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
/// Inbound `SPAWN_REQUEST` routing is deferred at v0.1, so the async node
/// does not call this handler yet. This trait is present for API symmetry
/// with `erly-node-blocking` so host-tier consumers can use the same handler
/// type once deferred spawn replies land.
pub trait SpawnHandler: Send + Sync {
    /// Decide what to do with the incoming spawn request.
    fn handle(&self, request: SpawnRequest) -> SpawnDecision;
}

/// The handler's decision for a `SPAWN_REQUEST`.
pub enum SpawnDecision {
    /// Reply now.
    Reply(SpawnResponse),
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
