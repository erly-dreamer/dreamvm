//! Tests for `erlang:monitor_node/{2,3}`.
//!
//! `monitor_node/2` and `monitor_node/3` register per-process node-down
//! monitoring. Both arities are `wants_process = true` and are dispatched
//! through `ProcessBifTable`.
//!
//! OTP semantics (per `erts/emulator/beam/dist.c::monitor_node`, line 6481,
//! and `erts/preloaded/src/erlang.erl::dmonitor_node/3`, line 12546),
//! differentially verified against OTP 29.0.1:
//!
//! - On a **non-distributed** node (`is_alive() == false`), monitoring a
//!   *remote* atom raises `error:notalive` -- `erts_dsig_prepare`'s NOT_ALIVE
//!   arm (`dist.c:6517`), for BOTH the `true` and `false` flag. It does NOT
//!   return `true` + a synchronous `{nodedown, Node}` (the OTP doc that this
//!   test header previously paraphrased was wrong on this point; the escript
//!   oracle in `dreamvm-cli/tests/dream_dist_bif_diff.rs` pins it).
//! - `Flag = true` on the local node (incl. the `nonode@nohost` sentinel): no
//!   message, returns `true` -- self-monitoring is a no-op (OTP `dist.c:6561`).
//! - On a **distributed** node a non-connected remote atom returns `true` and
//!   delivers `{nodedown, Node}` (the `dmonitor_node/3` `self() ! {nodedown,
//!   Node}` path). That live path is covered by `dreamvm-node`'s
//!   `nodedown_fanout` cluster test; this BIF-level suite covers the
//!   non-distributed contract + the argument validation.
//! - `allow_passive_connect` option is parsed and accepted (it is only an
//!   option-validation surface here).
//!
//! The unit tests below use a default `ProcessTable` (a non-distributed node:
//! `is_alive()` is `false`), so the remote-node forms assert `notalive`.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::ProcessBifTable;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_term::{Pid, ReprView, Term};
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
    Term::nil()
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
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

/// Assert an `Exception` is `error:notalive`.
fn assert_notalive(err: dreamvm_error::Exception) {
    assert_eq!(
        err.class,
        dreamvm_error::Class::Error,
        "class must be error"
    );
    match err.value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "notalive",
            "reason must be the `notalive` atom"
        ),
        other => panic!("expected error:notalive, got reason {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/2
// ---------------------------------------------------------------------------

#[test]
fn monitor_node_2_true_on_remote_node_non_distributed_is_notalive() {
    // Non-distributed node: monitoring a remote node raises `error:notalive`
    // (OTP `erts_dsig_prepare` NOT_ALIVE arm), NOT `true` + a nodedown.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("true")],
        &mut pt,
    )
    .unwrap_err();
    assert_notalive(err);
}

#[test]
fn monitor_node_2_remote_node_non_distributed_queues_no_message() {
    // The `notalive` raise queues nothing in the caller's mailbox.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let caller_erl = caller.inner().clone();

    let _ = dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("true")],
        &mut pt,
    )
    .unwrap_err();

    let messages = pt
        .get(&caller_erl)
        .expect("caller must exist")
        .mailbox
        .peek_all();
    assert!(
        messages.is_empty(),
        "a notalive raise must not queue a nodedown"
    );
}

#[test]
fn monitor_node_2_false_on_remote_node_non_distributed_is_notalive() {
    // The `false` flag also raises notalive for a remote node (the NOT_ALIVE
    // gate runs before the flag is consulted).
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "monitor_node",
        2,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("false")],
        &mut pt,
    )
    .unwrap_err();
    assert_notalive(err);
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
fn monitor_node_3_allow_passive_connect_on_remote_non_distributed_is_notalive() {
    // The `allow_passive_connect` option does not bypass the NOT_ALIVE gate: a
    // remote node on a non-distributed VM still raises `error:notalive`.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let opts = list_of(&[atom_term("allow_passive_connect")]);
    let err = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("true"), opts],
        &mut pt,
    )
    .unwrap_err();
    assert_notalive(err);
}

#[test]
fn monitor_node_3_remote_non_distributed_queues_no_message() {
    // The notalive raise queues nothing in the caller's mailbox.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let caller_erl = caller.inner().clone();

    let opts = list_of(&[atom_term("allow_passive_connect")]);
    let _ = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("ghost@nowhere"), atom_term("true"), opts],
        &mut pt,
    )
    .unwrap_err();

    let messages = pt
        .get(&caller_erl)
        .expect("caller must exist")
        .mailbox
        .peek_all();
    assert!(
        messages.is_empty(),
        "a notalive raise must not queue a nodedown"
    );
}

#[test]
fn monitor_node_3_remote_empty_options_non_distributed_is_notalive() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "monitor_node",
        3,
        &caller,
        &[atom_term("node@host"), atom_term("false"), nil()],
        &mut pt,
    )
    .unwrap_err();
    assert_notalive(err);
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

    let opts = Term::cons(atom_term("allow_passive_connect"), Term::from(0i64));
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
