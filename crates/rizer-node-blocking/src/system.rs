use rizer_etf::Term;
use rizer_symbols::{Atom, Pid};

/// Consumer-supplied handler for `sys`-protocol system messages.
pub trait SystemMessageHandler: Send + Sync {
    /// Return `Some(reply)` to reply to the calling process. `None` drops the
    /// message and the peer's `sys:` call times out.
    ///
    /// The returned term is the BARE reply value (e.g. the state atom for
    /// `GetState`). `Node`'s dispatch path wraps it in `{ok, _}` before
    /// sending, per the sys protocol's universal unwrap convention at
    /// `lib/stdlib/src/sys.erl:748-754`. Returning `{ok, _}` explicitly would
    /// cause the peer to receive a doubly-wrapped reply.
    fn handle(&self, from_pid: Pid, message: SystemMessage) -> Option<Term>;
}

/// A decoded inbound `sys` system message.
///
/// Wire shape per `sys.erl:748-758`:
/// `{system, {FromPid, Tag}, Request}`.
#[derive(Debug)]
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
    /// Any `Request` shape that rizer-node-blocking did not recognise.
    Other(Term),
}

/// Classifier for [`SystemMessage`] variants without the payload term.
/// Used in `HandlerContext::SystemMessage` so the event stays cheap to emit.
#[derive(Clone)]
pub enum SystemMessageKind {
    /// Corresponds to [`SystemMessage::GetState`].
    GetState,
    /// Corresponds to [`SystemMessage::GetStatus`].
    GetStatus,
    /// Corresponds to [`SystemMessage::Resume`].
    Resume,
    /// Corresponds to [`SystemMessage::Suspend`].
    Suspend,
    /// Corresponds to [`SystemMessage::Terminate`].
    Terminate,
    /// Corresponds to [`SystemMessage::ReplaceState`].
    ReplaceState,
    /// Corresponds to [`SystemMessage::ChangeCode`].
    ChangeCode,
    /// Corresponds to [`SystemMessage::Other`].
    Other,
}
