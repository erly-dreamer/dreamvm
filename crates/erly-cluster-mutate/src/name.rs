//! `name` submodule -- OTP process name registration mutations.
//!
//! Wraps:
//! - `erlang:register/2` -- register a name for a process.
//! - `erlang:unregister/1` -- unregister a name.
//!
//! Reference: `erts/preloaded/src/erlang.erl::register/2`, `unregister/1`.
//!
//! Wire shapes:
//! - `register/2`: returns `true` on success; raises `badarg` on failure
//!   (name already registered, pid not alive, name is system-reserved).
//!   The `badarg` arrives over rpc:call as `{badrpc, {'EXIT', {badarg, ...}}}`.
//! - `unregister/1`: returns `true` on success; raises `badarg` if name is
//!   not registered.

use erly_dist::rpc::{PendingId, Rpc};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::error::{MutateError, ReplyParseError};
use crate::parsers::{describe_term, extract_exit_badarg, take_badrpc_reason};
use crate::{DistMessage, ReplyParser};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn list1(a: Term) -> Term {
    Term::List {
        elements: vec![a],
        tail: Box::new(Term::Nil),
    }
}

fn list2(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// True-reply parser
// ---------------------------------------------------------------------------

fn parse_true_reply(mut t: Term, call: &'static str) -> Result<(), ReplyParseError> {
    if let Some(reason) = take_badrpc_reason(&mut t) {
        // Inspect the badrpc reason to classify known failure shapes.
        // OTP's rex wraps badarg exceptions as {badrpc, {'EXIT', {badarg, _}}}.
        // We surface these as structured errors where possible.
        let classified = classify_badrpc_reason(reason, call);
        return Err(classified);
    }
    match &t {
        Term::Atom(a) if a.as_str() == "true" => Ok(()),
        other => Err(ReplyParseError::UnexpectedShape {
            context: call,
            got: describe_term(other),
        }),
    }
}

/// Inspect a `{badrpc, Reason}` payload and return a typed error.
///
/// OTP's `rex` wraps exceptions as `{'EXIT', {Reason, Stacktrace}}`.
/// For `register/2` and `unregister/1`, a `badarg` exception means the
/// name is already registered, the pid is not alive, or the name is
/// system-reserved. We surface `BadArg` for the diagnostic; the caller
/// can distinguish further if needed.
fn classify_badrpc_reason(reason: Term, call: &'static str) -> ReplyParseError {
    // {'EXIT', {badarg, Stack}} pattern.
    // OTP's rex wraps badarg as {badrpc, {'EXIT', {badarg, Stacktrace}}}.
    if let Some(badarg_detail) = extract_exit_badarg(&reason) {
        return ReplyParseError::BadArg {
            call,
            reason: badarg_detail,
        };
    }
    // Fall through: preserve the raw badrpc payload.
    ReplyParseError::BadRpc {
        call,
        reason: Box::new(reason),
    }
}

// ---------------------------------------------------------------------------
// Public verbs
// ---------------------------------------------------------------------------

/// Build a request for `erlang:register/2`.
///
/// Registers `name` for `pid`. Returns `()` on success.
/// Returns `BadArg` if the name is already registered, the pid is not alive,
/// or the name is system-reserved.
///
/// Reference: `erts/preloaded/src/erlang.erl::register/2`.
pub fn register(
    rpc: &mut Rpc,
    name: Atom,
    pid: Pid,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let (id, msg) = rpc.call(
        Atom::known("erlang"),
        Atom::known("register"),
        list2(Term::Atom(name), Term::Pid(pid)),
    );
    let parser = ReplyParser::new(|t| parse_true_reply(t, "erlang:register/2"));
    Ok((id, msg, parser))
}

/// Build a request for `erlang:unregister/1`.
///
/// Unregisters `name`. Returns `()` on success.
/// Returns `BadArg` if the name is not registered.
///
/// Reference: `erts/preloaded/src/erlang.erl::unregister/1`.
pub fn unregister(
    rpc: &mut Rpc,
    name: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let (id, msg) = rpc.call(
        Atom::known("erlang"),
        Atom::known("unregister"),
        list1(Term::Atom(name)),
    );
    let parser = ReplyParser::new(|t| parse_true_reply(t, "erlang:unregister/1"));
    Ok((id, msg, parser))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_dist::rpc::LocalCaller;
    use erly_symbols::NodeName;

    fn test_rpc() -> Rpc {
        let caller = LocalCaller::try_from_raw(NodeName::parse("test@host").expect("valid"), 7)
            .expect("nonzero");
        Rpc::new(caller, false)
    }

    fn atom_t(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn make_pid() -> Pid {
        Pid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), 0, 0, 1)
    }

    fn badrpc_term(reason: Term) -> Term {
        Term::Tuple(vec![atom_t("badrpc"), reason])
    }

    fn exit_badarg_reason() -> Term {
        Term::Tuple(vec![
            atom_t("EXIT"),
            Term::Tuple(vec![atom_t("badarg"), Term::Nil]),
        ])
    }

    // --- register/2 ---

    #[test]
    fn register_true_reply() {
        let mut rpc = test_rpc();
        let name = Atom::from_utf8(b"my_server").unwrap();
        let pid = make_pid();
        let (_id, _msg, parser) = register(&mut rpc, name, pid).unwrap();
        assert!(parser.parse(atom_t("true")).is_ok());
    }

    #[test]
    fn register_badrpc_badarg_classified() {
        let mut rpc = test_rpc();
        let name = Atom::from_utf8(b"my_server").unwrap();
        let pid = make_pid();
        let (_id, _msg, parser) = register(&mut rpc, name, pid).unwrap();
        let err = parser.parse(badrpc_term(exit_badarg_reason())).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadArg {
                    call: "erlang:register/2",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn register_badrpc_bare_badarg_classified() {
        let mut rpc = test_rpc();
        let name = Atom::from_utf8(b"my_server").unwrap();
        let pid = make_pid();
        let (_id, _msg, parser) = register(&mut rpc, name, pid).unwrap();
        let reason = Term::Tuple(vec![atom_t("EXIT"), atom_t("badarg")]);
        let err = parser.parse(badrpc_term(reason)).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadArg {
                    call: "erlang:register/2",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn register_badrpc_other_preserved() {
        let mut rpc = test_rpc();
        let name = Atom::from_utf8(b"my_server").unwrap();
        let pid = make_pid();
        let (_id, _msg, parser) = register(&mut rpc, name, pid).unwrap();
        let err = parser.parse(badrpc_term(atom_t("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "erlang:register/2",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn register_unexpected_shape() {
        let mut rpc = test_rpc();
        let name = Atom::from_utf8(b"my_server").unwrap();
        let pid = make_pid();
        let (_id, _msg, parser) = register(&mut rpc, name, pid).unwrap();
        let err = parser.parse(Term::Integer(42)).unwrap_err();
        assert!(
            matches!(err, ReplyParseError::UnexpectedShape { .. }),
            "got: {err:?}"
        );
    }

    // --- unregister/1 ---

    #[test]
    fn unregister_true_reply() {
        let mut rpc = test_rpc();
        let name = Atom::from_utf8(b"my_server").unwrap();
        let (_id, _msg, parser) = unregister(&mut rpc, name).unwrap();
        assert!(parser.parse(atom_t("true")).is_ok());
    }

    #[test]
    fn unregister_badrpc_badarg_classified() {
        let mut rpc = test_rpc();
        let name = Atom::from_utf8(b"my_server").unwrap();
        let (_id, _msg, parser) = unregister(&mut rpc, name).unwrap();
        let err = parser.parse(badrpc_term(exit_badarg_reason())).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadArg {
                    call: "erlang:unregister/1",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn unregister_badrpc_nodedown_preserved() {
        let mut rpc = test_rpc();
        let name = Atom::from_utf8(b"my_server").unwrap();
        let (_id, _msg, parser) = unregister(&mut rpc, name).unwrap();
        let err = parser.parse(badrpc_term(atom_t("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "erlang:unregister/1",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }
}
