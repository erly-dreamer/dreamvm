//! The `sys`-protocol system message a host handles, plus the pure
//! sans-io decoder shared by `erly-node-blocking` and `erly-node-tokio`.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// A decoded inbound `sys` system message.
///
/// Lifted here (ADR 0034) so a single canonical definition serves the
/// [`SubstrateEvent::SysCall`](crate::SubstrateEvent::SysCall) contract and
/// every implementor; `erly-node-blocking` `pub use`s it so existing consumer
/// import paths (`erly_node_blocking::SystemMessage`) keep working unchanged.
/// The node-side `SystemMessageHandler` / `SystemMessageKind` (Node config /
/// event-classifier types) stay in `erly-node-blocking`.
///
/// Wire shape per `sys.erl:748-758`:
/// `{system, {FromPid, Tag}, Request}`.
///
/// `Clone` because [`SubstrateEvent`](crate::SubstrateEvent), which carries it
/// in its `SysCall` variant, is `Clone`; every payload (`Term`, `Atom`) is
/// already `Clone`.
#[derive(Debug, Clone)]
pub enum SystemMessage {
    /// `sys:get_state/1,2`.
    GetState,
    /// `sys:get_status/1,2`.
    GetStatus,
    /// `sys:resume/1,2`.
    Resume,
    /// `sys:suspend/1,2`.
    Suspend,
    /// `sys:terminate/2,3`.
    Terminate {
        /// The requested exit reason.
        reason: Term,
    },
    /// `sys:replace_state/2,3`.
    ReplaceState(Term),
    /// `sys:change_code/4,5`.
    ChangeCode {
        /// The module being upgraded.
        module: Atom,
        /// The old-version term.
        vsn: Term,
        /// Extra argument.
        extra: Term,
    },
    /// Any `Request` shape that the decoder did not recognise.
    Other(Term),
}

// ---------------------------------------------------------------------------
// Shared sans-io decoder (used by both erly-node-blocking and erly-node-tokio)
// ---------------------------------------------------------------------------

/// The decoded header fields from a `{system, {FromPid, Tag}, Request}` wire
/// message. The `request` is kept as a raw `Term` so `classify_system_message`
/// can pattern-match on it separately, which lets callers run only one of the
/// two decode passes if needed.
pub struct SystemMessageEnvelope {
    /// The pid the sys reply is addressed to.
    pub from_pid: Pid,
    /// The reply tag (same shape as a gen_call tag).
    pub tag: crate::value_types::GenCallTag,
    /// The raw `Request` term.
    pub request: Term,
}

/// Try to decode `message` as a `{system, {FromPid, Tag}, Request}` envelope.
///
/// Returns `None` if the shape does not match. The caller is responsible for
/// deciding whether to deliver a `SysCall` (subscribed mailbox) or route to the
/// node-level `SystemMessageHandler` (unsubscribed).
///
/// Wire shape per `sys.erl:748-758`.
pub fn try_decode_system_message(message: &Term) -> Option<SystemMessageEnvelope> {
    let els = match message {
        Term::Tuple(e) if e.len() == 3 => e,
        _ => return None,
    };
    if !matches!(&els[0], Term::Atom(a) if a.as_str() == "system") {
        return None;
    }
    let from_tag = match &els[1] {
        Term::Tuple(e) if e.len() == 2 => e,
        _ => return None,
    };
    let from_pid = match &from_tag[0] {
        Term::Pid(p) => p.clone(),
        _ => return None,
    };
    // Tag has the same shape as a gen_call tag: bare Mref or [alias | Mref].
    let tag = crate::value_types::decode_gen_call_tag(&from_tag[1])?;
    let request = els[2].clone();
    Some(SystemMessageEnvelope {
        from_pid,
        tag,
        request,
    })
}

/// Map a `Request` term from a `{system, ...}` envelope to a [`SystemMessage`].
///
/// Called after [`try_decode_system_message`] with the envelope's `request`
/// field. Unknown shapes are preserved as [`SystemMessage::Other`] so nothing
/// is silently discarded.
///
/// Atom and tuple shapes per `sys.erl` (`send_system_msg/2` and the public API
/// functions in `lib/stdlib/src/sys.erl`).
pub fn classify_system_message(request: Term) -> SystemMessage {
    // Bare-atom shapes: get_state / get_status / resume / suspend.
    if let Term::Atom(a) = &request {
        return match a.as_str() {
            "get_state" => SystemMessage::GetState,
            "get_status" => SystemMessage::GetStatus,
            "resume" => SystemMessage::Resume,
            "suspend" => SystemMessage::Suspend,
            _ => SystemMessage::Other(request),
        };
    }
    // Tuple shapes: terminate, replace_state, change_code carry payload.
    let els = match &request {
        Term::Tuple(e) => e.clone(),
        _ => return SystemMessage::Other(request),
    };
    if els.is_empty() {
        return SystemMessage::Other(request);
    }
    let tag = match &els[0] {
        Term::Atom(a) => a.as_str().to_string(),
        _ => return SystemMessage::Other(request),
    };
    match tag.as_str() {
        "terminate" => {
            let reason = els.get(1).cloned().unwrap_or(Term::Nil);
            SystemMessage::Terminate { reason }
        }
        "replace_state" => {
            let state = els.get(1).cloned().unwrap_or(Term::Nil);
            SystemMessage::ReplaceState(state)
        }
        "change_code" if els.len() >= 4 => {
            let module = match els.get(1) {
                Some(Term::Atom(a)) => a.clone(),
                _ => return SystemMessage::Other(request),
            };
            let vsn = els.get(2).cloned().unwrap_or(Term::Nil);
            let extra = els.get(3).cloned().unwrap_or(Term::Nil);
            SystemMessage::ChangeCode { module, vsn, extra }
        }
        _ => SystemMessage::Other(request),
    }
}
