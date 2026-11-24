//! Property tests: `from_term(to_term(instr)) == Ok(original)`.
//!
//! For every `LowLevelInstruction` variant, generate a random instance,
//! convert it to the `Term` the parser would consume, wrap it in a minimal
//! relup (3-tuple-per-entry shape), parse back through `from_term`, and
//! assert structural equality with the original.
//!
//! The relup context differs from appup: script entries are 3-tuples
//! (Vsn, Descr, Instructions) and versions are always string() -- no regex.

use erly_etf::Term;
use erly_release::relup::{
    CodeChangeMode, LoadLowInstruction, LowLevelInstruction, PurgeKind, RemoveLowInstruction,
    SuspendTarget, SuspendTimeout, SyncNodesSource, Version, from_term,
    print_low_level_instruction,
};
use erly_symbols::Atom;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Term builders (mirrors parse.rs logic in reverse)
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn charlist_term(s: &str) -> Term {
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

fn proper_list_term(items: Vec<Term>) -> Term {
    if items.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: items,
            tail: Box::new(Term::Nil),
        }
    }
}

fn atom_list_term(atoms: &[Atom]) -> Term {
    proper_list_term(atoms.iter().map(|a| Term::Atom(a.clone())).collect())
}

fn purge_kind_term(pk: PurgeKind) -> Term {
    match pk {
        PurgeKind::BrutalPurge => atom_term("brutal_purge"),
        PurgeKind::SoftPurge => atom_term("soft_purge"),
    }
}

fn suspend_timeout_term(t: &SuspendTimeout) -> Term {
    match t {
        SuspendTimeout::Default => atom_term("default"),
        SuspendTimeout::Infinity => atom_term("infinity"),
        SuspendTimeout::Millis(ms) => {
            let v = ms.get();
            if v <= 255 {
                Term::SmallInteger(v as u8)
            } else if v <= i32::MAX as u64 {
                Term::Integer(v as i32)
            } else {
                let mut digits = Vec::new();
                let mut rem = v;
                while rem > 0 {
                    digits.push((rem & 0xFF) as u8);
                    rem >>= 8;
                }
                Term::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Positive,
                    digits,
                })
            }
        }
    }
}

/// Convert a `LowLevelInstruction` back to the `Term` the parser would have
/// consumed. This is the inverse of `parse_instruction` in parse.rs.
fn instruction_to_term(instr: &LowLevelInstruction) -> Term {
    match instr {
        LowLevelInstruction::PointOfNoReturn => atom_term("point_of_no_return"),
        LowLevelInstruction::RestartNewEmulator => atom_term("restart_new_emulator"),
        LowLevelInstruction::RestartEmulator => atom_term("restart_emulator"),

        LowLevelInstruction::LoadObjectCode {
            application,
            vsn,
            modules,
        } => Term::Tuple(vec![
            atom_term("load_object_code"),
            Term::Tuple(vec![
                Term::Atom(application.clone()),
                charlist_term(&vsn.0),
                atom_list_term(modules),
            ]),
        ]),
        LowLevelInstruction::Load(l) => Term::Tuple(vec![
            atom_term("load"),
            Term::Tuple(vec![
                Term::Atom(l.module.clone()),
                purge_kind_term(l.pre_purge),
                purge_kind_term(l.post_purge),
            ]),
        ]),
        LowLevelInstruction::Remove(r) => Term::Tuple(vec![
            atom_term("remove"),
            Term::Tuple(vec![
                Term::Atom(r.module.clone()),
                purge_kind_term(r.pre_purge),
                purge_kind_term(r.post_purge),
            ]),
        ]),
        LowLevelInstruction::Purge(mods) => {
            Term::Tuple(vec![atom_term("purge"), atom_list_term(mods)])
        }
        LowLevelInstruction::Suspend(targets) => {
            let target_terms = targets
                .iter()
                .map(|t| match t {
                    SuspendTarget::Module(m) => Term::Atom(m.clone()),
                    SuspendTarget::WithTimeout { module, timeout } => Term::Tuple(vec![
                        Term::Atom(module.clone()),
                        suspend_timeout_term(timeout),
                    ]),
                })
                .collect();
            Term::Tuple(vec![atom_term("suspend"), proper_list_term(target_terms)])
        }
        LowLevelInstruction::Resume(mods) => {
            Term::Tuple(vec![atom_term("resume"), atom_list_term(mods)])
        }
        LowLevelInstruction::CodeChange { mode, targets } => {
            let target_terms = targets
                .iter()
                .map(|(m, e)| Term::Tuple(vec![Term::Atom(m.clone()), e.clone()]))
                .collect();
            // Mode `Up` is the documented default; emit the 2-tuple form for
            // it so the parser exercises both shapes through proptest.
            // Mode `Down` requires the explicit 3-tuple form.
            match mode {
                CodeChangeMode::Up => Term::Tuple(vec![
                    atom_term("code_change"),
                    proper_list_term(target_terms),
                ]),
                CodeChangeMode::Down => Term::Tuple(vec![
                    atom_term("code_change"),
                    atom_term("down"),
                    proper_list_term(target_terms),
                ]),
            }
        }
        LowLevelInstruction::Stop(mods) => {
            Term::Tuple(vec![atom_term("stop"), atom_list_term(mods)])
        }
        LowLevelInstruction::Start(mods) => {
            Term::Tuple(vec![atom_term("start"), atom_list_term(mods)])
        }
        LowLevelInstruction::SyncNodes { id, nodes } => {
            let nodes_term = match nodes {
                SyncNodesSource::Explicit(list) => atom_list_term(list),
                SyncNodesSource::Mfa {
                    module,
                    function,
                    args,
                } => Term::Tuple(vec![
                    Term::Atom(module.clone()),
                    Term::Atom(function.clone()),
                    proper_list_term(args.clone()),
                ]),
            };
            Term::Tuple(vec![atom_term("sync_nodes"), id.clone(), nodes_term])
        }
        LowLevelInstruction::Apply {
            module,
            function,
            args,
        } => Term::Tuple(vec![
            atom_term("apply"),
            Term::Tuple(vec![
                Term::Atom(module.clone()),
                Term::Atom(function.clone()),
                proper_list_term(args.clone()),
            ]),
        ]),
    }
}

/// Wrap a single instruction term in a minimal relup -- 3-tuple-per-entry.
fn wrap_in_relup(instr_term: Term) -> Term {
    Term::Tuple(vec![
        charlist_term("1.0"),
        proper_list_term(vec![Term::Tuple(vec![
            charlist_term("0.9"),
            atom_term("ok"), // opaque Descr
            proper_list_term(vec![instr_term]),
        ])]),
        Term::Nil,
    ])
}

// ---------------------------------------------------------------------------
// Proptest strategies
// ---------------------------------------------------------------------------

fn arb_atom_name() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{0,8}".prop_map(|s| s)
}

fn arb_atom() -> impl Strategy<Value = Atom> {
    arb_atom_name().prop_map(|s| Atom::from_utf8(s.as_bytes()).unwrap())
}

fn arb_purge_kind() -> impl Strategy<Value = PurgeKind> {
    prop_oneof![Just(PurgeKind::BrutalPurge), Just(PurgeKind::SoftPurge)]
}

fn arb_suspend_timeout() -> impl Strategy<Value = SuspendTimeout> {
    prop_oneof![
        Just(SuspendTimeout::Default),
        Just(SuspendTimeout::Infinity),
        // SmallInteger / Integer range (1..=i32::MAX)
        (1u64..=100_000u64)
            .prop_map(|n| SuspendTimeout::Millis(std::num::NonZeroU64::new(n).unwrap())),
        // BigInt range (> i32::MAX): exercises the BigInt encode/decode path.
        ((i32::MAX as u64 + 1)..=(i32::MAX as u64 + 100_000))
            .prop_map(|n| SuspendTimeout::Millis(std::num::NonZeroU64::new(n).unwrap())),
    ]
}

fn arb_atom_vec() -> impl Strategy<Value = Vec<Atom>> {
    prop::collection::vec(arb_atom(), 0..=3)
}

fn arb_version_str() -> impl Strategy<Value = String> {
    "[0-9]{1,3}\\.[0-9]{1,3}".prop_map(|s| s)
}

fn arb_suspend_target() -> impl Strategy<Value = SuspendTarget> {
    prop_oneof![
        arb_atom().prop_map(SuspendTarget::Module),
        (arb_atom(), arb_suspend_timeout())
            .prop_map(|(module, timeout)| SuspendTarget::WithTimeout { module, timeout }),
    ]
}

fn arb_code_change_mode() -> impl Strategy<Value = CodeChangeMode> {
    prop_oneof![Just(CodeChangeMode::Up), Just(CodeChangeMode::Down)]
}

fn arb_low_level_instruction() -> impl Strategy<Value = LowLevelInstruction> {
    prop_oneof![
        // Bare atoms
        Just(LowLevelInstruction::PointOfNoReturn),
        Just(LowLevelInstruction::RestartNewEmulator),
        Just(LowLevelInstruction::RestartEmulator),
        // load_object_code
        (arb_atom(), arb_version_str(), arb_atom_vec()).prop_map(|(application, vsn, modules)| {
            LowLevelInstruction::LoadObjectCode {
                application,
                vsn: Version(vsn),
                modules,
            }
        }),
        // load (low)
        (arb_atom(), arb_purge_kind(), arb_purge_kind()).prop_map(
            |(module, pre_purge, post_purge)| {
                LowLevelInstruction::Load(LoadLowInstruction {
                    module,
                    pre_purge,
                    post_purge,
                })
            }
        ),
        // remove (low)
        (arb_atom(), arb_purge_kind(), arb_purge_kind()).prop_map(
            |(module, pre_purge, post_purge)| {
                LowLevelInstruction::Remove(RemoveLowInstruction {
                    module,
                    pre_purge,
                    post_purge,
                })
            }
        ),
        // purge
        arb_atom_vec().prop_map(LowLevelInstruction::Purge),
        // suspend
        prop::collection::vec(arb_suspend_target(), 0..=3).prop_map(LowLevelInstruction::Suspend),
        // resume
        arb_atom_vec().prop_map(LowLevelInstruction::Resume),
        // code_change
        (
            arb_code_change_mode(),
            prop::collection::vec((arb_atom(), arb_atom().prop_map(Term::Atom)), 0..=2)
        )
            .prop_map(|(mode, targets)| LowLevelInstruction::CodeChange { mode, targets }),
        // stop
        arb_atom_vec().prop_map(LowLevelInstruction::Stop),
        // start
        arb_atom_vec().prop_map(LowLevelInstruction::Start),
        // sync_nodes (explicit)
        (arb_atom(), arb_atom_vec()).prop_map(|(id_atom, nodes)| LowLevelInstruction::SyncNodes {
            id: Term::Atom(id_atom),
            nodes: SyncNodesSource::Explicit(nodes),
        }),
        // sync_nodes (mfa)
        (arb_atom(), arb_atom(), arb_atom()).prop_map(|(id_atom, m, f)| {
            LowLevelInstruction::SyncNodes {
                id: Term::Atom(id_atom),
                nodes: SyncNodesSource::Mfa {
                    module: m,
                    function: f,
                    args: vec![],
                },
            }
        }),
        // apply
        (arb_atom(), arb_atom()).prop_map(|(module, function)| LowLevelInstruction::Apply {
            module,
            function,
            args: vec![],
        }),
    ]
}

// ---------------------------------------------------------------------------
// The round-trip property test
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn prop_instruction_round_trip(instr in arb_low_level_instruction()) {
        // Step 1: convert the instruction to a Term.
        let term = instruction_to_term(&instr);

        // Step 2: wrap in a minimal relup (3-tuple-per-entry).
        let relup_term = wrap_in_relup(term);

        // Step 3: parse back through from_term.
        let relup = from_term(relup_term)
            .expect("from_term should succeed for a well-formed low-level instruction term");

        let parsed = &relup.upgrades[0].instructions[0];

        // Step 4: assert structural equality.
        assert_eq!(
            parsed, &instr,
            "round-trip failed: parsed {parsed:?} != original {instr:?}"
        );

        // Step 5: verify print_low_level_instruction succeeds (no exotic terms in arb_low_level_instruction).
        let _ = print_low_level_instruction(&instr).expect("arb instruction is always printable");
    }
}

// ---------------------------------------------------------------------------
// Concrete print tests
// ---------------------------------------------------------------------------

#[test]
fn test_print_bare_atoms() {
    for instr in &[
        LowLevelInstruction::PointOfNoReturn,
        LowLevelInstruction::RestartNewEmulator,
        LowLevelInstruction::RestartEmulator,
    ] {
        let printed =
            print_low_level_instruction(instr).expect("bare-atom instruction is always printable");
        assert!(!printed.is_empty());
        assert!(
            printed.is_ascii(),
            "printed {instr:?} is not ASCII: {printed:?}"
        );
    }
    assert_eq!(
        print_low_level_instruction(&LowLevelInstruction::PointOfNoReturn).unwrap(),
        "point_of_no_return"
    );
    assert_eq!(
        print_low_level_instruction(&LowLevelInstruction::RestartNewEmulator).unwrap(),
        "restart_new_emulator"
    );
    assert_eq!(
        print_low_level_instruction(&LowLevelInstruction::RestartEmulator).unwrap(),
        "restart_emulator"
    );
}

#[test]
fn test_print_relup_structure() {
    use erly_etf::Term;
    use erly_release::relup::{Relup, VersionedScript, print_relup};

    let relup = Relup {
        current_vsn: Version("2.0".to_string()),
        upgrades: vec![VersionedScript {
            from_or_to: Version("1.0".to_string()),
            descr: Term::Nil,
            instructions: vec![LowLevelInstruction::RestartNewEmulator],
        }],
        downgrades: vec![],
    };

    let printed = print_relup(&relup).expect("Term::Nil descr is always printable");
    assert!(printed.starts_with('{'), "expected {{, got: {printed}");
    assert!(
        printed.ends_with('.'),
        "expected trailing ., got: {printed}"
    );
    assert!(printed.contains("2.0"), "missing current vsn: {printed}");
    assert!(
        printed.contains("restart_new_emulator"),
        "missing instruction: {printed}"
    );
}

#[test]
fn test_code_change_shortest_form() {
    use erly_release::relup::print_low_level_instruction;
    use erly_symbols::Atom;

    let mod_a = Atom::from_utf8(b"mod_a").unwrap();

    // Default mode (up) should omit the mode field
    let up_instr = LowLevelInstruction::CodeChange {
        mode: CodeChangeMode::Up,
        targets: vec![(mod_a.clone(), atom_term("state"))],
    };
    let printed = print_low_level_instruction(&up_instr).expect("atom extra is always printable");
    assert!(
        printed.starts_with("{code_change, ["),
        "up mode should use 2-tuple form, got: {printed}"
    );
    assert!(
        !printed.contains(", up,"),
        "should not emit explicit `up` mode"
    );

    // Explicit down mode should include the mode
    let down_instr = LowLevelInstruction::CodeChange {
        mode: CodeChangeMode::Down,
        targets: vec![(mod_a.clone(), atom_term("old_state"))],
    };
    let printed_down =
        print_low_level_instruction(&down_instr).expect("atom extra is always printable");
    assert!(
        printed_down.contains("down"),
        "down mode should be explicit, got: {printed_down}"
    );
}
