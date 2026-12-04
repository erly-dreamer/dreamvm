//! Argument encoders for `erly_companion` RPC calls.
//!
//! Each function builds the `args` [`Term`] for one companion RPC.

use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::anchor::error::ActionCountOverflow;
use crate::anchor::types::CleanupAction;

// ---------------------------------------------------------------------------
// Action encoding
// ---------------------------------------------------------------------------

/// Encode one [`CleanupAction`] into its companion wire shape.
///
/// - `CoverUncover { module, owner }` -> `{cover_uncover, module, owner}`
/// - `SetCoverageModeNone` -> `set_coverage_mode_none`
/// - `StopTracer` -> `stop_tracer`
/// - `UnregisterName(n)` -> `{unregister_name, n}`
/// - `DeleteEtsTable(t)` -> `{delete_ets, t}`
/// - `Apply { module, function, args }` -> `{apply, module, function, args_list}`
fn encode_action(action: CleanupAction) -> Term {
    match action {
        CleanupAction::CoverUncover { module, owner } => Term::Tuple(vec![
            atom("cover_uncover"),
            Term::Atom(module),
            Term::Reference(owner),
        ]),
        CleanupAction::SetCoverageModeNone => atom("set_coverage_mode_none"),
        CleanupAction::StopTracer => atom("stop_tracer"),
        CleanupAction::UnregisterName(n) => {
            Term::Tuple(vec![atom("unregister_name"), Term::Atom(n)])
        }
        CleanupAction::DeleteEtsTable(t) => Term::Tuple(vec![atom("delete_ets"), Term::Atom(t)]),
        CleanupAction::Apply {
            module,
            function,
            args,
        } => {
            let args_list = proper_list(args);
            Term::Tuple(vec![
                atom("apply"),
                Term::Atom(module),
                Term::Atom(function),
                args_list,
            ])
        }
    }
}

/// Encode a `Vec<CleanupAction>` into a proper Erlang list of encoded
/// action terms.
fn encode_actions(actions: Vec<CleanupAction>) -> Term {
    let encoded: Vec<Term> = actions.into_iter().map(encode_action).collect();
    proper_list(encoded)
}

// ---------------------------------------------------------------------------
// RPC argument builders
// ---------------------------------------------------------------------------

/// Build the `args` term for `erly_companion:version/0`.
///
/// `version/0` takes no arguments; the args term is an empty list (`[]`).
pub fn args_version() -> Term {
    Term::Nil
}

/// Build the `args` term for `code:load_binary/3`.
///
/// `code:load_binary(Module, Filename, Binary)` where Module is the atom
/// `erly_companion`, Filename is a charlist `"erly_companion.beam"`
/// (`code:load_binary/3` accepts a charlist or atom filename per its
/// `is_list(File) orelse is_atom(File)` guard in `code.erl`; we pass the
/// charlist form), and Binary is the raw `.beam` bytes.
pub fn args_load_binary(bytes: &'static [u8]) -> Term {
    let module = atom("erly_companion");
    let filename = charlist("erly_companion.beam");
    let binary = Term::Binary(bytes.to_vec());
    proper_list(vec![module, filename, binary])
}

/// Build the `args` term for `erlang:system_info(otp_release)`.
pub fn args_system_info_otp_release() -> Term {
    proper_list(vec![atom("otp_release")])
}

/// Build the `args` term for `erly_companion:install_anchor/2`.
///
/// `install_anchor(LocalNodeName, Actions)`.
pub fn args_install_anchor(local_node: &NodeName, actions: Vec<CleanupAction>) -> Term {
    // NodeName owns an already-validated atom; reuse it rather than
    // re-validating the bytes through `Atom::from_utf8`.
    let node_atom = Term::Atom(local_node.as_atom().clone());
    let actions_list = encode_actions(actions);
    proper_list(vec![node_atom, actions_list])
}

/// Build the `args` term for `erly_companion:update_anchor/2`.
///
/// `update_anchor(AnchorPid, NewActions)`.
pub fn args_update_anchor(anchor_pid: &Pid, actions: Vec<CleanupAction>) -> Term {
    let actions_list = encode_actions(actions);
    proper_list(vec![Term::Pid(anchor_pid.clone()), actions_list])
}

/// Build the `args` term for `erly_companion:ping_anchor/1`.
///
/// `ping_anchor(AnchorPid)`.
pub fn args_ping_anchor(anchor_pid: &Pid) -> Term {
    proper_list(vec![Term::Pid(anchor_pid.clone())])
}

/// Build the `args` term for `erly_companion:cleanup_anchor/2`.
///
/// `cleanup_anchor(AnchorPid, ActionCount)`.
///
/// `action_count` is the number of cleanup actions registered at the
/// time of the call. The companion uses this to compute a scaled reply
/// timeout (`reply_timeout_for(ActionCount)`) so that large action lists
/// do not false-timeout while the peer is still running cleanup.
///
/// Returns [`ActionCountOverflow`] if `action_count` does not fit in
/// `i32`, the 32-bit integer this encoder emits on the wire. The
/// peer's own guard is broader (any nonnegative integer), so the
/// bound is local to this encoder, not a peer admission limit. In
/// practice unreachable (registered action counts are small), but
/// the guard is documentation: silent truncation would underflow or
/// wrap to a tiny value, collapsing the scaled reply timeout.
pub fn args_cleanup_anchor(
    anchor_pid: &Pid,
    action_count: usize,
) -> Result<Term, ActionCountOverflow> {
    let count_i32 =
        i32::try_from(action_count).map_err(|_| ActionCountOverflow { action_count })?;
    let count_term = Term::Integer(count_i32);
    Ok(proper_list(vec![Term::Pid(anchor_pid.clone()), count_term]))
}

/// Build the `args` term for `erly_companion:dismiss_anchor/1`.
///
/// `dismiss_anchor(AnchorPid)`.
pub fn args_dismiss_anchor(anchor_pid: &Pid) -> Term {
    proper_list(vec![Term::Pid(anchor_pid.clone())])
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("static atom fits OTP cap"))
}

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Encode a `&str` as an Erlang charlist (proper list of integer codepoints).
/// Used for `file:filename()` arguments like the `Filename` in
/// `code:load_binary/3`.
fn charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.chars().map(|c| Term::Integer(c as i32)).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_owner() -> erly_symbols::Ref {
        erly_symbols::Ref::new(Atom::known("peer@host"), 1, &[7, 8, 9]).expect("valid reference")
    }

    /// `CoverUncover` encodes to the companion's `cover_uncover/2` shape,
    /// carrying the owner reference the companion returned when it
    /// instrumented the module; the companion keeps the original object
    /// code under that owner.
    #[test]
    fn encode_cover_uncover() {
        let action = CleanupAction::CoverUncover {
            module: Atom::known("my_module"),
            owner: test_owner(),
        };
        let term = encode_action(action);
        match &term {
            Term::Tuple(elems) if elems.len() == 3 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "cover_uncover"));
                assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "my_module"));
                assert!(matches!(&elems[2], Term::Reference(r) if r == &test_owner()));
            }
            other => panic!("expected 3-tuple, got {other:?}"),
        }
    }

    /// `SetCoverageModeNone` is a bare atom, like `StopTracer`: native
    /// coverage is node-global, so there is no module to name.
    #[test]
    fn encode_set_coverage_mode_none() {
        let action = CleanupAction::SetCoverageModeNone;
        let term = encode_action(action);
        assert!(matches!(&term, Term::Atom(a) if a.as_str() == "set_coverage_mode_none"));
    }

    #[test]
    fn encode_stop_tracer() {
        let action = CleanupAction::StopTracer;
        let term = encode_action(action);
        assert!(matches!(&term, Term::Atom(a) if a.as_str() == "stop_tracer"));
    }

    #[test]
    fn encode_unregister_name() {
        let action = CleanupAction::UnregisterName(Atom::known("my_server"));
        let term = encode_action(action);
        match &term {
            Term::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "unregister_name"));
                assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "my_server"));
            }
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    #[test]
    fn encode_delete_ets_table() {
        let action = CleanupAction::DeleteEtsTable(Atom::known("my_table"));
        let term = encode_action(action);
        match &term {
            Term::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "delete_ets"));
                assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "my_table"));
            }
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    #[test]
    fn encode_apply() {
        let action = CleanupAction::Apply {
            module: Atom::known("mymod"),
            function: Atom::known("myfun"),
            args: vec![Term::SmallInteger(42)],
        };
        let term = encode_action(action);
        match &term {
            Term::Tuple(elems) if elems.len() == 4 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "apply"));
                assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "mymod"));
                assert!(matches!(&elems[2], Term::Atom(a) if a.as_str() == "myfun"));
                // args list: [42]
                match &elems[3] {
                    Term::List { elements, tail } => {
                        assert_eq!(elements.len(), 1);
                        assert!(matches!(elements[0], Term::SmallInteger(42)));
                        assert!(matches!(**tail, Term::Nil));
                    }
                    other => panic!("expected args list, got {other:?}"),
                }
            }
            other => panic!("expected 4-tuple, got {other:?}"),
        }
    }

    #[test]
    fn args_version_is_nil() {
        assert_eq!(args_version(), Term::Nil);
    }

    #[test]
    fn args_install_anchor_shape() {
        let node = NodeName::parse("erly@127.0.0.1").unwrap();
        let actions = vec![CleanupAction::StopTracer];
        let args = args_install_anchor(&node, actions);
        match &args {
            Term::List { elements, tail } => {
                assert_eq!(elements.len(), 2);
                assert_eq!(
                    elements[0],
                    Term::Atom(Atom::known("erly@127.0.0.1")),
                    "the node arg must carry the caller's local node atom"
                );
                assert_eq!(
                    elements[1],
                    Term::List {
                        elements: vec![Term::Atom(Atom::known("stop_tracer"))],
                        tail: Box::new(Term::Nil),
                    },
                    "the actions arg must be the encoded action list"
                );
                assert!(matches!(tail.as_ref(), Term::Nil));
            }
            other => panic!("expected list, got {other:?}"),
        }
    }

    /// `args_dismiss_anchor` wire shape: a proper one-element list whose
    /// sole element is the anchor pid. Mirrors `args_install_anchor_shape`
    /// so the wire-shape coverage is symmetric across the encoders.
    #[test]
    fn args_dismiss_anchor_shape() {
        let pid = Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1);
        let args = args_dismiss_anchor(&pid);
        match &args {
            Term::List { elements, tail } => {
                assert_eq!(elements.len(), 1);
                assert!(matches!(&elements[0], Term::Pid(p) if p == &pid));
                assert!(matches!(tail.as_ref(), Term::Nil));
            }
            other => panic!("expected one-element list, got {other:?}"),
        }
    }

    /// `args_cleanup_anchor` rejects an `action_count` that does not fit
    /// `i32`, the 32-bit integer this encoder emits on the wire. The
    /// peer's own guard is broader (any nonnegative integer), so the
    /// bound is local to this encoder, not a peer admission limit. A
    /// silent truncation would underflow or wrap to a tiny value,
    /// collapsing the scaled reply timeout.
    #[test]
    fn args_cleanup_anchor_rejects_action_count_overflow() {
        let pid = Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1);
        let too_big = (i32::MAX as usize) + 1;
        let err = args_cleanup_anchor(&pid, too_big).unwrap_err();
        assert_eq!(err.action_count, too_big);
    }

    /// A successful `args_cleanup_anchor` call preserves the supplied
    /// anchor pid and action count: a proper 2-list
    /// `[AnchorPid, ActionCount]` with the count as the wire integer.
    #[test]
    fn args_cleanup_anchor_preserves_pid_and_count() {
        let pid = Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1);
        let args = args_cleanup_anchor(&pid, 5).expect("5 fits i32");
        match &args {
            Term::List { elements, tail } => {
                assert_eq!(elements.len(), 2);
                assert!(matches!(&elements[0], Term::Pid(p) if p == &pid));
                assert_eq!(elements[1], Term::Integer(5));
                assert!(matches!(tail.as_ref(), Term::Nil));
            }
            other => panic!("expected 2-list, got {other:?}"),
        }
    }

    /// `AnchorError::ActionCountOverflow` is reachable via the `From`
    /// impl on `ActionCountOverflow` (the `?` propagation path in
    /// `Anchor::cleanup_now`). Exercising the conversion directly pins
    /// the variant routing without spinning up a full lifecycle.
    #[test]
    fn action_count_overflow_converts_into_anchor_error() {
        use crate::anchor::error::{ActionCountOverflow, AnchorError};
        let overflow = ActionCountOverflow {
            action_count: usize::MAX,
        };
        let err: AnchorError<std::io::Error> = overflow.into();
        match err {
            AnchorError::ActionCountOverflow(inner) => {
                assert_eq!(inner.action_count, usize::MAX);
            }
            other => panic!("expected AnchorError::ActionCountOverflow, got {other:?}"),
        }
    }
}
