use erly_etf::Term;
use erly_symbols::Pid;

/// The decoded inbound `sys` system message.
///
/// Lifted into `erly-node-substrate` (ADR 0034) as the canonical home so the
/// trait's `SubstrateEvent::SysCall` contract and every implementor share one
/// definition; re-exported here so existing consumer import paths
/// (`erly_node_blocking::SystemMessage`) keep working unchanged. The
/// node-side [`SystemMessageHandler`] and [`SystemMessageKind`] stay here --
/// they are Node config / event-classifier types, not part of the substrate
/// contract.
pub use erly_node_substrate::SystemMessage;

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
    /// Corresponds to [`SystemMessage::Debug`].
    Debug,
    /// Corresponds to [`SystemMessage::Other`].
    Other,
}
