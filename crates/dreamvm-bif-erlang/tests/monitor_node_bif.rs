//! Tests for `erlang:monitor_node/{2,3}`.
//!
//! `monitor_node/2` and `monitor_node/3` register per-process node-down
//! monitoring. Both arities are `wants_process = true` and are dispatched
//! through `ProcessBifTable`.
//!
//! OTP semantics (per `erts/emulator/beam/dist.c::monitor_node`, line 6481,
//! and `erts/preloaded/src/erlang.erl::dmonitor_node/3`, line 12546),
//! differentially verified against OTP 29.0.5:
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
//! The real caller runs in a default non-distributed Harness VM. It observes
//! its own mailbox after the selected call, so remote forms assert `notalive`
//! and absence of a queued node-down message.

use dreamvm_test_harness::Harness;
use erly_etf::Term;
use erly_symbols::Atom;

fn atom_term(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}
fn nil() -> Term {
    Term::Nil
}
fn cons(head: Term, tail: Term) -> Term {
    Term::List {
        elements: vec![head],
        tail: Box::new(tail),
    }
}
fn list_of(elements: &[Term]) -> Term {
    Term::List {
        elements: elements.to_vec(),
        tail: Box::new(nil()),
    }
}

fn dispatch(function: &str, arity: u32, args: &[Term]) -> Result<Term, (Term, Term)> {
    assert_eq!(args.len(), arity as usize);
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real observe wrapper");
    let value = harness
        .call(
            "fun_call_test",
            "apply_observe",
            &[
                Term::Export(erly_etf::Export {
                    module: Atom::known("erlang"),
                    function: function.parse().expect("function atom"),
                    arity: arity as u8,
                }),
                list_of(args),
            ],
        )
        .expect_ok();
    let value = dreamvm_etf::owned_to_etf(value).expect("project observed call");
    let Term::Tuple(ref fields) = value else {
        panic!("invalid observation result");
    };
    assert_eq!(fields.len(), 2);
    assert!(
        matches!(&fields[1], Term::Nil)
            || matches!(&fields[1], Term::List { elements, .. } if elements.is_empty()),
        "monitor_node must not queue a message: {:?}",
        fields[1]
    );
    let Term::Tuple(outcome) = &fields[0] else {
        panic!("invalid outcome");
    };
    match outcome.as_slice() {
        [Term::Atom(tag), value] if tag.as_str() == "return" => Ok(value.clone()),
        [Term::Atom(tag), class, reason] if tag.as_str() == "raise" => {
            Err((class.clone(), reason.clone()))
        }
        _ => panic!("invalid observed outcome"),
    }
}
fn assert_notalive(err: (Term, Term)) {
    assert_eq!(err.0, atom_term("error"));
    assert_eq!(err.1, atom_term("notalive"));
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/2
// ---------------------------------------------------------------------------

#[test]
fn monitor_node_2_true_on_remote_node_non_distributed_is_notalive() {
    // Non-distributed node: monitoring a remote node raises `error:notalive`
    // (OTP `erts_dsig_prepare` NOT_ALIVE arm), NOT `true` + a nodedown.

    let err = dispatch(
        "monitor_node",
        2,
        &[atom_term("ghost@nowhere"), atom_term("true")],
    )
    .unwrap_err();
    assert_notalive(err);
}

#[test]
fn monitor_node_2_remote_node_non_distributed_queues_no_message() {
    // The `notalive` raise queues nothing in the caller's mailbox.

    let _ = dispatch(
        "monitor_node",
        2,
        &[atom_term("ghost@nowhere"), atom_term("true")],
    )
    .unwrap_err();
}

#[test]
fn monitor_node_2_false_on_remote_node_non_distributed_is_notalive() {
    // The `false` flag also raises notalive for a remote node (the NOT_ALIVE
    // gate runs before the flag is consulted).

    let err = dispatch(
        "monitor_node",
        2,
        &[atom_term("ghost@nowhere"), atom_term("false")],
    )
    .unwrap_err();
    assert_notalive(err);
}

#[test]
fn monitor_node_2_local_node_no_nodedown() {
    // Monitoring the local node is a no-op (OTP dist.c:6561: dep ==
    // erts_this_dist_entry -> break without queuing anything).

    let local = atom_term("nonode@nohost");
    let r = dispatch("monitor_node", 2, &[local, atom_term("true")]).expect("must not raise");

    assert_eq!(r, atom_term("true"));
}

#[test]
fn monitor_node_2_non_atom_node_is_badarg() {
    let err = dispatch(
        "monitor_node",
        2,
        &[Term::SmallInteger(42), atom_term("true")],
    )
    .unwrap_err();
    assert_eq!(err.0, atom_term("error"));
}

#[test]
fn monitor_node_2_non_boolean_flag_is_badarg() {
    let err = dispatch(
        "monitor_node",
        2,
        &[atom_term("node@host"), atom_term("yes")],
    )
    .unwrap_err();
    assert_eq!(err.0, atom_term("error"));
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/3
// ---------------------------------------------------------------------------

#[test]
fn monitor_node_3_allow_passive_connect_on_remote_non_distributed_is_notalive() {
    // The `allow_passive_connect` option does not bypass the NOT_ALIVE gate: a
    // remote node on a non-distributed VM still raises `error:notalive`.

    let opts = list_of(&[atom_term("allow_passive_connect")]);
    let err = dispatch(
        "monitor_node",
        3,
        &[atom_term("ghost@nowhere"), atom_term("true"), opts],
    )
    .unwrap_err();
    assert_notalive(err);
}

#[test]
fn monitor_node_3_remote_non_distributed_queues_no_message() {
    // The notalive raise queues nothing in the caller's mailbox.

    let opts = list_of(&[atom_term("allow_passive_connect")]);
    let _ = dispatch(
        "monitor_node",
        3,
        &[atom_term("ghost@nowhere"), atom_term("true"), opts],
    )
    .unwrap_err();
}

#[test]
fn monitor_node_3_remote_empty_options_non_distributed_is_notalive() {
    let err = dispatch(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("false"), nil()],
    )
    .unwrap_err();
    assert_notalive(err);
}

#[test]
fn monitor_node_3_unknown_option_is_badarg() {
    let opts = list_of(&[atom_term("unknown_opt")]);
    let err = dispatch(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("true"), opts],
    )
    .unwrap_err();
    assert_eq!(err.0, atom_term("error"));
}

#[test]
fn monitor_node_3_non_atom_option_is_badarg() {
    let opts = cons(Term::SmallInteger(99), nil());
    let err = dispatch(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("true"), opts],
    )
    .unwrap_err();
    assert_eq!(err.0, atom_term("error"));
}

#[test]
fn monitor_node_3_improper_list_options_is_badarg() {
    // Improper list: [allow_passive_connect | not_nil]

    let opts = cons(atom_term("allow_passive_connect"), Term::SmallInteger(0));
    let err = dispatch(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("true"), opts],
    )
    .unwrap_err();
    assert_eq!(err.0, atom_term("error"));
}

#[test]
fn monitor_node_3_non_atom_node_is_badarg() {
    let err = dispatch(
        "monitor_node",
        3,
        &[Term::SmallInteger(1), atom_term("true"), nil()],
    )
    .unwrap_err();
    assert_eq!(err.0, atom_term("error"));
}

#[test]
fn monitor_node_3_non_boolean_flag_is_badarg() {
    let err = dispatch(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("maybe"), nil()],
    )
    .unwrap_err();
    assert_eq!(err.0, atom_term("error"));
}
