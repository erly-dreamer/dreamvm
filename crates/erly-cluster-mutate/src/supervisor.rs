//! `supervisor` submodule -- OTP supervisor child mutations.
//!
//! Delegates wire encoding and reply decoding to `erly-supervisor` (the ready
//! ADR-0017 sans-io codec crate). The re-exported types ensure the two crates
//! cannot drift on wire shape.
//!
//! Wraps:
//! - `supervisor:start_child/2` -- add and start a child.
//! - `supervisor:restart_child/2` -- restart a stopped child.
//! - `supervisor:terminate_child/2` -- stop a running child.
//! - `supervisor:delete_child/2` -- remove a stopped child spec.
//!
//! Reference: `lib/stdlib/src/supervisor.erl`.

use erly_etf::Term;
use erly_rpc::{PendingId, Rpc};
use erly_symbols::{Atom, Pid};

use crate::error::{MutateError, ReplyParseError};
use crate::{DistMessage, ReplyParser};

// ---------------------------------------------------------------------------
// Re-exports from erly-supervisor (ADR 0017 codec delegation)
// ---------------------------------------------------------------------------

/// Result of `supervisor:start_child/2`.
pub use erly_supervisor::{RestartChildOk, StartChildResult};

// ---------------------------------------------------------------------------
// SupervisorRef
// ---------------------------------------------------------------------------

/// A reference to a supervisor process.
///
/// Accepted by `supervisor:start_child/2`, `restart_child/2`,
/// `terminate_child/2`, `delete_child/2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorRef {
    /// A direct pid reference.
    Pid(Pid),
    /// A locally registered name.
    Name(Atom),
}

impl SupervisorRef {
    fn to_term(&self) -> Term {
        match self {
            Self::Pid(p) => erly_supervisor::sup_pid(p.clone()),
            Self::Name(a) => erly_supervisor::sup_local(a.clone()),
        }
    }
}

impl From<Pid> for SupervisorRef {
    fn from(p: Pid) -> Self {
        Self::Pid(p)
    }
}

impl From<Atom> for SupervisorRef {
    fn from(a: Atom) -> Self {
        Self::Name(a)
    }
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

fn map_sup_error(e: erly_supervisor::SupervisorError) -> ReplyParseError {
    // Preserve the typed source per ADR 0017 / CLAUDE.md "stringifying a
    // typed error" pitfall. Consumers can downcast through `source()` or
    // pattern-match on `ReplyParseError::SupervisorCodec(inner)` to recover
    // the codec-side variant payload (`DecodeChild`, `MissingCountKey`, etc.).
    ReplyParseError::SupervisorCodec(e)
}

// ---------------------------------------------------------------------------
// Public verbs
// ---------------------------------------------------------------------------

/// Build a request for `supervisor:start_child/2`.
///
/// `spec_or_args` is the child spec term (for static supervisor) or the
/// arguments list (for `simple_one_for_one`).
pub fn start_child(
    rpc: &mut Rpc,
    sup: SupervisorRef,
    spec_or_args: Term,
) -> Result<(PendingId, DistMessage, ReplyParser<StartChildResult>), MutateError> {
    let env = erly_supervisor::encode_start_child_call(sup.to_term(), spec_or_args);
    let label = env.label;
    let (id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        erly_supervisor::parse_start_child_reply(t, label).map_err(map_sup_error)
    });
    Ok((id, msg, parser))
}

/// Build a request for `supervisor:restart_child/2`.
///
/// `id` is the child id (any term, as OTP accepts).
pub fn restart_child(
    rpc: &mut Rpc,
    sup: SupervisorRef,
    id: Term,
) -> Result<(PendingId, DistMessage, ReplyParser<RestartChildOk>), MutateError> {
    let env = erly_supervisor::encode_restart_child_call(sup.to_term(), id);
    let label = env.label;
    let (rpc_id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        erly_supervisor::parse_restart_child_reply(t, label).map_err(map_sup_error)
    });
    Ok((rpc_id, msg, parser))
}

/// Build a request for `supervisor:terminate_child/2`.
pub fn terminate_child(
    rpc: &mut Rpc,
    sup: SupervisorRef,
    id: Term,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let env = erly_supervisor::encode_terminate_child_call(sup.to_term(), id);
    let label = env.label;
    let (rpc_id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        erly_supervisor::parse_terminate_child_reply(t, label).map_err(map_sup_error)
    });
    Ok((rpc_id, msg, parser))
}

/// Build a request for `supervisor:delete_child/2`.
pub fn delete_child(
    rpc: &mut Rpc,
    sup: SupervisorRef,
    id: Term,
) -> Result<(PendingId, DistMessage, ReplyParser<()>), MutateError> {
    let env = erly_supervisor::encode_delete_child_call(sup.to_term(), id);
    let label = env.label;
    let (rpc_id, msg) = rpc.call(env.module, env.function, env.args);
    let parser = ReplyParser::new(move |t| {
        erly_supervisor::parse_delete_child_reply(t, label).map_err(map_sup_error)
    });
    Ok((rpc_id, msg, parser))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::Term;
    use erly_rpc::LocalCaller;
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

    fn sup_ref() -> SupervisorRef {
        SupervisorRef::Name(Atom::from_utf8(b"my_sup").unwrap())
    }

    // --- terminate_child ---

    #[test]
    fn terminate_child_ok_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = terminate_child(&mut rpc, sup_ref(), atom_t("worker1")).unwrap();
        assert!(parser.parse(atom_t("ok")).is_ok());
    }

    // --- delete_child ---

    #[test]
    fn delete_child_ok_reply() {
        let mut rpc = test_rpc();
        let (_id, _msg, parser) = delete_child(&mut rpc, sup_ref(), atom_t("worker1")).unwrap();
        assert!(parser.parse(atom_t("ok")).is_ok());
    }

    // --- start_child ---

    #[test]
    fn start_child_ok_pid_reply() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) =
            start_child(&mut rpc, sup_ref(), atom_t("child_spec_placeholder")).unwrap();
        // OTP returns `{ok, Pid}` for a started child.
        let reply = Term::Tuple(vec![atom_t("ok"), Term::Pid(pid.clone())]);
        let result = parser.parse(reply).unwrap();
        assert!(matches!(
            result,
            StartChildResult::Started { child: Some(_) }
        ));
    }

    #[test]
    fn restart_child_ok_reply() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let (_id, _msg, parser) = restart_child(&mut rpc, sup_ref(), atom_t("worker1")).unwrap();
        // OTP `restart_child/2` returns `{ok, Pid}` or `{ok, Pid, Info}`.
        let reply = Term::Tuple(vec![atom_t("ok"), Term::Pid(pid)]);
        let result = parser.parse(reply).unwrap();
        // Just verifying it decodes; exact variant shape is owned by
        // erly-supervisor::RestartChildOk.
        let _ = result;
    }

    #[test]
    fn map_sup_error_preserves_typed_source() {
        // Verify the typed `SupervisorCodec(inner)` variant carries the
        // codec source so consumers can downcast / pattern-match on the
        // full erly-supervisor diagnostic.
        let inner = erly_supervisor::SupervisorError::DecodeChild {
            call: "supervisor:which_children",
            got: erly_etf::TermDescription::Integer(7),
        };
        let mapped = map_sup_error(inner);
        match mapped {
            ReplyParseError::SupervisorCodec(erly_supervisor::SupervisorError::DecodeChild {
                call,
                ref got,
            }) => {
                assert_eq!(call, "supervisor:which_children");
                assert!(matches!(got, erly_etf::TermDescription::Integer(7)));
            }
            other => panic!("expected SupervisorCodec(DecodeChild), got {other:?}"),
        }
    }
}
