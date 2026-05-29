use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// Consumer-supplied handler for `sys`-protocol system messages.
pub trait SystemMessageHandler: Send + Sync {
    /// Return `Some(reply)` to reply to the calling process. `None` drops the
    /// message and the peer's `sys:` call times out.
    ///
    /// `reply` is the FULL, verbatim reply term for the command. `Node`'s
    /// dispatch path forwards it unchanged via `gen:reply`; it does NOT add a
    /// `{ok, _}` wrapper. OTP's `sys:handle_system_msg` forwards `do_cmd`'s
    /// per-command reply with no extra wrapping (`lib/stdlib/src/sys.erl`
    /// `do_cmd`, ~830-953), and each command has its own reply shape:
    ///
    /// - `suspend` / `resume` / `{terminate, _}` -> the bare atom `ok`
    /// - `get_state` / `{replace_state, _}` -> `{ok, State}`
    /// - `get_status` -> the raw status term (no `{ok, _}` wrapper)
    ///
    /// Return the term the command expects. For example, answering
    /// [`SystemMessage::GetState`] yields `{ok, State}`; answering
    /// [`SystemMessage::Suspend`] yields the bare atom `ok`. (The `{ok, Res}`
    /// match in `sys:send_system_msg`, sys.erl:748-754, is the wrap `gen:call`
    /// adds around every reply at gen.erl:245-247 -- not a wrapper the
    /// responder is expected to send.)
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
    /// Any `Request` shape that erly-node-blocking did not recognise.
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
