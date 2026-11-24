//! `process` submodule -- OTP process lifecycle mutations.
//!
//! Wraps:
//! - `erlang:exit/2` -- send an exit signal to a process.
//! - `erlang:exit/3` -- send an exit signal with options (OTP 28+).
//! - `erlang:suspend_process/1` -- suspend a process.
//! - `erlang:suspend_process/2` -- suspend with options.
//! - `erlang:resume_process/1` -- resume a suspended process.
//!
//! Reference:
//! - `erts/preloaded/src/erlang.erl:exit/2`, `exit/3` (since OTP 28.0 per
//!   the `-doc #{since => <<"OTP 28.0">>}` annotation at `erlang.erl:2647`),
//!   `suspend_process/1,2` (lines 6367-6390), `resume_process/1`.
//!
//! Wire shapes:
//! - `exit/2`, `exit/3`: always returns `true` on success; `{badrpc, ...}`
//!   if the remote rex/spawn fails. No typed error from OTP on this verb.
//! - `suspend_process/1`: returns `true` on success; raises `badarg` if
//!   the pid is invalid.
//! - `suspend_process/2`: returns `boolean()` (`erlang.erl:6361`,
//!   `-spec suspend_process(Suspendee, OptList) -> boolean()`). `false`
//!   surfaces when `unless_suspending` is set and the caller already
//!   suspends the target (or a request is in transit when combined with
//!   `asynchronous`). Raises `badarg` for invalid pid / arguments. Note:
//!   when the option list carries `{asynchronous, ReplyTag}`, the
//!   `{ReplyTag, State}` reply is delivered to the calling process'
//!   mailbox (rex when called via RPC), not to this crate's caller; we
//!   still encode the option form for callers driving the BIF directly.
//! - `resume_process/1`: returns `true`.

use erly_dist::rpc::{PendingId, Rpc};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::error::{MutateError, ReplyParseError};
use crate::parsers::{describe_term, extract_exit_badarg, take_badrpc_reason};
use crate::{DistMessage, ReplyParser};

// ---------------------------------------------------------------------------
// ExitOpts (erlang:exit/3, OTP 28+)
// ---------------------------------------------------------------------------

/// Options for `erlang:exit/3`.
///
/// Currently the only documented option is `priority`. See `erlang.erl:2653`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExitOpts {
    /// Send the exit signal as a priority exit signal.
    ///
    /// OTP encodes this as the bare `priority` atom. It only changes delivery
    /// when the destination is an active priority alias and the receiver traps
    /// exits with priority-message reception enabled.
    pub priority: bool,
}

impl ExitOpts {
    fn to_term(&self) -> Term {
        if self.priority {
            Term::List {
                elements: vec![Term::Atom(Atom::known("priority"))],
                tail: Box::new(Term::Nil),
            }
        } else {
            Term::Nil
        }
    }
}

// ---------------------------------------------------------------------------
// SuspendOpts (erlang:suspend_process/2)
// ---------------------------------------------------------------------------

/// Asynchrony selector for `SuspendOpts`.
///
/// OTP's spec is `Opt :: unless_suspending | asynchronous |
/// {asynchronous, term()}`. The two `asynchronous` forms are mutually
/// exclusive on the wire (a single option-list element), so they share
/// one slot here.
///
/// With `{asynchronous, ReplyTag}` the BIF still returns `boolean()`
/// synchronously; the eventual `{ReplyTag, State}` reply (`State ::
/// exited | suspended | not_suspended`) is delivered to the *calling*
/// process's mailbox -- which, when called via `rpc:call/4`, is rex
/// (`rpc.erl::execute_call/3`), not this crate's caller. The async-tag
/// reply is therefore only useful when driving `suspend_process/2`
/// directly (not via this crate's RPC path); we model the wire shape
/// because OTP accepts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asynchronous {
    /// Plain `asynchronous` atom.
    Bare,
    /// `{asynchronous, ReplyTag}` tuple. `ReplyTag` is any OTP term.
    WithReplyTag(Term),
}

/// Options for `erlang:suspend_process/2`.
///
/// Reference: `erlang.erl:6367-6390` (option list), `erlang.erl:6361`
/// (spec: `boolean()` return).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SuspendOpts {
    /// Asynchronous-suspend selector. `None` is the synchronous form
    /// (caller blocks until `Suspendee` has suspended).
    pub asynchronous: Option<Asynchronous>,
    /// If `true`, succeed only if the calling process is not already
    /// suspending the target (or, combined with `asynchronous`, only if
    /// no suspend request is already in transit). On collision the BIF
    /// returns `false` instead of incrementing the suspend count.
    pub unless_suspending: bool,
}

impl SuspendOpts {
    fn to_term(&self) -> Term {
        let mut elements = Vec::new();
        match &self.asynchronous {
            None => {}
            Some(Asynchronous::Bare) => {
                elements.push(Term::Atom(Atom::known("asynchronous")));
            }
            Some(Asynchronous::WithReplyTag(tag)) => {
                elements.push(Term::Tuple(vec![
                    Term::Atom(Atom::known("asynchronous")),
                    tag.clone(),
                ]));
            }
        }
        if self.unless_suspending {
            elements.push(Term::Atom(Atom::known("unless_suspending")));
        }
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }
}

/// Outcome of `erlang:suspend_process/2`.
///
/// Per `erlang.erl:6361` the BIF returns `boolean()`. `true` means
/// the suspend count was incremented; `false` means the request was
/// not applied because `unless_suspending` was set and the caller was
/// already suspending the target (or, when combined with
/// `asynchronous`, a suspend request was already in transit). See
/// `erlang.erl:6334-6336`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendResult {
    /// `true` -- the suspend count on `Suspendee` was incremented.
    Suspended,
    /// `false` -- no change to the suspend count (only reachable when
    /// `unless_suspending` is in the option list).
    AlreadySuspending,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn erlang_atom() -> Atom {
    Atom::known("erlang")
}

fn list2(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

fn list3(a: Term, b: Term, c: Term) -> Term {
    Term::List {
        elements: vec![a, b, c],
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// True-reply parser shared by exit and resume
// ---------------------------------------------------------------------------

fn parse_true_reply(mut t: Term, call: &'static str) -> Result<(), ReplyParseError> {
    if let Some(reason) = take_badrpc_reason(&mut t) {
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &t {
        Term::Atom(a) if a.as_str() == "true" => Ok(()),
        other => Err(ReplyParseError::UnexpectedShape {
            context: call,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// suspend_process reply parsers
// ---------------------------------------------------------------------------

/// Parser for `suspend_process/1`, whose spec is `true` (`erlang.erl:6386`).
///
/// `false` is impossible here -- `/1` does not accept `unless_suspending`.
/// `badarg` arrives wrapped by rex as `{badrpc, {'EXIT', {badarg, ...}}}`;
/// the raw atom at the top level is not produced by OTP via rpc:call but
/// we accept it defensively and surface as `NoSuchProcess`.
fn parse_suspend1_reply(mut t: Term, call: &'static str) -> Result<(), ReplyParseError> {
    if let Some(reason) = take_badrpc_reason(&mut t) {
        if extract_exit_badarg(&reason).is_some() {
            return Err(ReplyParseError::NoSuchProcess { call });
        }
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &t {
        Term::Atom(a) if a.as_str() == "true" => Ok(()),
        Term::Atom(a) if a.as_str() == "badarg" => Err(ReplyParseError::NoSuchProcess { call }),
        other => Err(ReplyParseError::UnexpectedShape {
            context: call,
            got: describe_term(other),
        }),
    }
}

/// Parser for `suspend_process/2`, whose spec is `boolean()`
/// (`erlang.erl:6361`).
///
/// `true` -> `SuspendResult::Suspended` (count incremented).
/// `false` -> `SuspendResult::AlreadySuspending` (only with
/// `unless_suspending`; see `erlang.erl:6334-6336`).
/// `badarg` is surfaced as `NoSuchProcess` (rex wraps the BIF's badarg
/// exception in a `{badrpc, ...}` envelope, caught above).
fn parse_suspend2_reply(mut t: Term, call: &'static str) -> Result<SuspendResult, ReplyParseError> {
    if let Some(reason) = take_badrpc_reason(&mut t) {
        if extract_exit_badarg(&reason).is_some() {
            return Err(ReplyParseError::NoSuchProcess { call });
        }
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &t {
        Term::Atom(a) if a.as_str() == "true" => Ok(SuspendResult::Suspended),
        Term::Atom(a) if a.as_str() == "false" => Ok(SuspendResult::AlreadySuspending),
        Term::Atom(a) if a.as_str() == "badarg" => Err(ReplyParseError::NoSuchProcess { call }),
        other => Err(ReplyParseError::UnexpectedShape {
            context: call,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Public verbs
// ---------------------------------------------------------------------------

/// Build a request for `erlang:exit/2`.
///
/// Sends an exit signal to `pid` with `reason`. Returns `true` on success.
/// Reference: `erts/preloaded/src/erlang.erl::exit/2`.
pub fn exit(
    rpc: &mut Rpc,
    pid: Pid,
    reason: Term,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let (id, msg) = rpc.call(
        erlang_atom(),
        Atom::known("exit"),
        list2(Term::Pid(pid), reason),
    );
    let parser = ReplyParser::new(|t| parse_true_reply(t, "erlang:exit/2"));
    Ok((id, msg, parser))
}

/// Build a request for `erlang:exit/3` (OTP 28+ signal-options form).
///
/// Sends an exit signal with options. Callers targeting OTP < 28 should use
/// [`exit`] instead; this call will return a `BadRpc` at runtime on older peers
/// (the BIF is undefined there).
/// Reference: `erts/preloaded/src/erlang.erl:2647` (`-doc #{since => <<"OTP 28.0">>}`).
pub fn exit_opts(
    rpc: &mut Rpc,
    pid: Pid,
    reason: Term,
    opts: ExitOpts,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let opts_term = opts.to_term();
    let (id, msg) = rpc.call(
        erlang_atom(),
        Atom::known("exit"),
        list3(Term::Pid(pid), reason, opts_term),
    );
    let parser = ReplyParser::new(|t| parse_true_reply(t, "erlang:exit/3"));
    Ok((id, msg, parser))
}

/// Build a request for `erlang:suspend_process/1`.
///
/// Suspends `pid`. Returns `()` on success.
/// Reference: `erts/preloaded/src/erlang.erl::suspend_process/1`.
pub fn suspend(
    rpc: &mut Rpc,
    pid: Pid,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let (id, msg) = rpc.call(
        erlang_atom(),
        Atom::known("suspend_process"),
        Term::List {
            elements: vec![Term::Pid(pid)],
            tail: Box::new(Term::Nil),
        },
    );
    let parser = ReplyParser::new(|t| parse_suspend1_reply(t, "erlang:suspend_process/1"));
    Ok((id, msg, parser))
}

/// Build a request for `erlang:suspend_process/2`.
///
/// Suspends `pid` with options from [`SuspendOpts`]. Returns
/// [`SuspendResult`] so callers can distinguish the `unless_suspending`
/// no-op (`false`) from a successful increment (`true`).
/// Reference: `erts/preloaded/src/erlang.erl:6361` (spec),
/// `:6367-6390` (option semantics).
pub fn suspend_opts(
    rpc: &mut Rpc,
    pid: Pid,
    opts: SuspendOpts,
) -> Result<(PendingId, DistMessage, ReplyParser<SuspendResult>), MutateError> {
    let opts_term = opts.to_term();
    let (id, msg) = rpc.call(
        erlang_atom(),
        Atom::known("suspend_process"),
        list2(Term::Pid(pid), opts_term),
    );
    let parser = ReplyParser::new(|t| parse_suspend2_reply(t, "erlang:suspend_process/2"));
    Ok((id, msg, parser))
}

/// Build a request for `erlang:resume_process/1`.
///
/// Resumes a suspended `pid`. Returns `()` on success.
/// Reference: `erts/preloaded/src/erlang.erl::resume_process/1`.
pub fn resume(
    rpc: &mut Rpc,
    pid: Pid,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let (id, msg) = rpc.call(
        erlang_atom(),
        Atom::known("resume_process"),
        Term::List {
            elements: vec![Term::Pid(pid)],
            tail: Box::new(Term::Nil),
        },
    );
    let parser = ReplyParser::new(|t| parse_true_reply(t, "erlang:resume_process/1"));
    Ok((id, msg, parser))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_dist::rpc::LocalCaller;
    use erly_symbols::{NodeName, Pid as ErlPid};

    fn test_rpc() -> Rpc {
        let caller = LocalCaller::try_from_raw(NodeName::parse("test@host").expect("valid"), 7)
            .expect("nonzero");
        Rpc::new(caller, false)
    }

    fn atom_t(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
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

    fn make_pid() -> ErlPid {
        ErlPid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), 0, 0, 1)
    }

    // --- exit/2 ---

    #[test]
    fn exit_true_reply() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = exit(&mut rpc, pid, atom_t("kill")).unwrap();
        assert!(parser.parse(atom_t("true")).is_ok());
    }

    #[test]
    fn exit_badrpc_detection() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = exit(&mut rpc, pid, atom_t("kill")).unwrap();
        let err = parser.parse(badrpc_term(atom_t("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "erlang:exit/2",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn exit_unexpected_shape() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = exit(&mut rpc, pid, atom_t("kill")).unwrap();
        let err = parser.parse(Term::Integer(42)).unwrap_err();
        assert!(
            matches!(err, ReplyParseError::UnexpectedShape { .. }),
            "got: {err:?}"
        );
    }

    // --- exit/3 ---

    #[test]
    fn exit_opts_encodes_bare_priority_atom() {
        let opts = ExitOpts { priority: true };
        assert_eq!(
            opts.to_term(),
            Term::List {
                elements: vec![atom_t("priority")],
                tail: Box::new(Term::Nil),
            }
        );
    }

    #[test]
    fn exit_opts_true_reply() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let opts = ExitOpts { priority: true };
        let (_id, _msg, parser) = exit_opts(&mut rpc, pid, atom_t("kill"), opts).unwrap();
        assert!(parser.parse(atom_t("true")).is_ok());
    }

    #[test]
    fn exit_opts_badrpc_detection() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) =
            exit_opts(&mut rpc, pid, atom_t("kill"), ExitOpts::default()).unwrap();
        let err = parser.parse(badrpc_term(atom_t("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "erlang:exit/3",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    // --- suspend_process/1 ---

    #[test]
    fn suspend_true_reply() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = suspend(&mut rpc, pid).unwrap();
        assert!(parser.parse(atom_t("true")).is_ok());
    }

    #[test]
    fn suspend_badrpc_detection() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = suspend(&mut rpc, pid).unwrap();
        let err = parser.parse(badrpc_term(atom_t("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "erlang:suspend_process/1",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn suspend_badrpc_badarg_classified_as_no_such_process() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = suspend(&mut rpc, pid).unwrap();
        let err = parser.parse(badrpc_term(exit_badarg_reason())).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::NoSuchProcess {
                    call: "erlang:suspend_process/1"
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn suspend_badarg_atom_classified_as_no_such_process() {
        // OTP wraps badarg via rex, but the parser also accepts a raw
        // `badarg` atom defensively (the doc-comment on parse_suspend1_reply
        // calls this out). Verify it classifies to NoSuchProcess rather
        // than UnexpectedShape so callers get a typed signal.
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = suspend(&mut rpc, pid).unwrap();
        let err = parser.parse(atom_t("badarg")).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::NoSuchProcess {
                    call: "erlang:suspend_process/1"
                }
            ),
            "got: {err:?}"
        );
    }

    // --- suspend_process/2 ---

    #[test]
    fn suspend_opts_true_reply_is_suspended() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let opts = SuspendOpts {
            unless_suspending: true,
            ..SuspendOpts::default()
        };
        let (_id, _msg, parser) = suspend_opts(&mut rpc, pid, opts).unwrap();
        let res = parser.parse(atom_t("true")).unwrap();
        assert_eq!(res, SuspendResult::Suspended);
    }

    #[test]
    fn suspend_opts_false_reply_is_already_suspending() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        // OTP returns `false` from suspend_process/2 when `unless_suspending`
        // is set and the caller already suspends the target (erlang.erl
        // :6334-6336). Verify we surface the boolean rather than rejecting it
        // as an unexpected shape.
        let opts = SuspendOpts {
            unless_suspending: true,
            ..SuspendOpts::default()
        };
        let (_id, _msg, parser) = suspend_opts(&mut rpc, pid, opts).unwrap();
        let res = parser.parse(atom_t("false")).unwrap();
        assert_eq!(res, SuspendResult::AlreadySuspending);
    }

    #[test]
    fn suspend_opts_badrpc_badarg_classified_as_no_such_process() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = suspend_opts(&mut rpc, pid, SuspendOpts::default()).unwrap();
        let err = parser.parse(badrpc_term(exit_badarg_reason())).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::NoSuchProcess {
                    call: "erlang:suspend_process/2"
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn suspend_opts_encodes_bare_asynchronous() {
        // Plain `asynchronous` atom in the option list (no reply tag).
        let opts = SuspendOpts {
            asynchronous: Some(Asynchronous::Bare),
            ..SuspendOpts::default()
        };
        let t = opts.to_term();
        match &t {
            Term::List { elements, .. } => {
                assert_eq!(elements.len(), 1);
                assert!(matches!(&elements[0], Term::Atom(a) if a.as_str() == "asynchronous"));
            }
            other => panic!("expected list, got {other:?}"),
        }
    }

    #[test]
    fn suspend_opts_encodes_asynchronous_with_reply_tag() {
        // `{asynchronous, ReplyTag}` form per OTP spec
        // `Opt :: ... | {asynchronous, term()}` (erlang.erl:6361).
        let tag = atom_t("my_reply_tag");
        let opts = SuspendOpts {
            asynchronous: Some(Asynchronous::WithReplyTag(tag.clone())),
            ..SuspendOpts::default()
        };
        let t = opts.to_term();
        match &t {
            Term::List { elements, .. } => {
                assert_eq!(elements.len(), 1);
                match &elements[0] {
                    Term::Tuple(parts) => {
                        assert_eq!(parts.len(), 2);
                        assert!(matches!(&parts[0], Term::Atom(a) if a.as_str() == "asynchronous"));
                        assert_eq!(parts[1], tag);
                    }
                    other => panic!("expected tuple, got {other:?}"),
                }
            }
            other => panic!("expected list, got {other:?}"),
        }
    }

    #[test]
    fn suspend_opts_async_and_unless_suspending_encode_together() {
        let opts = SuspendOpts {
            asynchronous: Some(Asynchronous::Bare),
            unless_suspending: true,
        };
        let t = opts.to_term();
        match &t {
            Term::List { elements, .. } => {
                assert_eq!(elements.len(), 2);
                assert!(matches!(&elements[0], Term::Atom(a) if a.as_str() == "asynchronous"));
                assert!(matches!(&elements[1], Term::Atom(a) if a.as_str() == "unless_suspending"));
            }
            other => panic!("expected list, got {other:?}"),
        }
    }

    // --- resume_process/1 ---

    #[test]
    fn resume_true_reply() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = resume(&mut rpc, pid).unwrap();
        assert!(parser.parse(atom_t("true")).is_ok());
    }

    #[test]
    fn resume_badrpc_detection() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = resume(&mut rpc, pid).unwrap();
        let err = parser.parse(badrpc_term(atom_t("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "erlang:resume_process/1",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }
}
