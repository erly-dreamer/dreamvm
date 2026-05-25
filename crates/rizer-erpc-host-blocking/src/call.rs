//! [`ErpcCall`]: decoded inbound `erpc:call` request.

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid, Ref};

/// A decoded inbound `erpc:call` request.
///
/// The erpc protocol spawns `erpc:execute_call(Ref, M, F, A)` on the target
/// node. The spawned process exits with `{Ref, return, Result}` on success,
/// which arrives at the caller as a `'DOWN'` monitor message carrying the exit
/// reason. `ErpcHost` builds this exit term; the consumer supplies the return
/// value via the handler function.
///
/// # Wire protocol
///
/// OTP callers issue a `SPAWN_REQUEST` with MFA `erpc:execute_call/4` and
/// args `[Res, M, F, ArgList]` where:
///
/// - `Res` -- erpc correlation reference (distinct from the spawn request's
///   own `Ref`; the spawn `Ref` is the monitor ref the caller's `'DOWN'`
///   carries, but the `Res` ref is embedded in the exit-reason tuple).
/// - `M` -- module atom.
/// - `F` -- function atom.
/// - `ArgList` -- argument list term; the spawned process calls `apply(M, F, ArgList)`.
///
/// Reference: `erpc.erl:305-306` (spawn_request call site);
/// `erpc.erl:1260-1278` (execute_call/4 body).
#[derive(Debug, Clone)]
pub struct ErpcCall {
    /// erpc correlation reference embedded in the exit-reason tuple.
    ///
    /// The `ErpcHost` uses this to build `{Ref, return, ReturnValue}` as the
    /// exit reason. Do not confuse this with the spawn request's own `Ref`.
    pub ref_: Ref,
    /// Module to call.
    pub module: Atom,
    /// Function to call.
    pub function: Atom,
    /// Argument list term. Typically `Term::Nil` (zero args) or
    /// `Term::List { .. }`. The consumer destructures this as needed.
    pub args: Term,
    /// The requesting process's pid.
    pub from: Pid,
}
