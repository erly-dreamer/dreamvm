//! `app` submodule -- OTP application lifecycle mutations.
//!
//! Wraps:
//! - `application:start/1` -- start an application with OTP default type
//!   (`temporary`).
//! - `application:start/2` -- start an application with an explicit type.
//! - `application:ensure_started/1` -- start if not already started.
//! - `application:ensure_started/2` -- start with explicit type if not
//!   already started.
//! - `application:stop/1` -- stop a running application.
//!
//! Reference: `lib/kernel/src/application.erl` lines 74 (`restart_type()`),
//! 489-490 (`start/1` default `temporary`), 521-529 (semantics), 746-749.
//!
//! OTP reply shapes (from `application.erl`):
//! - `start/1,2` and `ensure_started/1,2`: `ok | {error, Reason}`.
//!   - `{error, {already_started, App}}` -- app is already running.
//!   - `{error, {not_started, Dep}}` -- required dependency not started.
//!   - `{error, {bad_return, ...}}` / other -- captured as `OtherError`.
//! - `stop/1`: `ok | {error, Reason}`.
//!   - `{error, {not_started, App}}` -- app is not running.

use erly_dist::rpc::{PendingId, Rpc};
use erly_etf::Term;
use erly_symbols::Atom;

use crate::error::{MutateError, ReplyParseError};
use crate::parsers::{expect_atom, take_badrpc_reason};
use crate::{DistMessage, ReplyParser};

// ---------------------------------------------------------------------------
// AppStartType
// ---------------------------------------------------------------------------

/// OTP application start type.
///
/// Mirrors `restart_type()` from `lib/kernel/src/application.erl:74`.
///
/// - `Permanent`: if the application terminates (for any reason), the whole
///   node is terminated (abnormally).
/// - `Transient`: if the application terminates abnormally, the node is
///   terminated; normal exit is only reported.
/// - `Temporary`: any termination is only reported (OTP default for
///   `application:start/1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppStartType {
    /// Node terminates when this application terminates.
    Permanent,
    /// Node terminates on abnormal exit; normal exit is only reported.
    Transient,
    /// Termination is only reported (OTP default).
    Temporary,
}

impl AppStartType {
    fn as_atom_str(self) -> &'static str {
        match self {
            Self::Permanent => "permanent",
            Self::Transient => "transient",
            Self::Temporary => "temporary",
        }
    }
}

// ---------------------------------------------------------------------------
// AppStartResult
// ---------------------------------------------------------------------------

/// Result of `application:start/1,2` or `application:ensure_started/1,2`.
///
/// OTP returns `ok` or `{error, Reason}` shapes; this enum captures all
/// documented error reasons plus a catch-all for undocumented ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppStartResult {
    /// The application started successfully.
    Started,
    /// The application was already running.
    ///
    /// Returned by `application:start/1,2` when the application is already
    /// started. `ensure_started` callers treat this as success.
    AlreadyStarted,
    /// A required dependency application is not started.
    NotStarted {
        /// The atom name of the missing dependency.
        dep: Atom,
    },
    /// The argument is not a valid application name.
    BadApplication,
    /// An unclassified OTP error.
    OtherError(Term),
}

// ---------------------------------------------------------------------------
// AppStopResult
// ---------------------------------------------------------------------------

/// Result of `application:stop/1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppStopResult {
    /// The application was stopped successfully.
    Stopped,
    /// The application was not running.
    NotStarted,
    /// An unclassified OTP error.
    OtherError(Term),
}

// ---------------------------------------------------------------------------
// Encode helpers
// ---------------------------------------------------------------------------

fn application_atom() -> Atom {
    Atom::known("application")
}

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn one_arg_list(a: Term) -> Term {
    Term::List {
        elements: vec![a],
        tail: Box::new(Term::Nil),
    }
}

fn two_arg_list(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// Public verbs
// ---------------------------------------------------------------------------

/// Build a request for `application:start/1` (OTP default type `temporary`).
///
/// Reply shape: `ok | {error, Reason}`.
/// Reference: `lib/kernel/src/application.erl:489-490`.
pub fn start(
    rpc: &mut Rpc,
    app: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>), MutateError> {
    let (id, msg) = rpc.call(
        application_atom(),
        Atom::known("start"),
        one_arg_list(Term::Atom(app)),
    );
    let parser = ReplyParser::new(|t| parse_start_reply(t, "application:start/1"));
    Ok((id, msg, parser))
}

/// Build a request for `application:start/2` with an explicit start type.
///
/// Reply shape: `ok | {error, Reason}`.
/// Reference: `lib/kernel/src/application.erl:521-529`.
pub fn start_typed(
    rpc: &mut Rpc,
    app: Atom,
    start_type: AppStartType,
) -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>), MutateError> {
    let type_term = atom_term(start_type.as_atom_str());
    let (id, msg) = rpc.call(
        application_atom(),
        Atom::known("start"),
        two_arg_list(Term::Atom(app), type_term),
    );
    let parser = ReplyParser::new(|t| parse_start_reply(t, "application:start/2"));
    Ok((id, msg, parser))
}

/// Build a request for `application:ensure_started/1`.
///
/// Same reply shape as `start/1` but `already_started` is semantically
/// `Ok` from the caller's perspective. The parser maps it to
/// `AppStartResult::AlreadyStarted` so the caller can distinguish if needed.
///
/// Reference: `lib/kernel/src/application.erl::ensure_started/1`.
pub fn ensure_started(
    rpc: &mut Rpc,
    app: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>), MutateError> {
    let (id, msg) = rpc.call(
        application_atom(),
        Atom::known("ensure_started"),
        one_arg_list(Term::Atom(app)),
    );
    let parser = ReplyParser::new(|t| parse_start_reply(t, "application:ensure_started/1"));
    Ok((id, msg, parser))
}

/// Build a request for `application:ensure_started/2` with explicit type.
pub fn ensure_started_typed(
    rpc: &mut Rpc,
    app: Atom,
    start_type: AppStartType,
) -> Result<(PendingId, DistMessage, ReplyParser<AppStartResult>), MutateError> {
    let type_term = atom_term(start_type.as_atom_str());
    let (id, msg) = rpc.call(
        application_atom(),
        Atom::known("ensure_started"),
        two_arg_list(Term::Atom(app), type_term),
    );
    let parser = ReplyParser::new(|t| parse_start_reply(t, "application:ensure_started/2"));
    Ok((id, msg, parser))
}

/// Build a request for `application:stop/1`.
///
/// Reply shape: `ok | {error, Reason}`.
/// Reference: `lib/kernel/src/application.erl::stop/1`.
pub fn stop(
    rpc: &mut Rpc,
    app: Atom,
) -> Result<(PendingId, DistMessage, ReplyParser<AppStopResult>), MutateError> {
    let (id, msg) = rpc.call(
        application_atom(),
        Atom::known("stop"),
        one_arg_list(Term::Atom(app)),
    );
    let parser = ReplyParser::new(|t| parse_stop_reply(t, "application:stop/1"));
    Ok((id, msg, parser))
}

// ---------------------------------------------------------------------------
// Reply parsers
// ---------------------------------------------------------------------------

fn parse_start_reply(mut t: Term, call: &'static str) -> Result<AppStartResult, ReplyParseError> {
    // badrpc check MUST come first (per discipline in AGENTS.md).
    if let Some(reason) = take_badrpc_reason(&mut t) {
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &t {
        Term::Atom(a) if a.as_str() == "ok" => Ok(AppStartResult::Started),
        Term::Tuple(elems) if elems.len() == 2 => match &elems[0] {
            Term::Atom(tag) if tag.as_str() == "error" => parse_start_error(&elems[1], call),
            _ => Err(ReplyParseError::UnexpectedShape {
                context: call,
                got: crate::error::describe_term(&t),
            }),
        },
        other => Err(ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::error::describe_term(other),
        }),
    }
}

fn parse_start_error(
    reason: &Term,
    _call: &'static str,
) -> Result<AppStartResult, ReplyParseError> {
    // {already_started, App} | {not_started, Dep}
    if let Term::Tuple(elems) = reason {
        if elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "already_started")
        {
            return Ok(AppStartResult::AlreadyStarted);
        }
        if elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "not_started") {
            let dep = expect_atom(&elems[1], "application start not_started dep")?;
            return Ok(AppStartResult::NotStarted { dep });
        }
    }
    // bad_application (atom)
    if matches!(reason, Term::Atom(a) if a.as_str() == "bad_application") {
        return Ok(AppStartResult::BadApplication);
    }
    // Fallback: preserve the raw error term.
    Ok(AppStartResult::OtherError(reason.clone()))
}

fn parse_stop_reply(mut t: Term, call: &'static str) -> Result<AppStopResult, ReplyParseError> {
    if let Some(reason) = take_badrpc_reason(&mut t) {
        return Err(ReplyParseError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &mut t {
        Term::Atom(a) if a.as_str() == "ok" => Ok(AppStopResult::Stopped),
        Term::Tuple(elems) if elems.len() == 2 => {
            if !matches!(&elems[0], Term::Atom(tag) if tag.as_str() == "error") {
                return Err(ReplyParseError::UnexpectedShape {
                    context: call,
                    got: crate::error::describe_term(&t),
                });
            }
            // {error, {not_started, App}} or other
            if matches!(&elems[1], Term::Tuple(inner)
                if inner.len() == 2
                    && matches!(&inner[0], Term::Atom(a) if a.as_str() == "not_started"))
            {
                return Ok(AppStopResult::NotStarted);
            }
            let mut elems = std::mem::take(elems);
            Ok(AppStopResult::OtherError(
                elems.pop().expect("two-element error tuple has a reason"),
            ))
        }
        other => Err(ReplyParseError::UnexpectedShape {
            context: call,
            got: crate::error::describe_term(other),
        }),
    }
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

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn ok_term() -> Term {
        atom("ok")
    }

    fn error_tuple(reason: Term) -> Term {
        Term::Tuple(vec![atom("error"), reason])
    }

    fn already_started_reason(app: &str) -> Term {
        Term::Tuple(vec![atom("already_started"), atom(app)])
    }

    fn not_started_reason(dep: &str) -> Term {
        Term::Tuple(vec![atom("not_started"), atom(dep)])
    }

    fn badrpc_term(reason: Term) -> Term {
        Term::Tuple(vec![atom("badrpc"), reason])
    }

    // --- start/1 ---

    #[test]
    fn start_ok_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = start(&mut rpc, Atom::from_utf8(b"kernel").unwrap()).unwrap();
        let result = parser.parse(ok_term()).unwrap();
        assert_eq!(result, AppStartResult::Started);
    }

    #[test]
    fn start_already_started_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = start(&mut rpc, Atom::from_utf8(b"kernel").unwrap()).unwrap();
        let result = parser
            .parse(error_tuple(already_started_reason("kernel")))
            .unwrap();
        assert_eq!(result, AppStartResult::AlreadyStarted);
    }

    #[test]
    fn start_not_started_dep_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = start(&mut rpc, Atom::from_utf8(b"myapp").unwrap()).unwrap();
        let result = parser
            .parse(error_tuple(not_started_reason("stdlib")))
            .unwrap();
        assert_eq!(
            result,
            AppStartResult::NotStarted {
                dep: Atom::from_utf8(b"stdlib").unwrap()
            }
        );
    }

    #[test]
    fn start_badrpc_detection() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = start(&mut rpc, Atom::from_utf8(b"myapp").unwrap()).unwrap();
        let err = parser.parse(badrpc_term(atom("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "application:start/1",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn start_unexpected_shape() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = start(&mut rpc, Atom::from_utf8(b"myapp").unwrap()).unwrap();
        let err = parser.parse(Term::Integer(42)).unwrap_err();
        assert!(
            matches!(err, ReplyParseError::UnexpectedShape { .. }),
            "got: {err:?}"
        );
    }

    // --- start_typed ---

    #[test]
    fn start_typed_permanent_ok_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = start_typed(
            &mut rpc,
            Atom::from_utf8(b"myapp").unwrap(),
            AppStartType::Permanent,
        )
        .unwrap();
        let result = parser.parse(ok_term()).unwrap();
        assert_eq!(result, AppStartResult::Started);
    }

    // --- ensure_started ---

    #[test]
    fn ensure_started_ok_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) =
            ensure_started(&mut rpc, Atom::from_utf8(b"stdlib").unwrap()).unwrap();
        let result = parser.parse(ok_term()).unwrap();
        assert_eq!(result, AppStartResult::Started);
    }

    #[test]
    fn ensure_started_already_started_is_ok() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) =
            ensure_started(&mut rpc, Atom::from_utf8(b"stdlib").unwrap()).unwrap();
        let result = parser
            .parse(error_tuple(already_started_reason("stdlib")))
            .unwrap();
        assert_eq!(result, AppStartResult::AlreadyStarted);
    }

    #[test]
    fn ensure_started_badrpc_detection() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) =
            ensure_started(&mut rpc, Atom::from_utf8(b"stdlib").unwrap()).unwrap();
        let err = parser.parse(badrpc_term(atom("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "application:ensure_started/1",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    // --- stop ---

    #[test]
    fn stop_ok_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = stop(&mut rpc, Atom::from_utf8(b"myapp").unwrap()).unwrap();
        let result = parser.parse(ok_term()).unwrap();
        assert_eq!(result, AppStopResult::Stopped);
    }

    #[test]
    fn stop_not_started_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = stop(&mut rpc, Atom::from_utf8(b"myapp").unwrap()).unwrap();
        let result = parser
            .parse(error_tuple(Term::Tuple(vec![
                atom("not_started"),
                atom("myapp"),
            ])))
            .unwrap();
        assert_eq!(result, AppStopResult::NotStarted);
    }

    #[test]
    fn stop_other_error_moves_owned_reason() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = stop(&mut rpc, Atom::from_utf8(b"myapp").unwrap()).unwrap();
        let reason = Term::Binary(vec![1, 2, 3, 4]);
        let Term::Binary(bytes) = &reason else {
            unreachable!();
        };
        let original_storage = bytes.as_ptr();

        let result = parser.parse(error_tuple(reason)).unwrap();

        let AppStopResult::OtherError(Term::Binary(bytes)) = &result else {
            panic!("expected binary OtherError");
        };
        assert_eq!(bytes.as_slice(), [1, 2, 3, 4]);
        assert_eq!(bytes.as_ptr(), original_storage);
    }

    #[test]
    fn stop_badrpc_detection() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = stop(&mut rpc, Atom::from_utf8(b"myapp").unwrap()).unwrap();
        let err = parser.parse(badrpc_term(atom("nodedown"))).unwrap_err();
        assert!(
            matches!(
                err,
                ReplyParseError::BadRpc {
                    call: "application:stop/1",
                    ..
                }
            ),
            "got: {err:?}"
        );
    }

    #[test]
    fn stop_unexpected_shape() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = stop(&mut rpc, Atom::from_utf8(b"myapp").unwrap()).unwrap();
        let err = parser.parse(Term::Integer(99)).unwrap_err();
        assert!(
            matches!(err, ReplyParseError::UnexpectedShape { .. }),
            "got: {err:?}"
        );
    }
}
