//! Tests for `erlang:monitor_node/{2,3}`.
//!
//! `monitor_node/2` and `monitor_node/3` register per-process node-down
//! monitoring. Both arities are `wants_process = true` and are dispatched
//! through `ProcessBifTable`.
//!
//! OTP semantics (per `erts/emulator/beam/dist.c::monitor_node`, line 6481,
//! and `erts/preloaded/src/erlang.erl::dmonitor_node/3`, line 12546):
//!
//! - Always returns `true` regardless of connection state.
//! - `Flag = true` on a non-local atom: delivers `{nodedown, Node}` to the
//!   caller's mailbox immediately (non-connected -> nodedown).
//! - `Flag = true` on the local node: no message (self-monitoring is a no-op,
//!   OTP `dist.c:6561`).
//! - `Flag = false`: cancels subscription; no message queued.
//! - `allow_passive_connect` option is parsed and accepted; in DREAM's
//!   single-node model it has no additional effect (both the default
//!   async-connect and passive-connect paths result in nodedown delivery
//!   for non-local atoms).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::ProcessBifTable;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_term::{Pid, Repr, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_table() -> ProcessTable {
    ProcessTable::new(Arc::new(AtomTable::default()))
}

fn spawn_in(table: &mut ProcessTable) -> Pid {
    Pid::new(table.spawn(SpawnOpts::default()))
}

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::atom(a)
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn cons(head: Term, tail: Term) -> Term {
    Term(Repr::Cons(Box::new((head, tail))))
}

fn list_of(elems: &[Term]) -> Term {
    elems
        .iter()
        .rev()
        .cloned()
        .fold(nil(), |acc, e| cons(e, acc))
}

fn dispatch(
    bif_table: &ProcessBifTable,
    func: &str,
    arity: u32,
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, dreamvm_error::Exception> {
    let idx = bif_table
        .lookup("erlang", func, arity)
        .unwrap_or_else(|| panic!("BIF erlang:{func}/{arity} not found in ProcessBifTable"));
    bif_table
        .dispatch(idx, caller, args, table)
        .map(|br| match br {
            dreamvm_error::BifReturn::Term(t) => t,
            dreamvm_error::BifReturn::Trap(_) => {
                unreachable!(
                    "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
                )
            }
            dreamvm_error::BifReturn::ApplyFunCall { .. } => {
                unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
            }
        })
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/2
// ---------------------------------------------------------------------------

#[test]
fn monitor_node_2_true_on_unknown_node_returns_true() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let r = dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("true")],
        &mut pt,
    )
    .expect("must not raise");

    assert_eq!(r, atom_term("true"));
}

#[test]
fn monitor_node_2_true_on_unknown_node_delivers_nodedown() {
    // OTP: when Flag=true and the node is not connected (or does not exist),
    // `{nodedown, Node}` is delivered to the caller's mailbox.
    // `erts/preloaded/src/erlang.erl::dmonitor_node/3` (line 12546):
    //   `erlang:self() ! {nodedown, Node}, true`
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let caller_erl = caller.inner().clone();

    dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("true")],
        &mut pt,
    )
    .expect("must not raise");

    let messages = pt
        .get(&caller_erl)
        .expect("caller must exist")
        .mailbox
        .peek_all();
    assert_eq!(messages.len(), 1, "exactly one nodedown message expected");
    match &messages[0].0 {
        Repr::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("nodedown"), "tag must be nodedown");
            assert_eq!(elems[1], atom_term("ghost@nowhere"), "node must match");
        }
        other => panic!("expected {{nodedown, node}}, got {other:?}"),
    }
}

#[test]
fn monitor_node_2_false_returns_true_no_nodedown() {
    // Cancelling a subscription: returns true, no message queued.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let caller_erl = caller.inner().clone();

    let r = dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("false")],
        &mut pt,
    )
    .expect("must not raise");

    assert_eq!(r, atom_term("true"));
    let messages = pt
        .get(&caller_erl)
        .expect("caller must exist")
        .mailbox
        .peek_all();
    assert!(messages.is_empty(), "Flag=false must not queue a nodedown");
}

#[test]
fn monitor_node_2_local_node_no_nodedown() {
    // Monitoring the local node is a no-op (OTP dist.c:6561: dep ==
    // erts_this_dist_entry -> break without queuing anything).
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let caller_erl = caller.inner().clone();

    let local = Term::atom(pt.local_node().clone());
    let r = dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[local, atom_term("true")],
        &mut pt,
    )
    .expect("must not raise");

    assert_eq!(r, atom_term("true"));
    let messages = pt
        .get(&caller_erl)
        .expect("caller must exist")
        .mailbox
        .peek_all();
    assert!(
        messages.is_empty(),
        "monitoring local node must not queue nodedown"
    );
}

#[test]
fn monitor_node_2_non_atom_node_is_badarg() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[Term::from(42i64), atom_term("true")],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn monitor_node_2_non_boolean_flag_is_badarg() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[atom_term("node@host"), atom_term("yes")],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/3
// ---------------------------------------------------------------------------

#[test]
fn monitor_node_3_allow_passive_connect_on_unknown_node_returns_true() {
    // With `allow_passive_connect`, a non-existent node: returns true.
    // OTP: `monitor_node/3` with `allow_passive_connect` falls back to
    // `dmonitor_node/3` which sends `{nodedown, Node}` and returns true
    // when passive connect fails (`erlang.erl:12554-12555`).
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let opts = list_of(&[atom_term("allow_passive_connect")]);
    let r = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("true"), opts],
        &mut pt,
    )
    .expect("must not raise");

    assert_eq!(r, atom_term("true"));
}

#[test]
fn monitor_node_3_allow_passive_connect_on_unknown_node_delivers_nodedown() {
    // With `allow_passive_connect`, a non-existent node also delivers nodedown.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let caller_erl = caller.inner().clone();

    let opts = list_of(&[atom_term("allow_passive_connect")]);
    dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("true"), opts],
        &mut pt,
    )
    .expect("must not raise");

    let messages = pt
        .get(&caller_erl)
        .expect("caller must exist")
        .mailbox
        .peek_all();
    assert_eq!(messages.len(), 1, "exactly one nodedown message expected");
    match &messages[0].0 {
        Repr::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("nodedown"), "tag must be nodedown");
            assert_eq!(elems[1], atom_term("ghost@nowhere"), "node must match");
        }
        other => panic!("expected {{nodedown, node}}, got {other:?}"),
    }
}

#[test]
fn monitor_node_3_empty_options_returns_true() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let r = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("node@host"), atom_term("false"), nil()],
        &mut pt,
    )
    .expect("must not raise");

    assert_eq!(r, atom_term("true"));
}

#[test]
fn monitor_node_3_unknown_option_is_badarg() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let opts = list_of(&[atom_term("unknown_opt")]);
    let err = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("node@host"), atom_term("true"), opts],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn monitor_node_3_non_atom_option_is_badarg() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let opts = cons(Term::from(99i64), nil());
    let err = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("node@host"), atom_term("true"), opts],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn monitor_node_3_improper_list_options_is_badarg() {
    // Improper list: [allow_passive_connect | not_nil]
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let opts = Term(Repr::Cons(Box::new((
        atom_term("allow_passive_connect"),
        Term::from(0i64),
    ))));
    let err = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("node@host"), atom_term("true"), opts],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn monitor_node_3_non_atom_node_is_badarg() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[Term::from(1i64), atom_term("true"), nil()],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn monitor_node_3_non_boolean_flag_is_badarg() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("node@host"), atom_term("maybe"), nil()],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.class, dreamvm_error::Class::Error);
}
