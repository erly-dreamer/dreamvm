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
//! - `suspend_process/2`: same.
//! - `resume_process/1`: returns `true`.

use erly_etf::Term;
use erly_rpc::{PendingId, Rpc};
use erly_symbols::{Atom, Pid};

use crate::error::{MutateError, ReplyParseError};
use crate::parsers::{describe_term, is_badrpc};
use crate::{DistMessage, ReplyParser};

// ---------------------------------------------------------------------------
// ExitOpts (erlang:exit/3, OTP 28+)
// ---------------------------------------------------------------------------

/// Options for `erlang:exit/3`.
///
/// Currently the only documented option is `priority`. See `erlang.erl:2653`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExitOpts {
    /// If `Some`, sets the priority at which the exit signal is delivered.
    pub priority: Option<ExitPriority>,
}

/// Priority for exit signal delivery in `erlang:exit/3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitPriority {
    /// Normal scheduler priority.
    Normal,
    /// High priority.
    High,
    /// Max priority (reserved for OTP internal use; use with caution).
    Max,
}

impl ExitOpts {
    fn to_term(&self) -> Term {
        match &self.priority {
            None => Term::Nil,
            Some(p) => {
                let prio_atom = match p {
                    ExitPriority::Normal => "normal",
                    ExitPriority::High => "high",
                    ExitPriority::Max => "max",
                };
                let pair = Term::Tuple(vec![
                    Term::Atom(Atom::known("priority")),
                    Term::Atom(Atom::known(prio_atom)),
                ]);
                Term::List {
                    elements: vec![pair],
                    tail: Box::new(Term::Nil),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SuspendOpts (erlang:suspend_process/2)
// ---------------------------------------------------------------------------

/// Options for `erlang:suspend_process/2`.
///
/// Reference: `erlang.erl:6367-6390`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SuspendOpts {
    /// If `true`, perform an asynchronous suspend.
    pub asynchronous: bool,
    /// If `true`, succeed even if the process is already being suspended.
    pub unless_suspending: bool,
    /// If `true`, do not suspend -- just observe whether it would succeed.
    pub no_suspending: bool,
}

impl SuspendOpts {
    fn to_term(&self) -> Term {
        let mut elements = Vec::new();
        if self.asynchronous {
            elements.push(Term::Atom(Atom::known("asynchronous")));
        }
        if self.unless_suspending {
            elements.push(Term::Atom(Atom::known("unless_suspending")));
        }
        if self.no_suspending {
            elements.push(Term::Atom(Atom::known("no_suspending")));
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

fn parse_true_reply(t: Term, call: &'static str) -> Result<(), ReplyParseError> {
    if let Some(reason) = is_badrpc(&t) {
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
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
// suspend_process reply -- `true | badarg`
// ---------------------------------------------------------------------------

fn parse_suspend_reply(t: Term, call: &'static str) -> Result<(), ReplyParseError> {
    if let Some(reason) = is_badrpc(&t) {
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    // The happy path is `true`. The badarg case arrives as a `{badrpc, {'EXIT',
    // {badarg, ...}}}` envelope on an rpc:call (the BIF raises a badarg
    // exception which rex wraps). We surface it as NoSuchProcess.
    // A raw `badarg` atom at the top level is not expected on the wire
    // (OTP's rex wraps it), but guard defensively.
    match &t {
        Term::Atom(a) if a.as_str() == "true" => Ok(()),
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
    let parser = ReplyParser::new(|t| parse_suspend_reply(t, "erlang:suspend_process/1"));
    Ok((id, msg, parser))
}

/// Build a request for `erlang:suspend_process/2`.
///
/// Suspends `pid` with options from [`SuspendOpts`].
/// Reference: `erts/preloaded/src/erlang.erl:6367-6390`.
pub fn suspend_opts(
    rpc: &mut Rpc,
    pid: Pid,
    opts: SuspendOpts,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let opts_term = opts.to_term();
    let (id, msg) = rpc.call(
        erlang_atom(),
        Atom::known("suspend_process"),
        list2(Term::Pid(pid), opts_term),
    );
    let parser = ReplyParser::new(|t| parse_suspend_reply(t, "erlang:suspend_process/2"));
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
    use erly_rpc::LocalCaller;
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
    fn exit_opts_true_reply() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let opts = ExitOpts {
            priority: Some(ExitPriority::High),
        };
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
