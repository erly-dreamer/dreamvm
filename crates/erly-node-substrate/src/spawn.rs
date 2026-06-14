//! Inbound spawn-request value types (ADR 0034 follow-on).
//!
//! Lifted here from `erly-node-blocking` so the seam can model the inbound
//! `SPAWN_REQUEST` sub-protocol substrate-neutrally: a host receives a
//! [`SubstrateEvent::SpawnRequest`](crate::SubstrateEvent::SpawnRequest)
//! carrying a [`SpawnRequest`] and replies via
//! [`NodeSubstrate::reply_spawn_request`](crate::NodeSubstrate::reply_spawn_request)
//! with a [`SpawnResponse`]. The install / deferred-reply machinery
//! (`SpawnRequestHandle` and friends) stays node-internal -- the substrate owns
//! the deferred slot, and the host replies by request ref.
//!
//! `erly-node-blocking` re-exports these so existing consumer import paths keep
//! working.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// The module, function, and arity of a spawn request.
#[derive(Debug, Clone)]
pub struct SpawnMfa {
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Arity.
    pub arity: u32,
}

/// Spawn options extracted from a `SPAWN_REQUEST` message's opts list.
#[derive(Debug, Clone, Default)]
pub struct SpawnOpts {
    /// Whether to link the spawned process to the requester.
    pub link: bool,
    /// Whether to monitor the spawned process from the requester.
    pub monitor: bool,
    /// Any option terms not recognised by the substrate.
    pub other: Vec<Term>,
}

/// A fully-decoded inbound `SPAWN_REQUEST` or `SPAWN_REQUEST_TT` message.
#[derive(Debug, Clone)]
pub struct SpawnRequest {
    /// The requesting process.
    pub from: Pid,
    /// The request reference (used as the SPAWN_REPLY correlation key, and as
    /// the key a host passes to
    /// [`reply_spawn_request`](crate::NodeSubstrate::reply_spawn_request)).
    pub ref_: erly_symbols::Ref,
    /// The group leader pid from the dedicated `SPAWN_REQUEST` control-tuple
    /// field. OTP does not carry group leader in the opts list.
    pub group_leader: Pid,
    /// The requested MFA.
    pub mfa: SpawnMfa,
    /// The spawn argument list as a single payload term, matching OTP's wire
    /// shape (`dist.c:1842-1876`). The spawned process destructures this term
    /// itself; the substrate does not parse individual arguments. Typically a
    /// `Term::List` or `Term::Nil` for zero-argument calls.
    pub args: Term,
    /// The spawn options.
    pub opts: SpawnOpts,
    /// The trace token term, if this was a `SPAWN_REQUEST_TT` (op 30).
    pub trace_token: Option<Term>,
}

/// The reply to a `SPAWN_REQUEST`.
#[derive(Debug, Clone)]
pub enum SpawnResponse {
    /// Accepted: here is the local pid we spawned.
    Accepted {
        /// The freshly-spawned local pid.
        pid: Pid,
    },
    /// Refused: reply SPAWN_REPLY with this error reason atom.
    Refused {
        /// The refuse reason atom. OTP-canonical values: `system_limit`,
        /// `badopt`, `argument_list_decode_failure`.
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
