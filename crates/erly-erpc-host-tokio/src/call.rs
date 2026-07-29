//! The decoded inbound `erpc:call` request handed to a host handler.

use std::sync::Arc;

use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};

/// A decoded inbound `erpc:call` or `erpc:cast` request.
///
/// Produced by the host from a `SpawnRequest` whose MFA is
/// `erpc:execute_call/4` (a call) or `erpc:execute_cast/3` (a cast). The call
/// argument list `[Ref, Module, Function, Args]` -- or the cast list
/// `[Module, Function, Args]` -- is unpacked into typed fields; your handler
/// receives the ready-made value and returns an
/// [`ErpcOutcome`](crate::ErpcOutcome) (or a bare [`Term`], which is taken as a
/// `return` value). For a call the outcome becomes the caller's `erpc:call`
/// result; for a cast the outcome is discarded (fire-and-forget,
/// `erpc.erl::cast/4` lines 1243-1251).
///
/// This type is shared with `erly-erpc-host-blocking`; only the host machinery
/// that produces and consumes it differs between runtimes.
#[derive(Debug, Clone)]
pub struct ErpcCall {
    /// The erpc correlation reference, echoed in the exit-reason tuple so the
    /// caller can match the reply to its request. `Some(ref)` for a call;
    /// `None` for a cast, which carries no correlation reference and expects no
    /// reply (`erpc.erl::execute_cast/3` lines 1284-1298). A handler that must
    /// reject casts can branch on `ref_.is_none()`.
    pub ref_: Option<Ref>,
    /// The module the caller asked to invoke.
    pub module: Atom,
    /// The function the caller asked to invoke.
    pub function: Atom,
    /// The argument list the caller supplied, as an immutable shared term.
    ///
    /// Use `args.as_ref()` to borrow the [`Term`]. Shared ownership lets the
    /// host retain the original arguments for an OTP-compatible error stack
    /// while the async handler runs, without deep-cloning the term tree on
    /// every successful call.
    pub args: Arc<Term>,
    /// The pid of the requesting (remote) process.
    pub from: Pid,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn cloning_a_call_shares_the_argument_tree() {
        let call = ErpcCall {
            ref_: None,
            module: Atom::known("module"),
            function: Atom::known("function"),
            args: Arc::new(Term::Binary(vec![1, 2, 3])),
            from: Pid::new(Atom::known("peer@host"), 1, 0, 0),
        };

        let cloned = call.clone();

        assert!(Arc::ptr_eq(&call.args, &cloned.args));
    }
}
