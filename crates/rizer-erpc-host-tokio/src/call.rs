//! [`ErpcCall`]: decoded inbound `erpc:call` request (tokio variant).

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid, Ref};

/// A decoded inbound `erpc:call` request.
///
/// See `rizer-erpc-host-blocking::ErpcCall` for protocol details.
/// This type is identical in both runtimes; only the host machinery differs.
#[derive(Debug, Clone)]
pub struct ErpcCall {
    /// erpc correlation reference.
    pub ref_: Ref,
    /// Module to call.
    pub module: Atom,
    /// Function to call.
    pub function: Atom,
    /// Argument list term.
    pub args: Term,
    /// The requesting process's pid.
    pub from: Pid,
}
