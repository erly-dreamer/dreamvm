//! Argument encoders for `rizer_companion` RPC calls.
//!
//! Each function builds the `args` [`Term`] for one of the five companion
//! RPCs. The wire shapes are documented in `docs/crates/rizer-anchor.md`
//! (Wire-shape protocol section).

use rizer_etf::Term;
use rizer_symbols::{Atom, NodeName, Pid};

use crate::error::ActionCountOverflow;
use crate::types::CleanupAction;

// ---------------------------------------------------------------------------
// Action encoding
// ---------------------------------------------------------------------------

/// Encode one [`CleanupAction`] into its companion wire shape.
///
/// - `UncoverModule(m)` -> `{uncover, m}`
/// - `StopTracer` -> `stop_tracer`
/// - `UnregisterName(n)` -> `{unregister_name, n}`
/// - `DeleteEtsTable(t)` -> `{delete_ets, t}`
/// - `Apply { module, function, args }` -> `{apply, module, function, args_list}`
fn encode_action(action: CleanupAction) -> Term {
    match action {
        CleanupAction::UncoverModule(m) => Term::Tuple(vec![atom("uncover"), Term::Atom(m)]),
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

/// Build the `args` term for `rizer_companion:version/0`.
///
/// `version/0` takes no arguments; the args term is an empty list (`[]`).
pub fn args_version() -> Term {
    Term::Nil
}

/// Build the `args` term for `code:load_binary/3`.
///
/// `code:load_binary(Module, Filename, Binary)` where Module is the atom
/// `rizer_companion`, Filename is a charlist `"rizer_companion.beam"` (OTP
/// `code:load_binary/3` expects `file:filename()` = `string()`, not a binary),
/// and Binary is the raw `.beam` bytes.
pub fn args_load_binary(bytes: &'static [u8]) -> Term {
    let module = atom("rizer_companion");
    let filename = charlist("rizer_companion.beam");
    let binary = Term::Binary(bytes.to_vec());
    proper_list(vec![module, filename, binary])
}

/// Build the `args` term for `erlang:system_info(otp_release)`.
pub fn args_system_info_otp_release() -> Term {
    proper_list(vec![atom("otp_release")])
}

/// Build the `args` term for `rizer_companion:install_anchor/2`.
///
/// `install_anchor(LocalNodeName, Actions)`.
pub fn args_install_anchor(local_node: &NodeName, actions: Vec<CleanupAction>) -> Term {
    let node_atom = node_name_atom(local_node);
    let actions_list = encode_actions(actions);
    proper_list(vec![node_atom, actions_list])
}

/// Build the `args` term for `rizer_companion:update_anchor/2`.
///
/// `update_anchor(AnchorPid, NewActions)`.
pub fn args_update_anchor(anchor_pid: &Pid, actions: Vec<CleanupAction>) -> Term {
    let actions_list = encode_actions(actions);
    proper_list(vec![Term::Pid(anchor_pid.clone()), actions_list])
}

/// Build the `args` term for `rizer_companion:ping_anchor/1`.
///
/// `ping_anchor(AnchorPid)`.
pub fn args_ping_anchor(anchor_pid: &Pid) -> Term {
    proper_list(vec![Term::Pid(anchor_pid.clone())])
}

/// Build the `args` term for `rizer_companion:cleanup_anchor/2`.
///
/// `cleanup_anchor(AnchorPid, ActionCount)`.
///
/// `action_count` is the number of cleanup actions registered at the
/// time of the call. The companion uses this to compute a scaled reply
/// timeout (`reply_timeout_for(ActionCount)`) so that large action lists
/// do not false-timeout while the peer is still running cleanup.
///
/// Returns [`ActionCountOverflow`] if `action_count` does not fit in
/// `i32` (the wire width the companion expects). In practice
/// unreachable -- registered action counts are small -- but the guard
/// is the documentation: silent truncation would either underflow or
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

/// Build the `args` term for `rizer_companion:dismiss_anchor/1`.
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

fn node_name_atom(node: &NodeName) -> Term {
    Term::Atom(Atom::from_utf8(node.as_str().as_bytes()).expect("node name fits OTP atom cap"))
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

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    #[test]
    fn encode_uncover_module() {
        let action = CleanupAction::UncoverModule(known_atom("my_module"));
        let term = encode_action(action);
        match term {
            Term::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "uncover"));
                assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "my_module"));
            }
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    #[test]
    fn encode_stop_tracer() {
        let action = CleanupAction::StopTracer;
        let term = encode_action(action);
        assert!(matches!(&term, Term::Atom(a) if a.as_str() == "stop_tracer"));
    }

    #[test]
    fn encode_unregister_name() {
        let action = CleanupAction::UnregisterName(known_atom("my_server"));
        let term = encode_action(action);
        match term {
            Term::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "unregister_name"));
                assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "my_server"));
            }
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    #[test]
    fn encode_delete_ets_table() {
        let action = CleanupAction::DeleteEtsTable(known_atom("my_table"));
        let term = encode_action(action);
        match term {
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
            module: known_atom("mymod"),
            function: known_atom("myfun"),
            args: vec![Term::SmallInteger(42)],
        };
        let term = encode_action(action);
        match term {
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
        let node = NodeName::parse("rizer@127.0.0.1").unwrap();
        let actions = vec![CleanupAction::StopTracer];
        let args = args_install_anchor(&node, actions);
        match args {
            Term::List { elements, tail } => {
                assert_eq!(elements.len(), 2);
                assert!(matches!(elements[0], Term::Atom(_)));
                assert!(matches!(*tail, Term::Nil));
            }
            other => panic!("expected list, got {other:?}"),
        }
    }
}
