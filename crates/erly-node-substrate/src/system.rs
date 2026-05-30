//! The `sys`-protocol system message a host handles.

use erly_etf::Term;
use erly_symbols::Atom;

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
