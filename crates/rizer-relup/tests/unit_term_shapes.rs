//! Unit tests: hand-constructed `Term` values for every low-level instruction variant.
//!
//! Each test constructs a minimal top-level relup term containing the
//! instruction under test and asserts the produced `LowLevelInstruction` shape.
//! Covers all 14 low-level instruction variants.

use rizer_etf::Term;
use rizer_relup::{
    CodeChangeMode, LoadLowInstruction, LowLevelInstruction, PurgeKind, RemoveLowInstruction,
    SuspendTarget, SuspendTimeout, SyncNodesSource, from_term,
};
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn sym(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.bytes().map(Term::SmallInteger).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn proper_list(items: Vec<Term>) -> Term {
    if items.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: items,
            tail: Box::new(Term::Nil),
        }
    }
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

/// Build a minimal 3-tuple relup term with a single upgrade instruction.
/// Entry shape: {UpFromVsn, Descr, Instructions} -- 3-tuple, not 2-tuple.
fn relup_with_upgrade(instr: Term) -> Term {
    tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![
            charlist("0.9"),
            atom("[]"), // Descr: opaque atom, any term
            proper_list(vec![instr]),
        ])]),
        Term::Nil,
    ])
}

fn first_upgrade(term: &Term) -> LowLevelInstruction {
    let relup = from_term(term).expect("parse failed");
    relup.upgrades[0].instructions[0].clone()
}

// ---------------------------------------------------------------------------
// Bare-atom instructions
// ---------------------------------------------------------------------------

#[test]
fn test_point_of_no_return() {
    let t = relup_with_upgrade(atom("point_of_no_return"));
    assert_eq!(first_upgrade(&t), LowLevelInstruction::PointOfNoReturn);
}

#[test]
fn test_restart_new_emulator() {
    let t = relup_with_upgrade(atom("restart_new_emulator"));
    assert_eq!(first_upgrade(&t), LowLevelInstruction::RestartNewEmulator);
}

#[test]
fn test_restart_emulator() {
    let t = relup_with_upgrade(atom("restart_emulator"));
    assert_eq!(first_upgrade(&t), LowLevelInstruction::RestartEmulator);
}

// ---------------------------------------------------------------------------
// load_object_code
// ---------------------------------------------------------------------------

#[test]
fn test_load_object_code() {
    let t = relup_with_upgrade(tuple(vec![
        atom("load_object_code"),
        tuple(vec![
            atom("myapp"),
            charlist("1.0"),
            proper_list(vec![atom("mod_a"), atom("mod_b")]),
        ]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::LoadObjectCode {
            application: sym("myapp"),
            vsn: rizer_relup::Version("1.0".to_string()),
            modules: vec![sym("mod_a"), sym("mod_b")],
        }
    );
}

// ---------------------------------------------------------------------------
// load / remove (low-level)
// ---------------------------------------------------------------------------

#[test]
fn test_load_brutal_purge() {
    let t = relup_with_upgrade(tuple(vec![
        atom("load"),
        tuple(vec![
            atom("mod_a"),
            atom("brutal_purge"),
            atom("brutal_purge"),
        ]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Load(LoadLowInstruction {
            module: sym("mod_a"),
            pre_purge: PurgeKind::BrutalPurge,
            post_purge: PurgeKind::BrutalPurge,
        })
    );
}

#[test]
fn test_load_soft_purge() {
    let t = relup_with_upgrade(tuple(vec![
        atom("load"),
        tuple(vec![atom("mod_b"), atom("soft_purge"), atom("soft_purge")]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Load(LoadLowInstruction {
            module: sym("mod_b"),
            pre_purge: PurgeKind::SoftPurge,
            post_purge: PurgeKind::SoftPurge,
        })
    );
}

#[test]
fn test_remove() {
    let t = relup_with_upgrade(tuple(vec![
        atom("remove"),
        tuple(vec![
            atom("old_mod"),
            atom("brutal_purge"),
            atom("brutal_purge"),
        ]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Remove(RemoveLowInstruction {
            module: sym("old_mod"),
            pre_purge: PurgeKind::BrutalPurge,
            post_purge: PurgeKind::BrutalPurge,
        })
    );
}

// ---------------------------------------------------------------------------
// purge
// ---------------------------------------------------------------------------

#[test]
fn test_purge() {
    let t = relup_with_upgrade(tuple(vec![
        atom("purge"),
        proper_list(vec![atom("old_mod")]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Purge(vec![sym("old_mod")])
    );
}

#[test]
fn test_purge_empty() {
    let t = relup_with_upgrade(tuple(vec![atom("purge"), Term::Nil]));
    assert_eq!(first_upgrade(&t), LowLevelInstruction::Purge(vec![]));
}

// ---------------------------------------------------------------------------
// suspend
// ---------------------------------------------------------------------------

#[test]
fn test_suspend_bare_modules() {
    let t = relup_with_upgrade(tuple(vec![
        atom("suspend"),
        proper_list(vec![atom("mod_a"), atom("mod_b")]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Suspend(vec![
            SuspendTarget::Module(sym("mod_a")),
            SuspendTarget::Module(sym("mod_b")),
        ])
    );
}

#[test]
fn test_suspend_with_timeout() {
    let t = relup_with_upgrade(tuple(vec![
        atom("suspend"),
        proper_list(vec![
            atom("mod_a"),
            tuple(vec![atom("mod_b"), Term::Integer(5000)]),
            tuple(vec![atom("mod_c"), atom("infinity")]),
            tuple(vec![atom("mod_d"), atom("default")]),
        ]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Suspend(vec![
            SuspendTarget::Module(sym("mod_a")),
            SuspendTarget::WithTimeout {
                module: sym("mod_b"),
                timeout: SuspendTimeout::Millis(std::num::NonZeroU64::new(5000).unwrap()),
            },
            SuspendTarget::WithTimeout {
                module: sym("mod_c"),
                timeout: SuspendTimeout::Infinity,
            },
            SuspendTarget::WithTimeout {
                module: sym("mod_d"),
                timeout: SuspendTimeout::Default,
            },
        ])
    );
}

#[test]
fn test_suspend_zero_timeout_rejected() {
    // OTP's systools_rc.erl:905 validates `is_integer(Int), Int > 0`.
    // Zero is not a valid timeout in the appup/relup spec even though
    // gen.erl's runtime suspend guard accepts >= 0.
    use rizer_relup::RelupError;
    let t = relup_with_upgrade(tuple(vec![
        atom("suspend"),
        proper_list(vec![tuple(vec![atom("mymod"), Term::SmallInteger(0)])]),
    ]));
    let err = from_term(&t).unwrap_err();
    assert!(
        matches!(
            err,
            RelupError::BadInstructionField {
                field: "timeout",
                ..
            }
        ),
        "expected BadInstructionField timeout for zero, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// resume / stop / start
// ---------------------------------------------------------------------------

#[test]
fn test_resume() {
    let t = relup_with_upgrade(tuple(vec![
        atom("resume"),
        proper_list(vec![atom("mod_a"), atom("mod_b")]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Resume(vec![sym("mod_a"), sym("mod_b")])
    );
}

#[test]
fn test_stop() {
    let t = relup_with_upgrade(tuple(vec![
        atom("stop"),
        proper_list(vec![atom("obsolete_proc")]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Stop(vec![sym("obsolete_proc")])
    );
}

#[test]
fn test_start() {
    let t = relup_with_upgrade(tuple(vec![
        atom("start"),
        proper_list(vec![atom("new_proc")]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Start(vec![sym("new_proc")])
    );
}

// ---------------------------------------------------------------------------
// code_change
// ---------------------------------------------------------------------------

#[test]
fn test_code_change_default_mode() {
    // {code_change, [{Mod, Extra}]} -- mode defaults to up
    let t = relup_with_upgrade(tuple(vec![
        atom("code_change"),
        proper_list(vec![tuple(vec![atom("mod_a"), atom("state_v2")])]),
    ]));
    let instr = first_upgrade(&t);
    assert_eq!(
        instr,
        LowLevelInstruction::CodeChange {
            mode: CodeChangeMode::Up,
            targets: vec![(sym("mod_a"), atom("state_v2"))],
        }
    );
}

#[test]
fn test_code_change_explicit_up() {
    let t = relup_with_upgrade(tuple(vec![
        atom("code_change"),
        atom("up"),
        proper_list(vec![tuple(vec![atom("mod_b"), atom("new_state")])]),
    ]));
    let instr = first_upgrade(&t);
    assert_eq!(
        instr,
        LowLevelInstruction::CodeChange {
            mode: CodeChangeMode::Up,
            targets: vec![(sym("mod_b"), atom("new_state"))],
        }
    );
}

#[test]
fn test_code_change_down() {
    let t = relup_with_upgrade(tuple(vec![
        atom("code_change"),
        atom("down"),
        proper_list(vec![tuple(vec![atom("mod_c"), atom("old_state")])]),
    ]));
    let instr = first_upgrade(&t);
    assert_eq!(
        instr,
        LowLevelInstruction::CodeChange {
            mode: CodeChangeMode::Down,
            targets: vec![(sym("mod_c"), atom("old_state"))],
        }
    );
}

// ---------------------------------------------------------------------------
// sync_nodes
// ---------------------------------------------------------------------------

#[test]
fn test_sync_nodes_explicit() {
    let t = relup_with_upgrade(tuple(vec![
        atom("sync_nodes"),
        atom("sync_id_1"),
        proper_list(vec![atom("node_a"), atom("node_b")]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::SyncNodes {
            id: atom("sync_id_1"),
            nodes: SyncNodesSource::Explicit(vec![sym("node_a"), sym("node_b")]),
        }
    );
}

#[test]
fn test_sync_nodes_mfa() {
    let t = relup_with_upgrade(tuple(vec![
        atom("sync_nodes"),
        atom("sync_id_2"),
        tuple(vec![
            atom("my_mod"),
            atom("get_nodes"),
            proper_list(vec![atom("arg1")]),
        ]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::SyncNodes {
            id: atom("sync_id_2"),
            nodes: SyncNodesSource::Mfa {
                module: sym("my_mod"),
                function: sym("get_nodes"),
                args: vec![atom("arg1")],
            },
        }
    );
}

// ---------------------------------------------------------------------------
// apply
// ---------------------------------------------------------------------------

#[test]
fn test_apply() {
    let t = relup_with_upgrade(tuple(vec![
        atom("apply"),
        tuple(vec![
            atom("my_mod"),
            atom("my_migration"),
            proper_list(vec![atom("arg1"), atom("arg2")]),
        ]),
    ]));
    assert_eq!(
        first_upgrade(&t),
        LowLevelInstruction::Apply {
            module: sym("my_mod"),
            function: sym("my_migration"),
            args: vec![atom("arg1"), atom("arg2")],
        }
    );
}

// ---------------------------------------------------------------------------
// Three-tuple script entry: verify Descr is carried through
// ---------------------------------------------------------------------------

#[test]
fn test_descr_is_opaque() {
    // Descr can be any term -- verify it is preserved unchanged.
    let descr_term = tuple(vec![atom("description"), charlist("hot upgrade")]);
    let t = tuple(vec![
        charlist("1.0"),
        proper_list(vec![tuple(vec![
            charlist("0.9"),
            descr_term.clone(),
            proper_list(vec![atom("restart_new_emulator")]),
        ])]),
        Term::Nil,
    ]);
    let relup = from_term(&t).expect("parse failed");
    assert_eq!(relup.upgrades[0].descr, descr_term);
}
