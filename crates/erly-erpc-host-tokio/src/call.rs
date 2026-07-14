//! The decoded inbound `erpc:call` request handed to a host handler.

use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};

/// A decoded inbound `erpc:call` request.
///
/// Produced by the host from a `SpawnRequest` whose MFA is
/// `erpc:execute_call/4`. The argument list `[Ref, Module, Function, Args]`
/// is unpacked into typed fields; your handler receives the ready-made value
/// and returns a [`Term`] that becomes the caller's `erpc:call` result.
///
/// This type is shared with `erly-erpc-host-blocking`; only the host machinery
/// that produces and consumes it differs between runtimes.
#[derive(Debug, Clone)]
pub struct ErpcCall {
    /// The erpc correlation reference. Echoed in the exit-reason tuple so the
    /// caller can match the reply to its request.
    pub ref_: Ref,
    /// The module the caller asked to invoke.
    pub module: Atom,
    /// The function the caller asked to invoke.
    pub function: Atom,
    /// The argument list the caller supplied, as an opaque term.
    pub args: Term,
    /// The pid of the requesting (remote) process.
    pub from: Pid,
}
